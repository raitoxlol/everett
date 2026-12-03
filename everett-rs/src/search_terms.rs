use std::sync::OnceLock;

use regex::Regex;

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "i", "in", "is", "it",
    "of", "on", "or", "our", "the", "this", "to", "we", "with",
];

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^\W_]+").unwrap())
}

pub(crate) fn words(text: &str) -> Vec<String> {
    normalized_words_through(&text.to_lowercase(), usize::MAX)
}

pub(crate) fn words_through(text: &str, display_end: usize) -> Vec<String> {
    // Map the display boundary through expansions such as İ to i + combining dot.
    // Greek final sigma changes spelling with context but occupies the same width.
    let normalized_end = text[..display_end].to_lowercase().len();
    normalized_words_through(&text.to_lowercase(), normalized_end)
}

fn normalized_words_through(text: &str, end: usize) -> Vec<String> {
    token_re().find_iter(text)
        .take_while(|word| word.end() <= end)
        .map(|word| word.as_str().to_string())
        .collect()
}

pub(crate) fn is_search_term(term: &str) -> bool {
    !STOP_WORDS.contains(&term) && (term.chars().count() > 1 || !term.is_ascii())
}

pub(crate) fn tokens(text: &str) -> Vec<String> {
    words(text).into_iter().filter(|term| is_search_term(term)).collect()
}
