use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::config;
use crate::error::{EverettError, Result};
use crate::proc::shlex_quote;
use crate::search_terms::{tokens, words};
use crate::session::{now, project_match_key, IndexedText, RoutingText, Session};

pub const JEV_URL: &str = "https://api.typesafe.ai/v1/systemone";
pub const JEV_MODEL: &str = "jev-1.13.0";
pub const MIN_CONFIDENCE: f64 = 0.6;
pub const INSTRUCTIONS: &str =
    "An instruction arrived for a developer who runs many parallel coding-agent sessions. \
     Pick the one session whose ongoing work this instruction continues. \
     Choose \"new\" if it is clearly a new, separate task. \
     Choose \"none\" if it is ambiguous between sessions or too vague to place.";

pub fn verify_key(key: &str) -> bool {
    check_key(key).is_ok()
}

/// One cheap Jev call; Err carries the reason (for example "http status: 401").
pub fn check_key(key: &str) -> std::result::Result<(), String> {
    if key.trim().is_empty() {
        return Err("empty key".into());
    }
    let crit = json!({
        "new": "start a new session",
        "none": "ambiguous or too vague to place",
    })
    .as_object()
    .cloned()
    .unwrap_or_default();
    call_jev("ping", &crit, key)
        .map(|_| ())
        .map_err(|e| jev_reason(&e.message).to_string())
}

const JEV_ERROR_PREFIX: &str = "Jev unavailable or returned an invalid response: ";

fn jev_reason(message: &str) -> &str {
    message.strip_prefix(JEV_ERROR_PREFIX).unwrap_or(message)
}

/// True when the request spells out the session's project name, word for word and in order.
fn names_project(request: &[String], session: &Session) -> bool {
    let name = words(&project_match_key(session));
    if name.is_empty() || (name.len() == 1 && tokens(&name[0]).is_empty()) {
        return false;
    }
    request.windows(name.len()).any(|run| run == name)
}

const COORDINATOR_TERMS: &[&str] = &[
    "everett_send",
    "everett send",
    "everett_route",
    "everett route",
    "everett_ls",
    "everett ls",
    "coordinator",
    "coordinating",
    "coordinate sessions",
    "asking the",
    "ask the",
    "list sessions",
    "listing sessions",
    "dispatch to",
    "delegate to",
    "delegating to",
];

fn routing_card(session: &Session) -> RoutingText<'_> {
    let source = session.indexed_card.as_ref().and_then(|card| card.preserved_source(&session.card));
    // A display-only auto card has no assistant excerpt with known provenance.
    let fallback = if session.card_source.as_deref() == Some("auto") { "" } else { &session.card };
    source.unwrap_or_else(|| RoutingText::displayed(fallback))
}

fn mentions_coordinating(text: &str) -> bool {
    let text = text.to_lowercase();
    COORDINATOR_TERMS.iter().any(|term| {
        text.match_indices(term).any(|(i, _)| {
            i == 0 || !text.as_bytes()[i - 1].is_ascii_alphanumeric()
        })
    })
}

/// Jev's role detection includes the displayed card and joined field boundaries.
pub fn is_coordinator(session: &Session) -> bool {
    mentions_coordinating(&format!(
        "{} {} {} {}", session.card, session.title, session.first_user, session.last_user,
    ))
}

fn is_local_coordinator(session: &Session) -> bool {
    let card = routing_card(session);
    [card.visible(), &session.title, &session.first_user, &session.last_user]
        .into_iter()
        .any(mentions_coordinating)
}

pub fn describe(session: &Session) -> String {
    describe_with_role(session, is_coordinator(session))
}

fn describe_with_role(session: &Session, coordinator: bool) -> String {
    let project = {
        let p = project_match_key(session);
        if p.is_empty() { "no-project".to_string() } else { p }
    };
    let role = if coordinator { " role=coordinator" } else { "" };
    let prefix = format!("[{}] project={}{} cwd={}", session.harness, project, role, session.cwd);
    if !session.card.is_empty() {
        return format!("{} — {}", prefix, session.card);
    }
    let headline = if !session.title.is_empty() {
        session.title.clone()
    } else {
        session.first_user.chars().take(100).collect()
    };
    let last: String = session.last_user.chars().take(160).collect();
    format!("{} — {} — last: {}", prefix, headline, last)
}

/// Candidate sessions for routing: never the caller's own session; coordinators are dropped
/// unless the request explicitly names that coordinator's own project.
pub fn relevant_sessions(text: &str, sessions: &[Session], caller_id: Option<&str>) -> Vec<Session> {
    relevant_sessions_with(text, sessions, caller_id, is_coordinator)
}

fn relevant_sessions_with(
    text: &str,
    sessions: &[Session],
    caller_id: Option<&str>,
    coordinator: fn(&Session) -> bool,
) -> Vec<Session> {
    let request = words(text);
    let without_caller: Vec<Session> = sessions
        .iter()
        .filter(|s| !(caller_id.is_some() && s.id == caller_id.unwrap()))
        .cloned()
        .collect();
    let mut filtered: Vec<Session> = without_caller
        .iter()
        .filter(|s| !coordinator(s) || names_project(&request, s))
        .cloned()
        .collect();
    let mut pool = if filtered.is_empty() { without_caller } else { std::mem::take(&mut filtered) };
    pool.sort_by_key(|s| (!names_project(&request, s), coordinator(s)));
    pool
}

/// (criteria for Jev, option key -> session)
pub fn criteria(sessions: &[Session]) -> (Map<String, Value>, HashMap<String, Session>) {
    let mut options = HashMap::new();
    let mut crit = Map::new();
    for (i, session) in sessions.iter().enumerate() {
        let key = format!("s{}", i);
        crit.insert(key.clone(), json!(describe(session)));
        options.insert(key, session.clone());
    }
    crit.insert("new".into(), json!("Belongs to no existing session; start a new session."));
    crit.insert("none".into(), json!("Ambiguous between sessions or too vague to place."));
    (crit, options)
}

fn powershell_codex_resume(cwd: &str, id: &str, text: &str, home: Option<&str>) -> String {
    fn literal(value: &str) -> String {
        let mut quoted = String::from("'");
        for ch in value.chars() {
            quoted.push(ch);
            if matches!(ch, '\'' | '‘' | '’' | '‚' | '‛') {
                quoted.push(ch);
            }
        }
        quoted.push('\'');
        quoted
    }

    let home = home.map_or_else(|| "$null".into(), literal);
    // ProcessStartInfo.Arguments uses Windows command-line quoting directly.
    // This also works on Windows PowerShell, whose native binder drops quotes.
    format!(
        r#"& {{
    Push-Location -LiteralPath {} -ErrorAction Stop
    try {{
        $codex = Get-Command codex -CommandType Application,ExternalScript -TotalCount 1 -ErrorAction Stop
        $executable = $codex.Path
        $nativeArgs = @('resume', {}, {})
        $selectedHome = {home}
        $extension = [IO.Path]::GetExtension($executable)
        if ($extension -ne '.exe') {{
            $shim = Split-Path -LiteralPath $executable
            $entry = $null
            if ($extension -in '.ps1', '.cmd') {{
                $source = [string](Get-Content -LiteralPath $executable -Raw -ErrorAction Stop)
                foreach ($target in 'node_modules/@openai/codex/bin/codex.js', '../@openai/codex/bin/codex.js') {{
                    $psTarget = '"$basedir/' + $target + '"'
                    $cmdTarget = '"%dp0%\' + $target.Replace('/', '\') + '"'
                    if (($extension -eq '.ps1' -and
                         $source.Contains('$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent') -and
                         $source.Contains($psTarget + ' $args')) -or
                        ($extension -eq '.cmd' -and $source.Contains('CALL :find_dp0') -and
                         $source.Contains($cmdTarget + ' %*'))) {{
                        $candidate = Join-Path $shim $target
                        if (Test-Path -LiteralPath $candidate -PathType Leaf) {{
                            $entry = $candidate
                            break
                        }}
                    }}
                }}
            }}
            if ($null -eq $entry) {{
                $previousHome = $env:CODEX_HOME
                try {{
                    if ($null -ne $selectedHome) {{ $env:CODEX_HOME = $selectedHome }}
                    & $executable @nativeArgs
                }} finally {{
                    if ($null -ne $selectedHome) {{ $env:CODEX_HOME = $previousHome }}
                }}
                return
            }}
            $executable = Join-Path $shim 'node.exe'
            if (!(Test-Path -LiteralPath $executable -PathType Leaf)) {{
                $executable = (Get-Command node.exe -CommandType Application -TotalCount 1 -ErrorAction Stop).Path
            }}
            $nativeArgs = @($entry) + $nativeArgs
        }}
        $start = New-Object System.Diagnostics.ProcessStartInfo
        $start.FileName = $executable
        $start.UseShellExecute = $false
        $start.WorkingDirectory = $PWD.ProviderPath
        $start.Arguments = ($nativeArgs | ForEach-Object {{
            '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)\z', '$1$1') + '"'
        }}) -join ' '
        if ($null -ne $selectedHome) {{ $start.EnvironmentVariables['CODEX_HOME'] = $selectedHome }}
        $process = [Diagnostics.Process]::Start($start)
        try {{
            $process.WaitForExit()
            $global:LASTEXITCODE = $process.ExitCode
        }} finally {{
            $process.Dispose()
        }}
    }} finally {{
        Pop-Location
    }}
}}"#,
        literal(cwd),
        literal(id),
        literal(text)
    )
}

pub fn resume_command(session: &Session, text: &str) -> String {
    if crate::adapters::external::is_external(&session.harness) {
        return format!(
            "everett send {} --to {} --mode inbox   # queues only; the external agent must poll Everett through MCP",
            shlex_quote(text),
            shlex_quote(&session.id)
        );
    }
    if session.source == "t3code" {
        return format!(
            "# Continue in T3 Code; bind EVERETT_SESSION_ID={} in that thread's MCP launch environment, then poll everett_inbox. Do not resume this thread with the provider CLI.",
            json!(session.id)
        );
    }
    let cwd = if session.cwd.is_empty() { "." } else { &session.cwd };
    let cd = format!("cd {}", shlex_quote(cwd));
    match session.harness.as_str() {
        "claude" => {
            let profile = crate::adapters::claude::relocated()
                .map(|(dir, _)| crate::install::profile_assignment(&dir.to_string_lossy()))
                .unwrap_or_default();
            let id = shlex_quote(&session.id);
            let text = shlex_quote(text);
            if cfg!(windows) {
                // PowerShell sets the variable as its own statement, before `cd`.
                format!("{profile}{cd} && claude --resume {id} {text}")
            } else {
                format!("{cd} && {profile}claude --resume {id} {text}")
            }
        }
        "codex" => {
            let home = session.codex_home.clone().or_else(|| {
                crate::adapters::codex::home_override().map(|path| crate::paths::realpath(&path))
            });
            let home = match home.as_deref().map(Path::to_str) {
                Some(None) => {
                    return "# Cannot generate a Codex resume command for a non-UTF-8 CODEX_HOME.".into();
                }
                Some(Some(home)) => Some(home),
                None => None,
            };
            if cfg!(windows) {
                powershell_codex_resume(cwd, &session.id, text, home)
            } else {
                let profile = home
                    .map(|path| format!("CODEX_HOME={} ", shlex_quote(path)))
                    .unwrap_or_default();
                format!(
                    "{} && {}codex resume {} {}",
                    cd,
                    profile,
                    shlex_quote(&session.id),
                    shlex_quote(text)
                )
            }
        }
        "pi" => format!(
            "{} && pi --session {}   # then paste the text",
            cd,
            shlex_quote(&session.path)
        ),
        "hermes" => format!(
            "{} && hermes -p {} chat --resume {}   # then paste the text",
            cd,
            shlex_quote(if session.profile.is_empty() { "default" } else { &session.profile }),
            shlex_quote(&session.id)
        ),
        "grok" => format!(
            "{} && grok --resume {}   # then paste the text",
            cd,
            shlex_quote(&session.id)
        ),
        "devin" => format!(
            "{} && devin --resume {}   # then paste the text",
            cd,
            shlex_quote(&session.id)
        ),
        "muse" => format!(
            "{} && muse resume {}   # then paste the text",
            cd,
            shlex_quote(&session.id)
        ),
        _ => format!("{} && omp -r {}   # then paste the text", cd, shlex_quote(&session.id)),
    }
}

pub fn default_harness() -> String {
    config::get("default_harness", Some("EVERETT_HARNESS"), "claude")
}

/// Manual command for starting a fresh interactive session with this request.
pub fn new_command(text: &str) -> String {
    format!("{} {}", shlex_quote(&default_harness()), shlex_quote(text))
}

/// EVERETT_JEV_URL overrides the endpoint (tests, proxies).
fn jev_url() -> String {
    std::env::var("EVERETT_JEV_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| JEV_URL.to_string())
}

pub fn call_jev(text: &str, crit: &Map<String, Value>, key: &str) -> Result<Map<String, Value>> {
    let payload = json!({
        "model": JEV_MODEL,
        "state": serde_json::to_string(&json!({"incoming_instruction": text})).unwrap(),
        "questions": {
            "route": {
                "type": "choice",
                "instructions": INSTRUCTIONS,
                "criteria": crit,
            }
        }
    });
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build();
    let agent: ureq::Agent = config.into();
    let mut resp = agent
        .post(jev_url().as_str())
        .header("Authorization", &format!("Bearer {}", key))
        .header("Content-Type", "application/json")
        .send_json(&payload)
        .map_err(|e| {
            EverettError::new(2, format!("{}{}", JEV_ERROR_PREFIX, e))
        })?;
    let result: Value = resp.body_mut().read_json().map_err(|e| {
        EverettError::new(2, format!("{}{}", JEV_ERROR_PREFIX, e))
    })?;
    result
        .get("answers")
        .and_then(|a| a.get("route"))
        .and_then(|r| r.as_object().cloned())
        .ok_or_else(|| {
            EverettError::new(2, format!("{}missing answers.route", JEV_ERROR_PREFIX))
        })
}

const PROJECT_BOOST: f64 = 3.0;
const INCIDENTAL_MATCH_UNITS: usize = 3;
const ORDINARY_MATCH_UNITS: usize = 4;
const CORROBORATED_MATCH_UNITS: usize = 6;
const MIN_COVERAGE: f64 = 0.2;

type SourceTerms<'a> = BTreeSet<&'a str>;

// An excerpt contains the complete terms in an initial segment of its opening.
fn title_is_opening_excerpt<'a>(title: &SourceTerms<'_>, opening: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = HashSet::new();
    for word in opening {
        if !title.contains(word) {
            return false;
        }
        seen.insert(word);
        if seen.len() == title.len() {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct VisibleEvidence<'query, 'source> {
    matches: HashSet<&'query str>,
    terms: HashSet<&'source str>,
    matched_terms: HashSet<&'source str>,
}

struct SourceEvidence<'query, 'source> {
    full: &'source SourceTerms<'source>,
    matches: HashSet<&'query str>,
    context: HashSet<&'source str>,
    focused: bool,
}

impl SourceEvidence<'_, '_> {
    fn corroborates(&self, other: &Self) -> bool {
        self.context.iter().any(|word| !other.full.contains(word))
            && other.context.iter().any(|word| !self.full.contains(word))
    }
}

type QueryForms<'a> = HashMap<&'a str, HashSet<&'a str>>;

fn document_evidence<'a>(
    session: &Session,
    query: &QueryForms<'a>,
    canonical_query: &BTreeSet<&'a str>,
) -> HashMap<&'a str, usize> {
    let opening =
        IndexedText::routing_source(&session.first_user, session.indexed_first_user.as_ref())
            .words();
    let latest =
        IndexedText::routing_source(&session.last_user, session.indexed_last_user.as_ref()).words();
    let title = IndexedText::routing_source(&session.title, session.indexed_title.as_ref()).words();
    let card = routing_card(session);
    let card_incomplete = card.incomplete;
    let card = card.words();
    let project_name = project_match_key(session);
    let project = RoutingText::displayed(&project_name).words();

    let opening_source = opening.canonical_terms().collect();
    let latest_source = latest.canonical_terms().collect();
    let title_source = title.canonical_terms().collect();
    let card_source: SourceTerms<'_> = card.canonical_terms().collect();
    let project_source = project.canonical_terms().collect();

    let title_identity = if title_is_opening_excerpt(&title_source, opening.canonical_terms()) {
        &opening_source
    } else {
        &title_source
    };
    let card_identity = if card_incomplete {
        None
    } else if session.card_source.as_deref() == Some("auto") {
        Some([
            title_identity,
            &opening_source,
            &latest_source,
            &project_source,
        ]
        .into_iter()
        .filter(|source| card_source.is_subset(source))
        .min_by_key(|source| source.len())
        .unwrap_or(&card_source))
    } else {
        Some(&card_source)
    };
    // A word-limited Next has no full identity. It can support exact
    // matches, but cannot establish focus or lend context to another source.
    let incomplete_matches: HashSet<&str> = if card_incomplete {
        card.visible_spellings()
            .filter_map(|(spelling, _)| query.get(spelling))
            .flatten()
            .copied()
            .collect()
    } else {
        HashSet::new()
    };
    // Copies share one full source. Any copy can expose a whole term within
    // its display limit, but clipping a copy cannot shrink the source context.
    let mut visible_by_source = BTreeMap::<_, VisibleEvidence<'_, '_>>::new();
    for (source, terms) in [
        (title_identity, &title),
        (&opening_source, &opening),
        (&latest_source, &latest),
        (&project_source, &project),
    ].into_iter().chain(card_identity.map(|identity| (identity, &card))) {
        let visible = visible_by_source.entry(source).or_default();
        visible.terms.extend(terms.visible_terms());
        for (spelling, source_keys) in terms.visible_spellings() {
            if let Some(keys) = query.get(spelling) {
                visible.matches.extend(keys);
                visible.matched_terms.extend(source_keys);
            }
        }
    }
    let sources: Vec<_> = visible_by_source
        .into_iter()
        .filter(|(_, visible)| !visible.matches.is_empty())
        .map(|(full, visible)| {
            let is_context = |word: &str| {
                !canonical_query.contains(word) && !visible.matched_terms.contains(word)
            };
            let focused = visible.matches.len() >= full.iter().filter(|word| is_context(word)).count();
            let context = visible.terms.into_iter().filter(|word| is_context(word)).collect();
            SourceEvidence { full, matches: visible.matches, context, focused }
        })
        .collect();

    canonical_query
        .iter()
        .filter_map(|&term| {
            let mut matching = sources
                .iter()
                .filter(|source| source.matches.contains(term))
                .peekable();
            let incomplete_match = incomplete_matches.contains(term);
            if !incomplete_match {
                matching.peek()?;
            }
            let units = if (incomplete_match && incomplete_matches.len() >= 2) || matching
                .clone()
                .any(|source| source.matches.len() >= 2 || source.focused)
            {
                ORDINARY_MATCH_UNITS
            } else {
                INCIDENTAL_MATCH_UNITS
            };
            let mut focused = matching.filter(|source| source.focused);
            while let Some(source) = focused.next() {
                if focused.clone().any(|other| source.corroborates(other)) {
                    return Some((term, CORROBORATED_MATCH_UNITS));
                }
            }
            Some((term, units))
        })
        .collect()
}

/// [(lexical/project score, option key, coverage)] best first, with recency breaking score ties.
/// Empty when the request has no terms and names no project.
pub fn rank(text: &str, sessions: &[Session], at: Option<f64>) -> Vec<(f64, String, f64)> {
    let request = words(text);
    let query = RoutingText::displayed(text).words();
    let canonical_query: BTreeSet<_> = query.canonical_terms().collect();
    if canonical_query.is_empty() && !sessions.iter().any(|s| names_project(&request, s)) {
        return Vec::new();
    }
    let mut query_forms = QueryForms::new();
    for (spelling, keys) in query.visible_spellings() {
        query_forms.entry(spelling).or_default().extend(keys);
    }
    let terms = canonical_query.len().max(1) as f64;
    let docs: Vec<_> = sessions
        .iter()
        .map(|session| document_evidence(session, &query_forms, &canonical_query))
        .collect();
    // Terms at the same document frequency share an inverse weight. Aggregate
    // integer units before multiplying so equal support profiles tie exactly.
    let mut terms_by_frequency = BTreeMap::<usize, Vec<&str>>::new();
    for term in canonical_query {
        let frequency = docs.iter().filter(|doc| doc.contains_key(term)).count();
        if frequency > 0 {
            terms_by_frequency.entry(frequency).or_default().push(term);
        }
    }
    let count = docs.len() as f64;
    let weighted_groups: Vec<_> = terms_by_frequency.into_iter().map(|(frequency, terms)| {
        let frequency = frequency as f64;
        let inverse = (1.0 + (count - frequency + 0.5) / (frequency + 0.5)).ln();
        (terms, inverse)
    }).collect();
    let current = at.unwrap_or_else(now);
    let mut ranked = Vec::with_capacity(sessions.len());
    for (idx, (session, doc)) in sessions.iter().zip(&docs).enumerate() {
        let mut score: f64 = weighted_groups.iter().map(|(terms, inverse)| {
            let units: usize = terms.iter().filter_map(|term| doc.get(term)).sum();
            inverse * (units as f64 / ORDINARY_MATCH_UNITS as f64)
        }).sum();
        let mut coverage = doc.len() as f64 / terms;
        if names_project(&request, session) {
            score = score * PROJECT_BOOST + PROJECT_BOOST;
            coverage = coverage.max(1.0 / terms);
        }
        let age = (current - session.last_active).max(0.0);
        ranked.push((score, age, idx, coverage));
    }
    ranked.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    ranked.into_iter()
        .map(|(score, _, idx, coverage)| (score, format!("s{idx}"), coverage))
        .collect()
}

/// Working directory of the best lexical match, for spawning a NEW session nearby.
pub fn best_dir(text: &str, sessions: &[Session]) -> String {
    for (score, key, _) in rank(text, sessions, None) {
        let idx: usize = key[1..].parse().unwrap_or(0);
        let cwd = &sessions[idx].cwd;
        if score > 0.0 && !cwd.is_empty() && cwd != "/" {
            return cwd.clone();
        }
    }
    String::new()
}

fn local_route_result(input: &str, choice: &str, confidence: f64) -> Map<String, Value> {
    let mut r = Map::new();
    r.insert("input".into(), json!(input));
    r.insert("choice".into(), json!(choice));
    r.insert("confidence".into(), json!(confidence));
    r
}

fn describe_candidate(session: &Session) -> String {
    format!("id={} {}", session.id, describe(session))
}

fn describe_local_candidate(session: &Session) -> String {
    format!("id={} {}", session.id, describe_with_role(session, is_local_coordinator(session)))
}

pub(crate) struct RouteSelection {
    pub(crate) response: Map<String, Value>,
    pub(crate) session: Option<Session>,
}

impl RouteSelection {
    fn unselected(response: Map<String, Value>) -> Self {
        Self { response, session: None }
    }

    fn selected(mut response: Map<String, Value>, session: Session, text: &str) -> Self {
        response.insert("decision".into(), json!("SESSION"));
        response.insert("session".into(), session.to_dict());
        response.insert("command".into(), json!(resume_command(&session, text)));
        Self { response, session: Some(session) }
    }
}

pub fn local_route(text: &str, sessions: &[Session], at: Option<f64>, caller_id: Option<&str>) -> Map<String, Value> {
    local_selection(text, sessions, at, caller_id).response
}

fn local_selection(text: &str, sessions: &[Session], at: Option<f64>, caller_id: Option<&str>) -> RouteSelection {
    let sessions = relevant_sessions_with(text, sessions, caller_id, is_local_coordinator);
    if sessions.is_empty() {
        let mut r = local_route_result(text, "new", 0.95);
        r.insert("decision".into(), json!("NEW"));
        r.insert("command".into(), json!(new_command(text)));
        return RouteSelection::unselected(r);
    }
    let ranked = rank(text, &sessions, at);
    if ranked.is_empty() {
        let mut r = local_route_result(text, "none", 0.0);
        r.insert("decision".into(), json!("ASK"));
        r.insert("suggested".into(), Value::Null);
        r.insert(
            "candidates".into(),
            json!(sessions.iter().take(3).map(describe_local_candidate).collect::<Vec<_>>()),
        );
        return RouteSelection::unselected(r);
    }
    let Some(eligible) = ranked.iter().position(|(score, _, coverage)| {
        *score > 0.0 && *coverage >= MIN_COVERAGE
    }) else {
        let mut r = local_route_result(text, "new", 0.72);
        r.insert("decision".into(), json!("NEW"));
        r.insert("command".into(), json!(new_command(text)));
        return RouteSelection::unselected(r);
    };
    let (best_score, best_key, coverage) = &ranked[eligible];
    let other_candidates = ranked[..eligible].iter().chain(&ranked[eligible + 1..]);
    let second_score = other_candidates.clone().next().map_or(0.0, |(score, _, _)| *score);
    // An ineligible score leader still prevents the suggested session from
    // having a lexical lead. A zero margin caps confidence at 0.55, so ASK.
    let margin = ((best_score - second_score) / best_score).max(0.0);
    let confidence = (0.25 + 0.3 * coverage + 0.45 * margin).min(0.99);
    let best_idx: usize = best_key[1..].parse().unwrap_or(0);
    if margin == 0.0 || confidence < MIN_CONFIDENCE {
        let candidates: Vec<String> = std::iter::once(&ranked[eligible])
            .chain(other_candidates)
            .take(3)
            .map(|(_, key, _)| describe_local_candidate(&sessions[key[1..].parse::<usize>().unwrap_or(0)]))
            .collect();
        let mut r = local_route_result(text, "none", (confidence * 1000.0).round() / 1000.0);
        r.insert("decision".into(), json!("ASK"));
        r.insert("suggested".into(), json!(describe_local_candidate(&sessions[best_idx])));
        r.insert("candidates".into(), json!(candidates));
        return RouteSelection::unselected(r);
    }
    let r = local_route_result(text, best_key, (confidence * 1000.0).round() / 1000.0);
    RouteSelection::selected(r, sessions[best_idx].clone(), text)
}

fn normalize(text: &str, answer: &Map<String, Value>, options: &HashMap<String, Session>) -> Result<RouteSelection> {
    let choice = answer.get("choice").and_then(|v| v.as_str()).unwrap_or("");
    let confidence = answer.get("confidence").and_then(|v| v.as_f64());
    let confidence = match confidence {
        Some(c) if c.is_finite() => c,
        _ => return Err(EverettError::new(2, "Jev returned no valid confidence.")),
    };
    let mut base = Map::new();
    base.insert("input".into(), json!(text));
    base.insert(
        "choice".into(),
        answer.get("choice").cloned().unwrap_or(Value::Null),
    );
    base.insert("confidence".into(), answer.get("confidence").cloned().unwrap_or(Value::Null));
    if let Some(session) = options.get(choice) {
        if confidence >= MIN_CONFIDENCE {
            return Ok(RouteSelection::selected(base, session.clone(), text));
        }
    }
    if choice == "new" && confidence >= MIN_CONFIDENCE {
        base.insert("decision".into(), json!("NEW"));
        base.insert("command".into(), json!(new_command(text)));
        return Ok(RouteSelection::unselected(base));
    }
    let mut candidates: Vec<String> = options.get(choice).map(describe_candidate).into_iter().collect();
    if candidates.is_empty() {
        let pool: Vec<Session> = {
            let mut keys: Vec<&String> = options.keys().collect();
            keys.sort_by_key(|k| k[1..].parse::<usize>().unwrap_or(usize::MAX));
            keys.into_iter().map(|k| options[k].clone()).collect()
        };
        candidates = rank(text, &pool, None)
            .into_iter()
            .take(3)
            .map(|(_, key, _)| describe_candidate(&pool[key[1..].parse::<usize>().unwrap_or(0)]))
            .collect();
    }
    base.insert("decision".into(), json!("ASK"));
    base.insert(
        "suggested".into(),
        options.get(choice).map(|s| json!(describe_candidate(s))).unwrap_or(Value::Null),
    );
    base.insert("candidates".into(), json!(candidates));
    Ok(RouteSelection::unselected(base))
}

type JevFn = dyn Fn(&str, &Map<String, Value>, &str) -> Result<Map<String, Value>>;

/// Route with Jev when a key exists (or router='jev'), otherwise the local lexical router.
pub fn route(text: &str, sessions: &[Session], router: Option<&str>, caller_id: Option<&str>) -> Result<Map<String, Value>> {
    Ok(route_selection(text, sessions, router, caller_id)?.response)
}

pub(crate) fn route_selection(
    text: &str,
    sessions: &[Session],
    router: Option<&str>,
    caller_id: Option<&str>,
) -> Result<RouteSelection> {
    route_with_selection(text, sessions, router, None, &call_jev, caller_id)
}

pub fn route_with(
    text: &str,
    sessions: &[Session],
    router: Option<&str>,
    api_key: Option<&str>,
    jev: &JevFn,
    caller_id: Option<&str>,
) -> Result<Map<String, Value>> {
    Ok(route_with_selection(text, sessions, router, api_key, jev, caller_id)?.response)
}

fn route_with_selection(
    text: &str,
    sessions: &[Session],
    router: Option<&str>,
    api_key: Option<&str>,
    jev: &JevFn,
    caller_id: Option<&str>,
) -> Result<RouteSelection> {
    let key = api_key.map(|k| k.to_string()).unwrap_or_else(|| config::jev_key().0);
    let selected = router
        .map(|r| r.to_string())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| {
            let cfg = config::get("router", Some("EVERETT_ROUTER"), "");
            if !cfg.is_empty() {
                cfg
            } else if !key.is_empty() {
                "jev".to_string()
            } else {
                "local".to_string()
            }
        });
    if selected == "local" {
        let mut r = local_selection(text, sessions, None, caller_id);
        r.response.insert("router".into(), json!("local"));
        return Ok(r);
    }
    if selected != "jev" {
        return Err(EverettError::new(2, "router must be \"local\" or \"jev\"."));
    }
    if key.is_empty() {
        return Err(EverettError::new(
            3,
            "Jev router requested but no key found: set TYPESAFE_API_KEY, \
             typesafe_api_key in ~/.everett/config.toml, or use --router local.",
        ));
    }
    let (crit, options) = criteria(&relevant_sessions(text, sessions, caller_id));
    match jev(text, &crit, &key).and_then(|answer| normalize(text, &answer, &options)) {
        Ok(mut r) => {
            r.response.insert("router".into(), json!("jev"));
            Ok(r)
        }
        Err(e) => {
            let mut r = local_selection(text, sessions, None, caller_id);
            r.response.insert("router".into(), json!("local"));
            r.response.insert("fallback_from".into(), json!("jev"));
            r.response.insert("warning".into(), json!(jev_fallback_warning(&e.message)));
            Ok(r)
        }
    }
}

pub fn jev_fallback_warning(message: &str) -> String {
    let reason = jev_reason(message);
    let hint = if reason.contains("401") || reason.contains("403") {
        "the Jev key was rejected; replace it with `everett setup --yes --jev-key-env VAR` or remove typesafe_api_key from ~/.everett/config.toml"
    } else {
        "run `everett setup doctor` to check the Jev key and network"
    };
    format!("Jev routing failed ({}); used local matching instead. Fix: {}.", reason, hint)
}
