use std::iter;
use std::sync::OnceLock;

use caseless::Caseless;
use regex::Regex;
use unicode_normalization::char::{canonical_combining_class, compose, decompose_canonical};

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "i", "in", "is", "it",
    "of", "on", "or", "our", "the", "this", "to", "we", "with",
];

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^\W_]+").unwrap())
}

pub(crate) fn words(text: &str) -> Vec<String> {
    word_slices(&text.to_lowercase()).map(str::to_owned).collect()
}

pub(crate) fn word_slices(text: &str) -> impl Iterator<Item = &str> {
    token_re().find_iter(text).map(|word| word.as_str())
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

impl Span {
    fn cover(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

#[derive(Clone, Copy)]
struct Scalar {
    ch: char,
    span: Span,
}

fn original_scalars(text: &str) -> impl Iterator<Item = Scalar> + '_ {
    text.char_indices().map(|(start, ch)| Scalar {
        ch,
        span: Span {
            start,
            end: start + ch.len_utf8(),
        },
    })
}

fn decompose(input: impl Iterator<Item = Scalar>) -> Vec<Scalar> {
    let mut decomposed: Vec<Scalar> = Vec::new();
    let mut marks_start = 0;
    for scalar in input {
        decompose_canonical(scalar.ch, |ch| {
            if canonical_combining_class(ch) == 0 {
                decomposed[marks_start..].sort_by_key(|s| canonical_combining_class(s.ch));
                marks_start = decomposed.len() + 1;
            }
            decomposed.push(Scalar { ch, ..scalar });
        });
    }
    decomposed[marks_start..].sort_by_key(|s| canonical_combining_class(s.ch));
    decomposed
}

// NFD, default case folding, NFC. Each output scalar carries the original
// input range that produced it, including marks consumed by composition.
fn canonical_scalars(text: &str) -> Vec<Scalar> {
    let first = decompose(original_scalars(text));
    let folded = first.into_iter().flat_map(|scalar| {
        iter::once(scalar.ch)
            .default_case_fold()
            .map(move |ch| Scalar { ch, ..scalar })
    });
    let mut composed: Vec<Scalar> = Vec::new();
    let mut starter: Option<usize> = None;
    let mut last_class = 0;
    for scalar in decompose(folded) {
        let class = canonical_combining_class(scalar.ch);
        if let Some(index) = starter.filter(|_| last_class == 0 || last_class < class) {
            let previous = &mut composed[index];
            if let Some(ch) = compose(previous.ch, scalar.ch) {
                previous.ch = ch;
                previous.span = previous.span.cover(scalar.span);
                continue;
            }
        }
        if class == 0 {
            starter = Some(composed.len());
        }
        last_class = class;
        composed.push(scalar);
    }
    composed
}

struct Word {
    text: String,
    span: Span,
}

fn lex(text: &str, spans: impl Iterator<Item = Span>) -> Vec<Word> {
    let mut origins = text
        .char_indices()
        .map(|(offset, _)| offset)
        .zip(spans)
        .peekable();
    token_re()
        .find_iter(text)
        .map(|word| {
            while origins
                .peek()
                .is_some_and(|(offset, _)| *offset < word.start())
            {
                origins.next();
            }
            let (_, mut span) = origins.next().expect("each word starts on a mapped scalar");
            while origins
                .peek()
                .is_some_and(|(offset, _)| *offset < word.end())
            {
                let (_, next) = origins.next().expect("peeked scalar");
                span = span.cover(next);
            }
            Word {
                text: word.as_str().to_owned(),
                span,
            }
        })
        .collect()
}

pub(crate) struct RoutingWords {
    exact: Vec<Word>,
    canonical: Option<Vec<Word>>,
    display_end: usize,
}

impl RoutingWords {
    pub(crate) fn new(text: &str, display_end: usize) -> Self {
        let lower = text.to_lowercase();
        if text.is_ascii() {
            let exact = token_re()
                .find_iter(&lower)
                .map(|word| Word {
                    text: word.as_str().to_owned(),
                    span: Span {
                        start: word.start(),
                        end: word.end(),
                    },
                })
                .collect();
            return Self {
                exact,
                canonical: None,
                display_end,
            };
        }

        // Use whole-string lowercase for exact spelling, including final sigma.
        // Its context-sensitive branch keeps the same scalar count.
        let lower_spans =
            original_scalars(text).flat_map(|s| s.ch.to_lowercase().map(move |_| s.span));
        let exact = lex(&lower, lower_spans);
        let canonical = canonical_scalars(text);
        let normalized: String = canonical.iter().map(|s| s.ch).collect();
        let canonical = lex(&normalized, canonical.into_iter().map(|s| s.span));
        Self {
            exact,
            canonical: Some(canonical),
            display_end,
        }
    }

    fn canonical_words(&self) -> impl Iterator<Item = &Word> {
        self.canonical
            .as_ref()
            .unwrap_or(&self.exact)
            .iter()
            .filter(|word| is_search_term(&word.text))
    }

    pub(crate) fn canonical_terms(&self) -> impl Iterator<Item = &str> {
        self.canonical_words().map(|word| word.text.as_str())
    }

    pub(crate) fn visible_terms(&self) -> impl Iterator<Item = &str> {
        self.canonical_words()
            .filter(|word| word.span.end <= self.display_end)
            .map(|word| word.text.as_str())
    }

    pub(crate) fn visible_spellings(
        &self,
    ) -> impl Iterator<Item = (&str, impl Iterator<Item = &str>)> {
        let end = self
            .exact
            .partition_point(|word| word.span.end <= self.display_end);
        let exact = &self.exact[..end];
        let mut keys = Vec::new();
        if self.canonical.is_some() {
            keys.resize_with(exact.len(), Vec::new);
            // A term may move across a spelling boundary when a mark composes
            // with a separator. Join the two tokenizations on their input spans.
            for word in self.canonical_words() {
                let start = exact.partition_point(|spelling| spelling.span.end <= word.span.start);
                for (spelling, keys) in exact[start..].iter().zip(&mut keys[start..]) {
                    if spelling.span.start >= word.span.end {
                        break;
                    }
                    keys.push(word.text.as_str());
                }
            }
        }
        let mut keys = keys.into_iter();
        exact.iter().filter_map(move |word| {
            let spelling = word.text.as_str();
            let projected = keys.next();
            let ascii_key = projected.is_none().then_some(spelling);
            is_search_term(spelling)
                .then_some((spelling, projected.into_iter().flatten().chain(ascii_key)))
        })
    }
}

pub(crate) fn is_search_term(term: &str) -> bool {
    !STOP_WORDS.contains(&term) && (term.chars().count() > 1 || !term.is_ascii())
}

pub(crate) fn tokens(text: &str) -> Vec<String> {
    words(text)
        .into_iter()
        .filter(|term| is_search_term(term))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_normalization::UnicodeNormalization;

    #[test]
    fn spanned_normalization_agrees_with_canonical_caseless_normalization() {
        for text in [
            "zirconium ≠alpha =\u{338}alpha",
            "Café cafe\u{301} İ ẞ ΟΣ ος ᾈ ﬁ",
            "a\u{345}\u{323}\u{301} \u{301}\u{323}a a\u{301}\u{323}",
            "각 \u{1100}\u{1161}\u{11a8} \u{1100}\u{1161}",
        ] {
            let actual: String = canonical_scalars(text).into_iter().map(|s| s.ch).collect();
            let expected: String = text.chars().nfd().default_case_fold().nfc().collect();
            assert_eq!(actual, expected, "{text:?}");
        }
    }

    #[test]
    fn original_spans_link_retokenized_spellings_and_respect_clipping() {
        let text = "≠alpha =\u{338}alpha";
        let spelling_keys = |words: &RoutingWords| {
            words
                .visible_spellings()
                .map(|(word, keys)| (word.to_owned(), keys.map(str::to_owned).collect::<Vec<_>>()))
                .collect::<Vec<_>>()
        };
        let complete = RoutingWords::new(text, text.len());
        assert_eq!(
            spelling_keys(&complete),
            [
                ("alpha".into(), vec!["alpha".into()]),
                ("\u{338}alpha".into(), vec!["alpha".into()]),
            ],
        );
        let clipped = RoutingWords::new(text, text.len() - 1);
        assert_eq!(
            spelling_keys(&clipped),
            [("alpha".into(), vec!["alpha".into()])]
        );
        assert_eq!(clipped.visible_terms().collect::<Vec<_>>(), ["alpha"]);
        assert_eq!(
            clipped.canonical_terms().collect::<Vec<_>>(),
            ["alpha", "alpha"]
        );
    }
}
