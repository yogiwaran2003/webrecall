//! Header-aware Markdown chunker.
//!
//! Splits on `#`/`##`/`###` headings (ignoring `#` inside fenced code blocks), keeps a
//! breadcrumb of parent headings, and splits oversized sections on blank lines without
//! ever breaking a fenced code block.

pub const MAX_CHUNK_CHARS: usize = 1500;

#[derive(Debug, Clone, PartialEq)]
pub struct RawChunk {
    pub heading: String,
    pub content: String,
}

fn heading_level(line: &str) -> Option<(usize, &str)> {
    // CommonMark: a line indented by 4+ spaces (or a tab) is code, never a heading.
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 || line[indent..].starts_with('\t') {
        return None;
    }
    let t = &line[indent..];
    let hashes = t.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
        Some((hashes, t[hashes..].trim()))
    } else {
        None
    }
}

/// Replace Markdown links `[label](target)` with just `label`, and drop images
/// `![alt](src)` entirely. HTML-to-Markdown conversion turns heading anchors
/// (`<h2><a href="#x">Title</a></h2>`) and navigation into links, which would otherwise end up
/// in breadcrumbs and snippets.
///
/// Only targets that look like a URL or path count as links, so code such as
/// `handlers[0](req)` is left alone.
pub fn strip_md_links(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some((label, next)) = parse_link(&chars, i)
        {
            if out.ends_with('!') {
                out.pop(); // image: keep nothing
            } else {
                out.push_str(&strip_md_links(&label));
            }
            i = next;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_string()
}

/// If a Markdown link starts at `start` (the `[`), return its label and the index just past
/// the closing `)`.
fn parse_link(chars: &[char], start: usize) -> Option<(String, usize)> {
    // Matching `]`, allowing nested brackets in the label.
    let mut depth = 0;
    let mut close = None;
    for (j, &c) in chars.iter().enumerate().skip(start) {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = close + 2 + chars[close + 2..].iter().position(|&ch| ch == ')')?;
    let target: String = chars[close + 2..end].iter().collect();
    // `[text](url "title")` is valid Markdown: only the part before a space is the URL.
    let url = target.split_whitespace().next().unwrap_or("");
    let looks_like_link = url.starts_with(['/', '#', '.', '?'])
        || url.contains("://")
        || url.starts_with("mailto:")
        || url.contains('/')
        // Relative links to pages, e.g. rustdoc's `fn.from_extractor.html`.
        || [".html", ".htm", ".md"].iter().any(|ext| url.ends_with(ext))
        || url.contains(".html#");
    if !looks_like_link {
        return None;
    }
    let label: String = chars[start + 1..close].iter().collect();
    Some((label, end + 1))
}

/// Heading text for breadcrumbs: links reduced to their labels, and permalink symbols that
/// doc generators attach to headings (`§`, `¶`, `#`, `🔗`) removed from the ends.
pub fn clean_heading(text: &str) -> String {
    let t = strip_md_links(text);
    t.trim_matches(|c: char| c.is_whitespace() || matches!(c, '§' | '¶' | '#' | '🔗'))
        .to_string()
}

/// Tracks fenced code blocks the CommonMark way: a fence opens with 3+ backticks or tildes and
/// closes only with the same character, at least as many of them, and nothing after them. So a
/// ```` fence can contain ``` lines (doc examples inside source files) without closing early.
#[derive(Default)]
struct FenceState(Option<(char, usize)>);

impl FenceState {
    fn in_fence(&self) -> bool {
        self.0.is_some()
    }

    fn update(&mut self, line: &str) {
        let t = line.trim_start();
        let Some(c @ ('`' | '~')) = t.chars().next() else {
            return;
        };
        let n = t.chars().take_while(|&x| x == c).count();
        if n < 3 {
            return;
        }
        match self.0 {
            None => self.0 = Some((c, n)),
            Some((open_c, open_n)) => {
                if c == open_c && n >= open_n && t[n..].trim().is_empty() {
                    self.0 = None;
                }
            }
        }
    }
}

/// Split a section body into blocks separated by blank lines (outside code fences).
fn blocks(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut fence = FenceState::default();
    for line in body.lines() {
        fence.update(line);
        if line.trim().is_empty() && !fence.in_fence() {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        } else {
            cur.push_str(line);
            cur.push('\n');
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn pack(heading: &str, body: &str, out: &mut Vec<RawChunk>) {
    let mut cur = String::new();
    for block in blocks(body) {
        if !cur.is_empty() && cur.len() + block.len() + 1 > MAX_CHUNK_CHARS {
            out.push(RawChunk {
                heading: heading.to_string(),
                content: cur.trim().to_string(),
            });
            cur.clear();
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(&block);
    }
    if !cur.trim().is_empty() {
        out.push(RawChunk {
            heading: heading.to_string(),
            content: cur.trim().to_string(),
        });
    }
}

pub fn chunk_markdown(md: &str) -> Vec<RawChunk> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut heading = String::new();
    let mut body = String::new();
    let mut fence = FenceState::default();

    for line in md.lines() {
        fence.update(line);
        let h = if fence.in_fence() {
            None
        } else {
            heading_level(line)
        };
        if let Some((level, text)) = h
            && level <= 3
        {
            pack(&heading, &body, &mut out);
            body.clear();
            while stack.last().is_some_and(|(l, _)| *l >= level) {
                stack.pop();
            }
            stack.push((level, clean_heading(text)));
            heading = stack
                .iter()
                .map(|(_, t)| t.as_str())
                .collect::<Vec<_>>()
                .join(" > ");
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    pack(&heading, &body, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_headings_with_breadcrumbs() {
        let md = "# Guide\nintro\n\n## Install\nrun cargo\n\n## Usage\nuse it\n";
        let c = chunk_markdown(md);
        assert_eq!(c.len(), 3);
        assert_eq!(c[1].heading, "Guide > Install");
        assert_eq!(c[2].heading, "Guide > Usage");
    }

    #[test]
    fn heading_links_are_reduced_to_their_text() {
        let md = "# [Guide](#guide)\nintro\n\n## [Install `cargo`](#install) now\nrun it\n";
        let c = chunk_markdown(md);
        assert_eq!(c[1].heading, "Guide > Install `cargo` now");
        assert_eq!(strip_md_links("a [b [c]](https://u.dev) d"), "a b [c] d");
        assert_eq!(strip_md_links("no link [here] (x)"), "no link [here] (x)");
    }

    #[test]
    fn links_images_and_code_lookalikes() {
        assert_eq!(
            strip_md_links(
                "[Async](/en/topic/async/) [Crates/Tokio](/en/topic/cratestokio/) The macro"
            ),
            "Async Crates/Tokio The macro"
        );
        assert_eq!(
            strip_md_links("Logo ![logo](https://x.dev/l.png) here"),
            "Logo  here"
        );
        assert_eq!(
            strip_md_links("[Raw](https://github.com/a/b/raw/x \"Raw file\")"),
            "Raw"
        );
        assert_eq!(
            strip_md_links(
                "Use [`from_extractor`](fn.from_extractor.html \"fn axum::middleware::from_extractor\") here"
            ),
            "Use `from_extractor` here"
        );
        assert_eq!(
            strip_md_links("[Next](struct.Next.html#method.run)"),
            "Next"
        );
        // Not links: code that happens to look like `[..](..)`.
        assert_eq!(
            strip_md_links("let r = handlers[0](req);"),
            "let r = handlers[0](req);"
        );
        assert_eq!(strip_md_links("arr[i](x, y)"), "arr[i](x, y)");
    }

    #[test]
    fn heading_permalink_symbols_are_removed() {
        assert_eq!(clean_heading("§Examples"), "Examples");
        assert_eq!(clean_heading("Install ¶"), "Install");
        assert_eq!(clean_heading("[Usage](#usage) [#](#usage)"), "Usage");
        assert_eq!(clean_heading("C# basics"), "C# basics");
    }

    #[test]
    fn indented_hash_lines_are_code_not_headings() {
        let md = "# Guide\nExample:\n\n    # a python comment\n    x = 1\n\n   ## Three spaces is still a heading\nok";
        let c = chunk_markdown(md);
        let headings: Vec<&str> = c.iter().map(|c| c.heading.as_str()).collect();
        assert_eq!(
            headings,
            vec!["Guide", "Guide > Three spaces is still a heading"],
            "{c:?}"
        );
        assert!(c[0].content.contains("# a python comment"));
    }

    #[test]
    fn hash_inside_code_fence_is_not_a_heading() {
        let md = "# T\n```bash\n# comment\necho hi\n```\n";
        let c = chunk_markdown(md);
        assert_eq!(c.len(), 1);
        assert!(c[0].content.contains("# comment"));
    }

    #[test]
    fn longer_fences_contain_shorter_ones() {
        let md = "# T\n````md\n```\n# inside\n```\n\nstill inside\n````\n\n## After\nout";
        let c = chunk_markdown(md);
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(c[0].content.contains("# inside") && c[0].content.contains("still inside"));
        assert_eq!(c[1].heading, "T > After");
    }

    #[test]
    fn big_code_block_is_never_split() {
        let code = format!("```\n{}\n```\n", "x = 1\n".repeat(600));
        let md = format!("# T\n{code}");
        let c = chunk_markdown(&md);
        assert_eq!(c.len(), 1);
        assert!(c[0].content.starts_with("```") && c[0].content.ends_with("```"));
    }

    #[test]
    fn long_sections_split_on_paragraphs() {
        let para = "word ".repeat(100);
        let md = format!("# T\n{para}\n\n{para}\n\n{para}\n\n{para}\n");
        assert!(chunk_markdown(&md).len() >= 2);
    }
}
