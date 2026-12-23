//! One question, independent local requests, one wait budget.
mod demo;

use crate::tui::ask::{self as ui, Watch};
use std::time::{Duration, Instant};

use crate::error::{EverettError, Result};
use crate::inbox::{
    self,
    questions::{self, Board, Entry, Stamp, State, LIMIT},
    Recipient,
};
use crate::send::{self, Delivery, PingTransport};
use crate::session::Session;
use crate::{harness, registry};

fn invalid(message: impl Into<String>) -> EverettError {
    EverettError::new(2, message)
}

#[derive(clap::Args)]
#[command(
    after_help = "Try it offline\n  everett ask --demo\n\nPick sessions in a terminal\n  everett ask \"What could block this release?\"\n\nUse exact addresses from everett ls\n  everett ask \"What could break?\" --to local:claude/api --to local:codex/tests --dry-run\n\nInteractive asks wait up to 90 seconds. JSON and redirected output return immediately unless you set --wait. Reopen with everett answers."
)]
pub struct Ask {
    /// The question each session receives, up to 64 KiB
    #[arg(required_unless_present = "demo")]
    text: Option<String>,
    /// Exact local session ID or local:HARNESS/SESSION, repeat up to 16 times. Omit to pick interactively
    #[arg(long, value_name = "SESSION")]
    to: Vec<String>,
    /// Nudge supported live sessions. May start model turns. No headless resumes
    #[arg(long)]
    ping: bool,
    /// Preview every destination without sending
    #[arg(long)]
    dry_run: bool,
    /// Try three scripted responders using temporary local inboxes
    #[arg(long, conflicts_with_all = ["text","to","ping","dry_run","wait"])]
    demo: bool,
    #[command(flatten)]
    output: Output,
}

#[derive(clap::Args)]
pub struct Answers {
    /// Defaults to your most recent retained question
    question_id: Option<String>,
    /// Show your last 20 retained questions with reply counts
    #[arg(long, conflicts_with_all = ["question_id","wait"])]
    list: bool,
    #[command(flatten)]
    output: Output,
}

#[derive(clap::Args)]
struct Output {
    /// One wait for all replies in seconds (0 to 1800). A timeout never resends
    #[arg(long, value_name = "SECONDS")]
    wait: Option<f64>,
    /// Return a single structured result without terminal interaction
    #[arg(long)]
    json: bool,
}

pub(crate) fn wait_duration(seconds: f64) -> Result<Duration> {
    if !(0.0..=crate::control::MAX_WAIT).contains(&seconds) {
        return Err(invalid("Wait must be between 0 and 1800 seconds."));
    }
    Ok(Duration::from_secs_f64(seconds))
}

pub(crate) fn with_sender<T>(
    identity: &serde_json::Map<String, serde_json::Value>,
    work: impl FnOnce(Recipient<'_>) -> Result<T>,
) -> Result<T> {
    let sender = Recipient::caller(identity);
    let explicit = identity.get("session_id").and_then(serde_json::Value::as_str).is_some_and(|id| !id.is_empty());
    if !inbox::valid_id(sender.id) || (explicit && inbox::same_name(sender.id, inbox::HUMAN)) {
        return Err(invalid("Invalid local sender."));
    }
    let inferred = if sender.harness.is_empty() { sender.owner()? } else { None };
    let sender = Recipient::new(sender.id, inferred.as_deref().unwrap_or(sender.harness));
    if sender.id != inbox::HUMAN && sender.harness.is_empty() {
        return Err(invalid("Cannot verify a reply inbox. Bind the session and its harness before asking."));
    }
    if !sender.harness.is_empty() && !harness::NATIVE.contains(&sender.harness) {
        return Err(invalid("Questions require a local sender."));
    }
    let installation = sender.installation(true)?;
    work(sender.pinned(installation.as_ref()))
}

pub(crate) fn ask(
    sender: Recipient<'_>,
    text: &str,
    targets: &[String],
    hours: f64,
    ping: bool,
    dry_run: bool,
) -> Result<Board> {
    let text = text.trim();
    if text.is_empty() || text.len() > crate::peer::BODY_CAP {
        return Err(invalid("Ask a non-empty question of at most 64 KiB."));
    }
    if !(1..=LIMIT).contains(&targets.len()) {
        return Err(invalid(
            "Choose 1 to 16 local sessions. Use --to once per session, or try everett ask --demo.",
        ));
    }
    if !hours.is_finite() || hours < 0.0 {
        return Err(invalid("Use a finite, non-negative number of hours."));
    }
    let hops = send::caller_hops_for_recipient(sender)?;
    if inbox::hop_limit().is_some_and(|limit| hops >= limit) {
        return Err(EverettError::new(7, "Hop limit reached. Reply here instead of forwarding the question."));
    }
    let sessions = registry::discover(hours, "", |_, _| {});
    let processes = ping.then(crate::proc::ps_commands);
    let mut planned = Vec::new();
    let mut used = std::collections::HashSet::new();
    for target in targets {
        let target = target.trim();
        let session = if target.starts_with("local:") {
            registry::find(target, &sessions)?
        } else {
            let mut matches = sessions.iter().filter(|s| s.id == target);
            match (matches.next(), matches.next()) {
                (Some(s), None) => s.clone(),
                _ => {
                    return Err(invalid(format!(
                        "Use one exact local session ID from everett ls for {target:?}. Nothing was sent."
                    )))
                }
            }
        };
        if !harness::NATIVE.contains(&session.harness.as_str())
            || !inbox::valid_id(&session.id)
            || inbox::same_name(&session.id, inbox::HUMAN)
            || session.source == "external"
        {
            return Err(invalid("Questions are for local coding sessions only. Nothing was sent."));
        }
        if sender.id != inbox::HUMAN {
            send::refuse_self(&session, Some(sender.id))?;
        }
        if !used.insert(session.id.to_ascii_lowercase()) {
            return Err(invalid(format!("{} was selected twice. Nothing was sent.", session.id)));
        }
        let mut delivery = Delivery::Inbox;
        if ping {
            let selected = send::delivery_for(&session, "ping", processes.as_deref(), sender)?;
            // Batch sends never start a headless provider or take over an attached terminal.
            if matches!(
                selected,
                Delivery::Ping {
                    transport: PingTransport::T3
                        | PingTransport::ClaudeRewake
                        | PingTransport::CodexQueue
                        | PingTransport::PiWake
                        | PingTransport::OmpExtension
                        | PingTransport::HermesWake,
                    ..
                }
            ) {
                delivery = selected;
            }
        }
        delivery.validate_inbox_target(&session)?;
        planned.push((session, delivery));
    }

    // Validate the entire selection before the first publish. A slow nudge must
    // not hold up any other recipient. Keep the resulting rows in selection order.
    let requested = (!dry_run).then(|| format!("q{}", &uuid::Uuid::new_v4().simple().to_string()[..12]));
    let created_at = crate::session::now();
    let total = planned.len();
    let results = if let Some(id) = requested.as_deref() {
        std::thread::scope(|scope| {
            let workers: Vec<_> = planned
                .iter()
                .enumerate()
                .map(|(index, (session, delivery))| {
                    let stamp = Stamp { id, index, total, created_at };
                    let job = std::thread::Builder::new()
                        .spawn_scoped(scope, move || publish(session, delivery, sender, text, stamp));
                    (session, delivery, job)
                })
                .collect();
            workers
                .into_iter()
                .map(|(session, delivery, job)| {
                    let (state, warning) = match job {
                        Ok(worker) => match worker.join() {
                            Ok(receipt) => return receipt,
                            Err(_) => (
                                State::Unknown,
                                "Delivery interrupted. Check this question before retrying.".into(),
                            ),
                        },
                        Err(error) => (State::Failed, format!("Could not start delivery: {error}")),
                    };
                    Entry { state, warning: Some(warning), ..preview(session, delivery) }
                })
                .collect()
        })
    } else {
        planned.iter().map(|(session, delivery)| preview(session, delivery)).collect()
    };
    Ok(Board { question_id: requested, text: text.into(), total, results, timed_out: false, demo: false })
}

fn preview(session: &Session, delivery: &Delivery) -> Entry {
    Entry {
        to: session.id.clone(),
        harness: session.harness.clone(),
        message_id: None,
        state: State::Preview,
        reply: None,
        installation: session.hermes_installation.clone(),
        transport: Some(
            match delivery {
                Delivery::Ping { transport, .. } => transport.name(),
                _ => "inbox",
            }
            .into(),
        ),
        warning: None,
    }
}

fn publish(
    session: &Session,
    delivery: &Delivery,
    sender: Recipient<'_>,
    text: &str,
    question: Stamp<'_>,
) -> Entry {
    let mut entry = preview(session, delivery);
    let caller = (sender.id != inbox::HUMAN).then_some(sender.id);
    let harness = Some(sender.harness);
    let result = sender.verify_current(true).map_err(send::PingFailure::from).and_then(|()| match delivery {
        Delivery::Inbox => send::send_inbox_with_options(
            session,
            text,
            caller,
            harness,
            send::InboxOptions {
                wait: 0.0,
                poll: 0.0,
                key: None,
                t3_binding: None,
                local_only: true,
                dispatch_local_webhook: false,
                ping_wake: false,
                question: Some(question),
            },
        )
        .map_err(Into::into),
        Delivery::Ping { .. } => send::ping_execute(
            session,
            text,
            20.0,
            caller,
            harness,
            delivery,
            send::PingOptions { question: Some(question), ..Default::default() },
        )
        .map(|out| out.receipt),
        Delivery::Resume => unreachable!("questions never resume providers"),
    });
    match result {
        Ok(receipt) => {
            entry.message_id = receipt.get("message_id").and_then(|id| id.as_str()).map(str::to_owned);
            if receipt.get("fallback").is_some() {
                entry.transport = Some("inbox".into());
                entry.warning = Some("Live nudge unavailable. The question remains queued.".into());
            }
        }
        Err(error) => {
            entry.message_id = error.retained_message_id;
            entry.warning = Some(error.error.message);
        }
    }
    entry.state = if entry.message_id.is_some() { State::Queued } else { State::Failed };
    entry
}

pub(crate) fn collect(
    sender: Recipient<'_>,
    board: &mut Board,
    wait: Duration,
    mut watch: Option<&mut Watch>,
) -> Result<()> {
    if board.question_id.is_none() {
        return Ok(());
    }
    let end = Instant::now() + wait;
    loop {
        let previous = board.replied();
        board.refresh(sender)?;
        if watch.is_some() && board.replied() > previous {
            board.reveal(sender, None)?;
        }
        if !board.pending() || wait.is_zero() {
            return Ok(());
        }
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            board.timed_out = true;
            return Ok(());
        }
        let interval = Duration::from_millis(400).min(remaining);
        if let Some(ui) = watch.as_deref_mut() {
            if !ui.show(board, interval).map_err(terminal_error)? {
                return Ok(());
            }
        } else {
            std::thread::sleep(interval);
        }
    }
}

fn terminal_error(error: std::io::Error) -> EverettError {
    EverettError::new(4, format!("Cannot display questions: {error}"))
}

pub(crate) fn safe_text(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' => '\n',
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

pub(crate) fn state_label(entry: &Entry) -> &'static str {
    match entry.state {
        State::Preview => "Preview",
        State::Queued => "Queued",
        State::PickedUp => "Picked up",
        State::Replied if entry.reply.as_ref().is_some_and(|r| r["from"] == inbox::HUMAN) => "Human",
        State::Replied => "Replied",
        State::Failed => "Failed",
        State::Unknown => "Unknown",
    }
}

fn finish(result: Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("everett: {}", safe_text(&e.message));
            e.code
        }
    }
}

impl Ask {
    pub fn run(mut self, hours: f64) -> i32 {
        if self.demo {
            return finish(demo::run(&self.output));
        }
        finish(with_sender(&crate::host::caller_identity(), |sender| {
            let interactive = self.output.interactive();
            let wait = wait_duration(self.output.wait.unwrap_or(if interactive { 90.0 } else { 0.0 }))?;
            let text = self.text.as_deref().unwrap_or_default();
            if self.to.is_empty() && interactive {
                let mut sessions = registry::scan(hours, false, None, "");
                sessions.retain(|s| {
                    harness::NATIVE.contains(&s.harness.as_str())
                        && !inbox::same_name(&s.id, inbox::HUMAN)
                        && registry::local_target(&s.harness, &s.id).is_some()
                        && (sender.id == inbox::HUMAN || send::refuse_self(s, Some(sender.id)).is_ok())
                });
                if sessions.is_empty() {
                    return Err(invalid("No other local sessions. Start one or try everett ask --demo."));
                }
                self.to = ui::choose(&sessions, text, self.ping, self.dry_run).map_err(terminal_error)?;
                if self.to.is_empty() {
                    return Ok(());
                }
            }
            if interactive && !self.dry_run {
                eprintln!("Asking {}…", self.to.len());
            }
            let board = ask(sender, text, &self.to, hours, self.ping, self.dry_run)?;
            self.output.show(sender, board, wait)
        }))
    }
}

impl Answers {
    pub fn run(self) -> i32 {
        finish(with_sender(&crate::host::caller_identity(), |sender| {
            if self.list {
                self.output.list(&questions::recent(sender)?);
                return Ok(());
            }
            let wait = wait_duration(self.output.wait.unwrap_or(0.0))?;
            self.output.show(sender, questions::recover(sender, self.question_id.as_deref())?, wait)
        }))
    }
}

impl Output {
    fn list(&self, recent: &[questions::Summary]) {
        if self.json {
            println!("{}", serde_json::json!({"questions":recent}));
        } else if recent.is_empty() {
            println!("No retained questions from this sender. Try everett ask --demo.");
        } else {
            for row in recent {
                let time = crate::timefmt::strftime_local("%m-%d %H:%M", row.created_at);
                let missing = row.total - row.sent;
                let note = if missing == 0 { String::new() } else { format!("  ({missing} missing)") };
                println!(
                    "{}  {time}  {:>2}/{:<2}  {}{note}",
                    row.question_id,
                    row.replied,
                    row.total,
                    safe_text(&row.preview).replace('\n', " ")
                );
            }
            println!("\nReopen with everett answers QUESTION_ID");
        }
    }

    fn interactive(&self) -> bool {
        !self.json && crate::tui::interactive()
    }

    fn show(&self, sender: Recipient<'_>, mut board: Board, wait: Duration) -> Result<()> {
        let mut watch =
            if board.pending() && !wait.is_zero() && self.interactive() { Watch::open().ok() } else { None };
        let collected = collect(sender, &mut board, wait, watch.as_mut()).and_then(|()| {
            if watch.is_some() {
                Ok(())
            } else {
                board.reveal(sender, None)
            }
        });
        drop(watch);
        if let Err(error) = collected {
            return Err(EverettError::new(
                error.code,
                format!(
                    "{} Check everett answers {} before resending.",
                    error.message,
                    board.question_id.as_deref().unwrap_or("")
                ),
            ));
        }
        self.print(&board);
        if board.incomplete_delivery() {
            return Err(EverettError::new(
                4,
                "Some receipts are unavailable. Check the original question before sending again.",
            ));
        }
        Ok(())
    }

    fn print(&self, board: &Board) {
        if self.json {
            println!("{}", serde_json::to_string_pretty(&board.report()).unwrap());
            return;
        }
        if board.demo {
            println!("Everett demo · scripted replies in temporary inboxes\n");
        }
        println!("{}", safe_text(&board.text));
        if board.question_id.is_none() {
            println!("Preview only. Nothing sent.");
        } else {
            println!("{} of {} replies", board.replied(), board.total);
        }
        for row in &board.results {
            let transport = row
                .transport
                .as_deref()
                .filter(|t| *t != "inbox" || row.state == State::Preview)
                .map(|t| format!("  {t}"))
                .unwrap_or_default();
            println!("\n{:<10}{}  {}{transport}", state_label(row), row.harness, row.to);
            if let Some(text) = row.reply.as_ref().and_then(|r| r.get("text")).and_then(|t| t.as_str()) {
                for line in safe_text(text).lines() {
                    println!("  {line}");
                }
            }
            if let Some(warning) = &row.warning {
                println!("  {}", safe_text(warning));
            }
        }
        if board.total > board.results.len() {
            println!("\n{} original requests unavailable.", board.total - board.results.len());
        }
        if board.timed_out {
            println!("\nWait ended. You can still collect later replies.");
        }
        if board.demo {
            println!("\nAsk your own sessions with everett ask \"What could block this release?\"");
        } else if let Some(id) = board.question_id.as_deref().filter(|_| board.sent() > 0) {
            if board.results.iter().any(|r| r.state == State::Queued) {
                println!("\nWaiting for pickup. The receiving sessions can check everett_inbox.");
            }
            println!("\nReopen with everett answers {id}");
        }
    }
}
