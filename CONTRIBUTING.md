# Contributing to webrecall

Thanks for your interest. Bug reports, extraction fixes and documentation improvements are all
welcome.

## Getting started

You need Rust (install with [rustup](https://rustup.rs)). The default build needs Rust 1.88+;
the `embeddings` feature needs 1.92+.

```bash
git clone https://github.com/yogiwaran2003/webrecall
cd webrecall
cargo test                                     # no internet needed
cargo run -- query "anything" --live           # needs a search backend, see the README
```

Before opening a pull request, run the same checks as CI:

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all
```

## Reporting a bad extraction

The most common and most useful report: a page whose search results contain menus, buttons,
cookie banners or other clutter, or miss the actual content. Please include:

- the URL;
- the query you ran;
- what the snippet or heading showed, and what you expected.

A fix usually means a CSS selector in `src/crawler/parser.rs` plus a small HTML test case.

## Good first issues

- **Strip Markdown emphasis from snippets.** Snippets can contain `**bold**` and `* ` list
  markers. Remove them in `snippet()` in `src/lib.rs` without breaking identifiers such as
  `__init__` or `a*b`.
- **Drop tag lines from blog platforms.** dev.to pages start with lines like
  `#beginners #rust #tutorial`. Find the element and add it to the noise selectors.
- **Process pages in parallel.** Parsing and indexing a large page happens on the task that
  waits for downloads, so it can push a search past its time budget. Move extraction into
  `spawn_blocking` in `src/crawler/pipeline.rs`.
- **Honour `Crawl-delay`** from robots.txt in `src/crawler/robots.rs` and `fetcher.rs`.
- **Re-check robots.txt after cross-host redirects** in `src/crawler/fetcher.rs`.
- **Add evaluation queries.** Extend `eval/` with pages and labelled queries from documentation
  you know well; a larger test set makes the quality numbers more meaningful.

## Code style

- Keep the library (`src/lib.rs` and modules) independent of the CLI and servers.
- Every bug fix comes with a test that fails without it.
- Tests must not need the internet: use the small local HTTP servers in `tests/` as examples.
- Prefer clear names and short comments that explain *why*, not *what*.

## License

By contributing, you agree that your contributions are licensed under the same terms as the
project: MIT OR Apache-2.0.
