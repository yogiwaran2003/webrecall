//! Hybrid search behaviour with a deterministic stand-in embedder (no model download).
//! The "concept" embedder maps words to a handful of meaning dimensions, enough to show that
//! semantic search finds paraphrases BM25 misses and that hybrid keeps both kinds of hit.

use anyhow::Result;
use webrecall::vector::Embedder;
use webrecall::{Engine, SearchMode};

const CONCEPTS: &[&[&str]] = &[
    &["delete", "remove", "erase", "wipe", "purge"],
    &["fast", "quick", "speed", "performance", "slow"],
    &["file", "files", "document", "disk"],
    &["network", "http", "request", "socket"],
];

struct ConceptEmbedder(&'static str);

impl ConceptEmbedder {
    fn vec(text: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; CONCEPTS.len() + 1];
        for w in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
            match CONCEPTS.iter().position(|c| c.contains(&w)) {
                Some(i) => v[i] += 1.0,
                None if !w.is_empty() => v[CONCEPTS.len()] += 0.05,
                None => {}
            }
        }
        v
    }
}

impl Embedder for ConceptEmbedder {
    fn model_id(&self) -> &str {
        self.0
    }
    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| Self::vec(t)).collect())
    }
    fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        Ok(Self::vec(text))
    }
}

struct Broken;
impl Embedder for Broken {
    fn model_id(&self) -> &str {
        "concept-v1"
    }
    fn embed_documents(&self, _: &[String]) -> Result<Vec<Vec<f32>>> {
        anyhow::bail!("model unavailable")
    }
    fn embed_query(&self, _: &str) -> Result<Vec<f32>> {
        anyhow::bail!("model unavailable")
    }
}

/// A fresh index path for one test. A counter (not the clock) makes names unique: tests run in
/// parallel, and macOS and Windows clocks are too coarse to tell them apart.
fn temp_db(name: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "webrecall-hybrid-{name}-{}-{n}.redb",
        std::process::id()
    ));
    // A crashed earlier run with the same process id may have left this file behind.
    let _ = std::fs::remove_file(&path);
    path
}

const PURGE: &str = "# Cleanup\n\nUse `purge_cache()` to erase stale entries from the disk store.";
const STREAMS: &str =
    "# Streams\n\nBuffered readers make sequential input faster by batching syscalls.";
const SOCKETS: &str = "# Sockets\n\nOpen a socket and send an HTTP request to the server.";

fn engine(name: &str) -> (Engine, std::path::PathBuf) {
    let db = temp_db(name);
    let e = Engine::open(&db)
        .unwrap()
        .with_embedder(Box::new(ConceptEmbedder("concept-v1")))
        .unwrap();
    e.add_markdown("doc:purge", "Cleanup", PURGE).unwrap();
    e.add_markdown("doc:streams", "Streams", STREAMS).unwrap();
    e.add_markdown("doc:sockets", "Sockets", SOCKETS).unwrap();
    (e, db)
}

#[test]
fn chunks_are_embedded_on_insert_and_replaced_with_the_document() {
    let (e, db) = engine("insert");
    let s = e.stats().unwrap();
    assert_eq!(s.total_vectors, s.total_chunks);
    assert_eq!(s.vector_model.as_deref(), Some("concept-v1"));
    e.add_markdown(
        "doc:purge",
        "Cleanup",
        "# Cleanup\n\nNothing about removal here at all.",
    )
    .unwrap();
    let s = e.stats().unwrap();
    assert_eq!(
        s.total_vectors, s.total_chunks,
        "old vectors must go with old chunks"
    );
    let _ = std::fs::remove_file(db);
}

#[test]
fn semantic_finds_paraphrase_that_keyword_misses() {
    let (e, db) = engine("para");
    let q = "how do I delete files";
    assert!(
        e.search_with(q, 3, SearchMode::Keyword)
            .unwrap()
            .iter()
            .all(|r| r.url != "doc:purge")
    );
    assert_eq!(
        e.search_with(q, 3, SearchMode::Semantic).unwrap()[0].url,
        "doc:purge"
    );
    assert_eq!(
        e.search_with(q, 3, SearchMode::Hybrid).unwrap()[0].url,
        "doc:purge"
    );
    let _ = std::fs::remove_file(db);
}

#[test]
fn hybrid_keeps_exact_identifier_matches() {
    let (e, db) = engine("ident");
    let r = e.search_with("purge_cache", 3, SearchMode::Hybrid).unwrap();
    assert_eq!(r[0].url, "doc:purge");
    // Auto resolves to hybrid when vectors exist.
    assert_eq!(e.search("purge_cache", 3).unwrap()[0].url, "doc:purge");
    let _ = std::fs::remove_file(db);
}

#[test]
fn model_change_clears_vectors_and_embed_missing_rebuilds_them() {
    let (e, db) = engine("model");
    drop(e);
    let e = Engine::open(&db)
        .unwrap()
        .with_embedder(Box::new(ConceptEmbedder("concept-v2")))
        .unwrap();
    assert_eq!(e.stats().unwrap().total_vectors, 0);
    let mut calls = 0;
    let n = e.embed_missing(2, |_| calls += 1).unwrap();
    let s = e.stats().unwrap();
    assert_eq!(n as u64, s.total_chunks);
    assert_eq!(s.total_vectors, s.total_chunks);
    assert_eq!(s.vector_model.as_deref(), Some("concept-v2"));
    assert!(calls >= 2, "progress reported per batch");
    let _ = std::fs::remove_file(db);
}

#[test]
fn embedding_failures_never_break_indexing_or_search() {
    let db = temp_db("broken");
    let e = Engine::open(&db)
        .unwrap()
        .with_embedder(Box::new(Broken))
        .unwrap();
    assert_eq!(e.add_markdown("doc:purge", "Cleanup", PURGE).unwrap(), 1);
    assert_eq!(e.stats().unwrap().total_vectors, 0);
    assert_eq!(
        e.search_with("purge_cache", 3, SearchMode::Hybrid).unwrap()[0].url,
        "doc:purge"
    );
    assert!(
        e.search_with("purge_cache", 3, SearchMode::Semantic)
            .is_err()
    );
    let _ = std::fs::remove_file(db);
}

#[test]
fn semantic_without_an_embedder_is_a_clear_error() {
    let db = temp_db("none");
    let e = Engine::open(&db).unwrap();
    e.add_markdown("doc:purge", "Cleanup", PURGE).unwrap();
    let err = e
        .search_with("x", 3, SearchMode::Hybrid)
        .unwrap_err()
        .to_string();
    assert!(err.contains("--features embeddings"), "{err}");
    assert_eq!(e.search("purge_cache", 3).unwrap()[0].url, "doc:purge");
    let _ = std::fs::remove_file(db);
}

#[test]
fn fresh_keyword_hits_are_not_outranked_by_stale_vector_matches() {
    // Reproduces a real bug: right after web_search indexed a page (vectors deferred to the
    // background), an older chunk that only *looked* similar tied with the true keyword hit
    // and won the tie.
    let db = temp_db("fresh");
    let e = Engine::open(&db)
        .unwrap()
        .with_embedder(Box::new(ConceptEmbedder("concept-v1")))
        .unwrap()
        .defer_embeddings();
    e.add_markdown("doc:purge", "Cleanup", PURGE).unwrap();
    e.embed_missing(16, |_| {}).unwrap(); // the old page has its vector
    e.add_markdown(
        "doc:frob",
        "Frob",
        "# Frob\n\nCall frobnicate to start the engine.",
    )
    .unwrap(); // the fresh page does not, yet
    assert_eq!(e.pending_embeddings().unwrap(), 1);

    // "remove" is semantically close to the old page, "frobnicate" is only in the new one.
    let r = e
        .search_with("remove frobnicate", 3, SearchMode::Hybrid)
        .unwrap();
    assert_eq!(r[0].url, "doc:frob", "{r:?}");
    assert_eq!(
        e.pending_embeddings().unwrap(),
        0,
        "candidate was embedded on the fly"
    );
    let _ = std::fs::remove_file(db);
}

#[test]
fn warm_up_loads_the_model_even_with_an_empty_index() {
    let db = temp_db("warm");
    let e = Engine::open(&db)
        .unwrap()
        .with_embedder(Box::new(Broken))
        .unwrap();
    // With an empty index there is nothing to embed, but warm-up must still touch the model.
    assert!(e.warm_up_embedder().is_err(), "warm-up must call the model");
    assert!(
        Engine::open(&temp_db("warm2"))
            .unwrap()
            .warm_up_embedder()
            .is_ok()
    );
    let _ = std::fs::remove_file(db);
}
