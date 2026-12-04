use std::borrow::Cow;
use std::sync::OnceLock;

use caseless::Caseless;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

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

pub(crate) struct RoutingWords {
    pub(crate) exact: BoundaryWords,
    canonical: Option<BoundaryWords>,
}

impl RoutingWords {
    pub(crate) fn new(text: &str, display_end: usize) -> Self {
        let exact = words_at_boundary(text, display_end);
        let canonical = (!text.is_ascii()).then(|| {
            let full = canonical_text(text);
            let visible_end = if display_end == text.len() {
                full.len()
            } else {
                // Normalization can compose across the cutoff. Count only
                // whole words in the prefix shared with the normalized display.
                let visible = canonical_text(&text[..display_end]);
                full.bytes()
                    .zip(visible.bytes())
                    .take_while(|(full, visible)| full == visible)
                    .count()
            };
            lex_at_boundary(&full, visible_end)
        });
        Self { exact, canonical }
    }

    pub(crate) fn canonical(&self) -> &BoundaryWords {
        self.canonical.as_ref().unwrap_or(&self.exact)
    }
}

fn words_at_boundary(text: &str, display_end: usize) -> BoundaryWords {
    let normalized = text.to_lowercase();
    // Map the display boundary through expansions such as İ to i + combining dot.
    // Greek final sigma changes spelling with context but occupies the same width.
    let normalized_end = if display_end == text.len() {
        normalized.len()
    } else {
        text[..display_end].to_lowercase().len()
    };
    lex_at_boundary(&normalized, normalized_end)
}

fn lex_at_boundary(text: &str, visible_end: usize) -> BoundaryWords {
    let mut visible_count = 0;
    let all = token_re().find_iter(text).map(|word| {
        visible_count += usize::from(word.end() <= visible_end);
        word.as_str().to_string()
    }).collect();
    BoundaryWords { all, visible_count }
}

pub(crate) fn is_search_term(term: &str) -> bool {
    !STOP_WORDS.contains(&term) && (term.chars().count() > 1 || !term.is_ascii())
}

fn canonical_text(text: &str) -> String {
    text.chars().nfd().default_case_fold().nfc().collect()
}

// Group submitted spellings after exact tokenization.
pub(crate) fn canonical_word(word: &str) -> Cow<'_, str> {
    if word.is_ascii() {
        Cow::Borrowed(word)
    } else {
        Cow::Owned(canonical_text(word))
    }
}

pub(crate) fn search_words(words: &[String]) -> impl Iterator<Item = &str> {
    words.iter().map(String::as_str).filter(|word| is_search_term(word))
}

pub(crate) fn tokens(text: &str) -> Vec<String> {
    words(text).into_iter().filter(|term| is_search_term(term)).collect()
}
