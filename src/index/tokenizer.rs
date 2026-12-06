//! Code-aware tokenizer.
//!
//! Keeps identifiers like `tokio::spawn`, `async_trait`, `cargo-dist` intact AND
//! also emits their parts (`tokio`, `spawn`, `async`, `trait`, ...) so that a query
//! for `spawn` still finds `tokio::spawn`. The same function is used for indexing
//! and querying, so behaviour stays symmetric.

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "if", "in", "into", "is", "it",
    "no", "not", "of", "on", "or", "such", "that", "the", "their", "then", "there", "these",
    "they", "this", "to", "was", "will", "with",
];

fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-' || c == ':'
}

fn is_joiner(c: char) -> bool {
    c == ':' || c == '_' || c == '-'
}

fn push_if_valid(out: &mut Vec<String>, tok: &str) {
    if tok.chars().count() >= 2 && !STOP_WORDS.contains(&tok) {
        out.push(tok.to_string());
    }
}

pub fn tokenize(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    for raw in lower.split(|c: char| !is_token_char(c)) {
        let whole = raw.trim_matches(is_joiner);
        if whole.is_empty() {
            continue;
        }
        push_if_valid(&mut out, whole);
        if whole.contains(is_joiner) {
            for part in whole.split(is_joiner) {
                if !part.is_empty() && part != whole {
                    push_if_valid(&mut out, part);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_identifiers_and_parts() {
        let t = tokenize("Use tokio::spawn with async_trait and cargo-dist.");
        for want in [
            "tokio::spawn",
            "tokio",
            "spawn",
            "async_trait",
            "async",
            "trait",
            "cargo-dist",
            "cargo",
            "dist",
        ] {
            assert!(t.contains(&want.to_string()), "missing {want}: {t:?}");
        }
    }

    #[test]
    fn drops_stop_words_and_single_chars() {
        assert_eq!(tokenize("a b the of rust"), vec!["rust".to_string()]);
    }

    #[test]
    fn trims_trailing_punctuation() {
        assert_eq!(tokenize("note: hello-"), vec!["note", "hello"]);
    }
}
