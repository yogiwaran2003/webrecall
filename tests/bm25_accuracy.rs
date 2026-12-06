use std::path::PathBuf;
use webrecall::Engine;
/// A fresh index path for one test. A counter (not the clock) makes names unique: tests run in
/// parallel, and macOS and Windows clocks are too coarse to tell them apart.
fn temp_db(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("webrecall-{name}-{}-{n}.redb", std::process::id()));
    // A crashed earlier run with the same process id may have left this file behind.
    let _ = std::fs::remove_file(&path);
    path
}

const TOKIO: &str = "# Tokio\n\n## Spawning\nUse tokio::spawn to run an async task on the runtime. \
The spawn function returns a JoinHandle.\n\n## Channels\nmpsc channels pass messages between tasks.\n";
const SERDE: &str = "# Serde\n\n## Derive\nAdd #[derive(Serialize, Deserialize)] to structs. \
Serde handles JSON via serde_json.\n";
const CARGO: &str =
    "# Cargo\n\n## Releasing\nUse cargo-dist to build release binaries for every platform.\n";

fn engine(name: &str) -> (Engine, PathBuf) {
    let path = temp_db(name);
    let e = Engine::open(&path).unwrap();
    e.add_markdown("https://docs.rs/tokio", "Tokio", TOKIO)
        .unwrap();
    e.add_markdown("https://serde.rs", "Serde", SERDE).unwrap();
    e.add_markdown("https://doc.rust-lang.org/cargo", "Cargo", CARGO)
        .unwrap();
    (e, path)
}

#[test]
fn identifier_query_finds_right_doc() {
    let (e, path) = engine("ident");
    let r = e.search("tokio::spawn", 3).unwrap();
    assert_eq!(r[0].url, "https://docs.rs/tokio");
    assert!(r[0].heading.ends_with("Spawning"));
    let _ = std::fs::remove_file(path);
}

#[test]
fn hyphenated_term_and_part_queries() {
    let (e, path) = engine("hyphen");
    assert_eq!(
        e.search("cargo-dist", 3).unwrap()[0].url,
        "https://doc.rust-lang.org/cargo"
    );
    assert_eq!(e.search("json", 3).unwrap()[0].url, "https://serde.rs");
    let _ = std::fs::remove_file(path);
}

#[test]
fn reindexing_a_url_replaces_it() {
    let (e, path) = engine("reindex");
    let before = e.stats().unwrap();
    e.add_markdown(
        "https://serde.rs",
        "Serde",
        "# Serde\n\nCompletely new text about toml.",
    )
    .unwrap();
    let after = e.stats().unwrap();
    assert_eq!(before.total_documents, after.total_documents);
    assert!(
        e.search("json", 3)
            .unwrap()
            .iter()
            .all(|r| r.url != "https://serde.rs")
    );
    assert_eq!(e.search("toml", 3).unwrap()[0].url, "https://serde.rs");
    let _ = std::fs::remove_file(path);
}

#[test]
fn persists_across_reopen_and_handles_no_match() {
    let (e, path) = engine("persist");
    drop(e);
    let e = Engine::open(&path).unwrap();
    assert_eq!(e.stats().unwrap().total_documents, 3);
    assert!(e.search("xylophone", 3).unwrap().is_empty());
    let _ = std::fs::remove_file(path);
}

#[test]
fn results_prefer_distinct_pages_then_fill_from_the_same_page() {
    let path = temp_db("diverse");
    let e = Engine::open(&path).unwrap();
    // One page with three strong sections, one page with a weaker mention.
    let big = "# Select\n\n## A\nselect select select macro\n\n## B\nselect select macro branches\n\n## C\nselect macro cancel";
    e.add_markdown("https://a.dev/select", "A", big).unwrap();
    e.add_markdown(
        "https://b.dev/other",
        "B",
        "# Other\n\nThe select macro is mentioned once among many other words here.",
    )
    .unwrap();

    let r = e.search("select macro", 3).unwrap();
    assert_eq!(r.len(), 3);
    assert_eq!(r[0].url, "https://a.dev/select");
    assert_eq!(
        r[1].url, "https://b.dev/other",
        "second page must come before a second chunk of the first"
    );
    assert_eq!(r[2].url, "https://a.dev/select");

    // With only one page indexed, all its chunks are still returned.
    let only = temp_db("diverse-one");
    let e2 = Engine::open(&only).unwrap();
    e2.add_markdown("https://a.dev/select", "A", big).unwrap();
    assert_eq!(e2.search("select", 3).unwrap().len(), 3);
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(only);
}
