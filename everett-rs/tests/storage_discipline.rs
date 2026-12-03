//! Private files must go through `storage::save`. Replacing a file with `fs::rename`
//! or `fs::copy` creates it under the caller's umask, which made inbox compaction
//! (#236), live records (#246) and a Codex config rewrite (#260) world-readable.
//!
//! Each non-test source file may use these calls no more often than the baseline.
//! New uses fail; removing one fails until the baseline is lowered, so it only shrinks.

use proc_macro2::{Delimiter, Group, Literal, TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const CALLS: &[&str] = &["fs::rename(", "fs::copy("];
const BASELINE: &str = "tests/storage_discipline.baseline";

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}


/// Drop `#[cfg(test)]`-gated items so test code never counts. Tokenize the
/// source instead of matching braces by hand: literals, comments, suffixes,
/// arrays, and macro token trees cannot then masquerade as item boundaries.
fn production_source(text: &str) -> String {
    let stream: TokenStream = text.parse().expect("source must tokenize as Rust");
    filter_cfg_test(stream)
        .to_string()
        .split_whitespace()
        .collect()
}

fn is_cfg_test_attr(tokens: &[TokenTree], index: usize) -> bool {
    let hash_is_attr = matches!(tokens.get(index), Some(TokenTree::Punct(p)) if p.as_char() == '#');
    let Some(TokenTree::Group(bracket)) = tokens.get(index + 1) else {
        return false;
    };
    if !hash_is_attr || bracket.delimiter() != Delimiter::Bracket {
        return false;
    }
    let inner: Vec<TokenTree> = bracket.stream().into_iter().collect();
    let cfg = matches!(inner.first(), Some(TokenTree::Ident(ident)) if *ident == "cfg");
    let Some(TokenTree::Group(args)) = inner.get(1) else {
        return false;
    };
    let mut args_tokens = args.stream().into_iter();
    cfg && inner.len() == 2
        && args.delimiter() == Delimiter::Parenthesis
        && matches!(args_tokens.next(), Some(TokenTree::Ident(test)) if test == "test")
        && args_tokens.next().is_none()
}

fn skip_attributed_item(tokens: &[TokenTree], mut index: usize) -> usize {
    while index < tokens.len() {
        match &tokens[index] {
            TokenTree::Punct(punct) if matches!(punct.as_char(), ';' | ',') => return index + 1,
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => return index + 1,
            _ => index += 1,
        }
    }
    index
}

fn filter_cfg_test(stream: TokenStream) -> TokenStream {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut kept = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if is_cfg_test_attr(&tokens, index) {
            index = skip_attributed_item(&tokens, index + 2);
            continue;
        }
        match &tokens[index] {
            TokenTree::Group(group) => {
                let mut filtered = Group::new(group.delimiter(), filter_cfg_test(group.stream()));
                filtered.set_span(group.span());
                kept.push(TokenTree::Group(filtered));
            }
            // Literals are opaque boundaries for the scanner. Replace them so
            // their contents can never look like a production fs call.
            TokenTree::Literal(_) => kept.push(TokenTree::Literal(Literal::string(""))),
            token => kept.push(token.clone()),
        }
        index += 1;
    }
    kept.into_iter().collect()
}

fn is_test_file(name: &str) -> bool {
    name == "tests.rs"
        || ["_tests.rs", "_model.rs", "_concurrency.rs", "_regressions.rs"].iter().any(|suffix| name.ends_with(suffix))
}

fn production_counts() -> BTreeMap<String, usize> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    let mut counts = BTreeMap::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        if is_test_file(&name) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let production = production_source(&text);
        let count: usize = CALLS.iter().map(|call| production.matches(call).count()).sum();
        if count > 0 {
            counts.insert(file.strip_prefix(root).unwrap().to_string_lossy().to_string(), count);
        }
    }
    counts
}

fn baseline() -> BTreeMap<String, usize> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(BASELINE)).unwrap();
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(path, count)| (path.to_string(), count.parse().unwrap()))
        .collect()
}







#[test]
fn string_literals_are_not_counted_as_calls() {
    let text = "fn write() { let text = \"fs::copy(\"; }\n";
    assert_eq!(0, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn inline_test_enum_variant_does_not_skip_the_next_function() {
    let text = concat!(
        "enum Choice {\n",
        "    #[cfg(test)]\n",
        "    Test,\n",
        "    Production,\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn raw_c_string_does_not_change_item_depth() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn c_string() { let c = cr##\"embedded \" quote { \"##; }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn array_return_type_does_not_end_test_function_skip() {
    let text = concat!(
        "#[cfg(test)]\n",
        "fn helper() -> [u8; 1] {\n",
        "    fs::copy(\"a\", \"b\").unwrap();\n",
        "    [0]\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn string_literal_suffix_does_not_start_raw_string() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn suffix() { m!(\"first\"r\"escaped\\\"}\"); }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn escaped_backslash_character_does_not_overmask() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn chars() { let c = '\\\\'; }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn multibyte_character_array_does_not_expose_following_quote() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn chars() { let xs = ['é', '\"']; }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn same_line_test_item_end_resumes_production_scanning() {
    let text = concat!(
        "/* comment */ #[cfg(test)] mod tests { fn x() {} } fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn raw_identifier_before_macro_string_does_not_start_raw_string() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn raw() { m!(r#r\"escaped\\\"}\"); }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::rename(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn literals_and_comments_do_not_change_item_depth() {
    let text = concat!(
        "#[cfg(test)]\nmod tests {\n",
        "    fn literals() {\n",
        "        let a = \"{\"; let b = r#\"{\"#; let c = '{'; let d = b\"{\"; let e = '\\u{7b}';\n",
        "        // {\n",
        "        /* { */\n",
        "    }\n",
        "}\n",
        "fn write(path: &Path) {\n",
        "    fs::copy(path, path).unwrap();\n",
        "}\n",
    );
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn brace_literal_inside_test_module_does_not_swallow_production_code() {
    let text = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn literal() {\n        let brace = \"{\";\n    }\n}\nfn write(path: &Path) {\n    fs::copy(path, path).unwrap();\n}\n";
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn test_item_on_the_attribute_line_does_not_swallow_the_next_item() {
    let text = "#[cfg(test)] mod tests;\nfn write(path: &Path) {\n    fs::rename(path, path).unwrap();\n}\n";
    assert_eq!(1, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn test_module_block_still_hides_its_calls() {
    let text = "#[cfg(test)]\nmod tests {\n    fn write() {\n        fs::rename(\"a\", \"b\").unwrap();\n    }\n}\n";
    assert_eq!(0, CALLS.iter().map(|c| production_source(text).matches(c).count()).sum::<usize>());
}

#[test]
fn replacing_files_stays_within_the_baseline() {
    let allowed = baseline();
    let found = production_counts();
    let mut problems = Vec::new();
    for (file, count) in &found {
        let limit = allowed.get(file).copied().unwrap_or(0);
        if *count > limit {
            problems.push(format!(
                "{file}: {count} fs::rename/fs::copy calls, baseline {limit}. Write private files with \
                 crate::storage::save(path, bytes) (0600 temp file, fsync, atomic persist) instead of creating \
                 them under the umask."
            ));
        }
    }
    for (file, limit) in &allowed {
        let count = found.get(file).copied().unwrap_or(0);
        if count < *limit {
            problems.push(format!("{file}: now {count}, baseline {limit}. Lower the line in {BASELINE}."));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
