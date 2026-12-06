//! HTML cleaning and HTML -> Markdown conversion.

use anyhow::Result;
use reqwest::Url;
use scraper::{Html, Selector};

#[derive(Debug, Clone)]
pub struct Page {
    pub title: String,
    pub markdown: String,
    pub links: Vec<Url>,
}

const NOISE: &str = "script, style, noscript, nav, footer, aside, form, iframe, svg, template, \
[role=navigation], [aria-hidden=true]";

/// Interface elements that doc generators put inside the content area: copy buttons, heading
/// permalink anchors (rustdoc `§`, Sphinx `¶`, Docusaurus/VitePress `#`), rustdoc's
/// "collapse all docs" toggle and `[src]` links, and screen-reader-only text.
const CHROME: &str = "button, [role=button], rustdoc-toolbar, #toggle-all-docs, .out-of-band, \
a.src, a.srclink, a.anchor, a.headerlink, a.hash-link, a.header-anchor, a.heading-anchor, \
a.anchorjs-link, a.zola-anchor, a.direct-link, .copy-button, [data-clipboard-text], \
.sr-only, .visually-hidden, a[href^=\"javascript:\"]";

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static selector is valid")
}

pub fn parse_page(html: &str, base: &Url) -> Result<Page> {
    let mut doc = Html::parse_document(html);

    let title = doc
        .select(&sel("title"))
        .next()
        .map(|e| e.text().collect::<String>())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            doc.select(&sel("h1"))
                .next()
                .map(|e| e.text().collect::<String>())
        })
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();

    // Strip page chrome before choosing the content root.
    let noise_ids: Vec<_> = doc
        .select(&sel(NOISE))
        .chain(doc.select(&sel(CHROME)))
        .map(|e| e.id())
        .collect();
    for id in noise_ids {
        if let Some(mut node) = doc.tree.get_mut(id) {
            node.detach();
        }
    }

    let root = ["main", "[role=main]", "article", "body"]
        .iter()
        .find_map(|s| doc.select(&sel(s)).next());
    let (root_html, links) = match root {
        Some(el) => {
            let links = el
                .select(&sel("a[href]"))
                .filter_map(|a| a.value().attr("href"))
                .filter_map(|h| base.join(h).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .map(|mut u| {
                    u.set_fragment(None);
                    u
                })
                .collect();
            (el.html(), links)
        }
        None => (doc.root_element().html(), vec![]),
    };

    let markdown = htmd::convert(ensure_code_in_pre(&root_html))?;
    Ok(Page {
        title,
        markdown: tidy(&markdown),
        links,
    })
}

/// Wrap the contents of `<pre>` blocks that have no `<code>` child in `<code>`. Sphinx (Python
/// docs) and other generators emit bare `<pre>`, which the converter would otherwise turn into
/// unfenced indented text, losing the code block and letting `# comments` look like headings.
fn ensure_code_in_pre(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while let Some(start) = rest.find("<pre") {
        let after = &rest[start + 4..];
        // `<pre>` or `<pre attr=...>`, not e.g. `<preview>`.
        if !after.starts_with(['>', ' ', '\t', '\n', '\r']) {
            out.push_str(&rest[..start + 4]);
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        let open_end = start + 4 + gt + 1;
        let Some(close_rel) = rest[open_end..].find("</pre>") else {
            break;
        };
        let close = open_end + close_rel;
        let inner = &rest[open_end..close];
        out.push_str(&rest[..open_end]);
        if inner.trim_start().starts_with("<code") {
            out.push_str(inner);
        } else {
            out.push_str("<code>");
            out.push_str(inner);
            out.push_str("</code>");
        }
        out.push_str("</pre>");
        rest = &rest[close + "</pre>".len()..];
    }
    out.push_str(rest);
    out
}

/// Collapse runs of blank lines and trim trailing spaces (outside code fences is not
/// distinguished; blank-line collapsing inside code is harmless for search).
fn tidy(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut blank = 0;
    for line in md.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HTML: &str = r##"<html><head><title> Tokio  Guide </title><style>.x{}</style></head><body>
<nav><a href="/home">NAVIGATION-NOISE</a></nav>
<main>
  <h1>Spawning</h1>
  <p>Use <code>tokio::spawn</code> to run tasks.</p>
  <pre><code class="language-rust">let h = tokio::spawn(async {});</code></pre>
  <a href="/docs/channels#top">Channels</a>
  <a href="https://other.example/x">External</a>
  <a href="mailto:a@b.c">mail</a>
</main>
<footer>FOOTER-NOISE</footer>
<script>alert('SCRIPT-NOISE')</script></body></html>"##;

    #[test]
    fn strips_doc_generator_chrome() {
        let html = r##"<html><body><main>
<h1>Macro <a href="#">select</a><button id="copy-path" title="Copy item path">Copy item path</button>
<span class="out-of-band"><a class="src" href="../src/x.rs.html">Source</a>
<a id="toggle-all-docs" href="javascript:void(0)" title="collapse all docs">[<span>−</span>]</a></span></h1>
<h2 id="examples">Examples<a href="#examples" class="anchor">§</a></h2>
<h2 id="py">Install<a class="headerlink" href="#py">¶</a></h2>
<h2 id="d">Usage<a class="hash-link" href="#d" aria-label="Direct link">#</a></h2>
<p>Waits on multiple branches. <span class="sr-only">(opens in new tab)</span></p>
</main></body></html>"##;
        let p = parse_page(html, &Url::parse("https://docs.rs/tokio/").unwrap()).unwrap();
        for noise in [
            "Copy item path",
            "collapse all docs",
            "Source",
            "§",
            "¶",
            "opens in new tab",
        ] {
            assert!(
                !p.markdown.contains(noise),
                "{noise} leaked: {}",
                p.markdown
            );
        }
        assert!(
            !p.markdown.contains("Usage#") && !p.markdown.contains("Usage [#]"),
            "{}",
            p.markdown
        );
        assert!(p.markdown.contains("Waits on multiple branches."));
        assert!(p.markdown.contains("Examples") && p.markdown.contains("Install"));
    }

    #[test]
    fn bare_pre_blocks_become_fenced_code() {
        // Shape of a Sphinx (docs.python.org) code example: <pre> without <code>.
        let html = r##"<html><body><main><h2>Awaitables<a class="headerlink" href="#a">¶</a></h2>
<div class="highlight-python3 notranslate"><div class="highlight"><pre><span></span><span class="k">async</span> <span class="k">def</span> <span class="nf">main</span><span class="p">():</span>
    <span class="c1"># this is also valid:</span>
    <span class="k">await</span> <span class="n">asyncio</span><span class="o">.</span><span class="n">gather</span><span class="p">()</span>
</pre></div></div><p>After the example.</p></main></body></html>"##;
        let p = parse_page(
            html,
            &Url::parse("https://docs.python.org/3/x.html").unwrap(),
        )
        .unwrap();
        assert!(
            p.markdown.contains("```"),
            "code must be fenced: {}",
            p.markdown
        );
        let chunks = crate::crawler::chunker::chunk_markdown(&p.markdown);
        assert!(
            chunks.iter().all(|c| c.heading == "Awaitables"),
            "{chunks:?}"
        );
        assert!(chunks[0].content.contains("# this is also valid:"));
    }

    #[test]
    fn ensure_code_in_pre_leaves_other_markup_alone() {
        assert_eq!(
            ensure_code_in_pre("<pre>x</pre>"),
            "<pre><code>x</code></pre>"
        );
        assert_eq!(
            ensure_code_in_pre("<pre class=\"a\"><code>x</code></pre>"),
            "<pre class=\"a\"><code>x</code></pre>"
        );
        assert_eq!(
            ensure_code_in_pre("<preview>x</preview>"),
            "<preview>x</preview>"
        );
        assert_eq!(ensure_code_in_pre("no pre here"), "no pre here");
    }

    #[test]
    fn extracts_clean_markdown_and_links() {
        let base = Url::parse("https://example.com/docs/intro").unwrap();
        let p = parse_page(HTML, &base).unwrap();
        assert_eq!(p.title, "Tokio Guide");
        assert!(p.markdown.contains("Spawning"));
        assert!(p.markdown.contains("tokio::spawn"));
        assert!(
            p.markdown.contains("```"),
            "code block should be fenced: {}",
            p.markdown
        );
        for noise in ["NAVIGATION-NOISE", "FOOTER-NOISE", "SCRIPT-NOISE"] {
            assert!(
                !p.markdown.contains(noise),
                "{noise} leaked: {}",
                p.markdown
            );
        }
        let links: Vec<String> = p.links.iter().map(|u| u.to_string()).collect();
        assert_eq!(
            links,
            vec![
                "https://example.com/docs/channels",
                "https://other.example/x"
            ]
        );
    }
}
