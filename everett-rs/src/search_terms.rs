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
    words_at_boundary(text, text.len()).all
}

pub(crate) struct BoundaryWords {
    pub(crate) all: Vec<String>,
    visible_count: usize,
}

impl BoundaryWords {
    pub(crate) fn visible(&self) -> &[String] {
        &self.all[..self.visible_count]
    }
}

pub(crate) fn words_at_boundary(text: &str, display_end: usize) -> BoundaryWords {
    let normalized = text.to_lowercase();
    // Map the display boundary through expansions such as İ to i + combining dot.
    // Greek final sigma changes spelling with context but occupies the same width.
    let normalized_end = if display_end == text.len() {
        normalized.len()
    } else {
        text[..display_end].to_lowercase().len()
    };
    let mut visible_count = 0;
    let all = token_re().find_iter(&normalized).map(|word| {
        visible_count += usize::from(word.end() <= normalized_end);
        word.as_str().to_string()
    }).collect();
    BoundaryWords { all, visible_count }
}

pub(crate) fn is_search_term(term: &str) -> bool {
    !STOP_WORDS.contains(&term) && (term.chars().count() > 1 || !term.is_ascii())
}

pub(crate) fn tokens(text: &str) -> Vec<String> {
    words(text).into_iter().filter(|term| is_search_term(term)).collect()
}
