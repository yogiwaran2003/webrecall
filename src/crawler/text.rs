//! Plain-text responses (raw source files, Markdown files, text docs) -> Markdown for indexing.
//!
//! Markdown files are indexed as they are. Anything else is treated as source code and split
//! into fenced pieces of roughly 40 lines, each under a "Lines a–b" heading, so search results
//! point at a precise location instead of one giant chunk.

use reqwest::Url;

/// Target size of one code piece, in characters.
const PIECE_CHARS: usize = 1200;
/// Longer lines (minified code) are cut so a single line cannot make a huge chunk.
const MAX_LINE_CHARS: usize = 400;

/// Last path segment, or the host for a bare domain.
pub fn file_name(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut s| s.rfind(|p| !p.is_empty()).map(str::to_string))
        .or_else(|| url.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

fn extension(path: &str) -> String {
    path.rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.').map(|(_, e)| e.to_lowercase()))
        .unwrap_or_default()
}

pub fn is_markdown(path: &str, content_type: &str) -> bool {
    content_type.contains("markdown")
        || matches!(extension(path).as_str(), "md" | "markdown" | "mdx")
}

fn language(path: &str) -> &'static str {
    match extension(path).as_str() {
        "rs" => "rust",
        "py" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "cs" => "csharp",
        "rb" => "ruby",
        "php" => "php",
        "swift" => "swift",
        "sh" | "bash" | "zsh" => "bash",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" => "json",
        "sql" => "sql",
        "html" | "htm" => "html",
        "css" => "css",
        _ => "",
    }
}

/// A fence longer than any backtick run at the start of a line inside `code`, so code that
/// itself contains ``` (doc-comment examples, Markdown in strings) cannot close it early.
fn fence_for(code: &str) -> String {
    let longest = code
        .lines()
        .map(|l| l.trim_start().chars().take_while(|&c| c == '`').count())
        .max()
        .unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

/// Convert a plain-text response to Markdown. `title` becomes the top-level heading.
pub fn to_markdown(title: &str, path: &str, content_type: &str, body: &str) -> String {
    if is_markdown(path, content_type) {
        return body.to_string();
    }
    let lang = language(path);
    let mut out = format!("# {title}\n\n");
    let mut piece = String::new();
    let mut first_line = 1;

    let flush = |piece: &mut String, from: usize, to: usize, out: &mut String| {
        if piece.trim().is_empty() {
            piece.clear();
            return;
        }
        let fence = fence_for(piece);
        out.push_str(&format!(
            "## Lines {from}–{to}\n\n{fence}{lang}\n{}{fence}\n\n",
            piece
        ));
        piece.clear();
    };

    let lines: Vec<&str> = body.lines().collect();
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let line: String = raw.chars().take(MAX_LINE_CHARS).collect();
        piece.push_str(&line);
        piece.push('\n');
        // Prefer to break at a blank line once the piece is reasonably full.
        let full = piece.len() >= PIECE_CHARS
            || (piece.len() >= PIECE_CHARS * 2 / 3 && line.trim().is_empty());
        if full {
            flush(&mut piece, first_line, n, &mut out);
            first_line = n + 1;
        }
    }
    flush(&mut piece, first_line, lines.len(), &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crawler::chunker::chunk_markdown;

    #[test]
    fn names_and_detection() {
        assert_eq!(
            file_name(&Url::parse("https://x.dev/a/b/select.rs").unwrap()),
            "select.rs"
        );
        assert_eq!(file_name(&Url::parse("https://x.dev/").unwrap()), "x.dev");
        assert!(is_markdown("/docs/README.md", "text/plain"));
        assert!(is_markdown("/notes", "text/markdown; charset=utf-8"));
        assert!(!is_markdown("/src/lib.rs", "text/plain"));
    }

    #[test]
    fn markdown_files_pass_through() {
        assert_eq!(
            to_markdown("t", "/README.md", "text/plain", "# Hi\n\ntext"),
            "# Hi\n\ntext"
        );
    }

    #[test]
    fn code_is_split_into_located_pieces() {
        let code: String = (1..=200)
            .map(|i| format!("let value_{i} = compute({i}); // step {i}\n"))
            .collect();
        let md = to_markdown("lib.rs · a/b", "/src/lib.rs", "text/plain", &code);
        let chunks = chunk_markdown(&md);
        assert!(
            chunks.len() >= 4,
            "expected several pieces, got {}",
            chunks.len()
        );
        assert!(
            chunks[0].heading.starts_with("lib.rs · a/b > Lines 1–"),
            "{}",
            chunks[0].heading
        );
        assert!(chunks.iter().all(|c| c.content.starts_with("```rust")));
        assert!(chunks.iter().any(|c| c.content.contains("value_200")));
        let last = &chunks.last().unwrap().heading;
        assert!(last.ends_with("–200"), "{last}");
    }

    #[test]
    fn inner_backticks_and_hash_comments_do_not_break_pieces() {
        let code = "/// Example:\n/// ```\n/// let x = 1;\n/// ```\n```\nnot a fence close\n```\n# not a heading\nfn main() {}\n";
        let md = to_markdown("x.rs · a/b", "/x.rs", "text/plain", code);
        let chunks = chunk_markdown(&md);
        assert_eq!(chunks.len(), 1, "{chunks:?}");
        assert!(chunks[0].content.starts_with("````rust"));
        assert!(
            chunks[0].content.contains("# not a heading") && chunks[0].content.contains("fn main")
        );
    }
}
