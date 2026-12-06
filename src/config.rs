use std::path::PathBuf;

/// Base data directory: `$XDG_DATA_HOME/webrecall`, `~/.local/share/webrecall`,
/// or `%LOCALAPPDATA%\webrecall`.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("webrecall")
}

/// Resolve the index path: `WEBRECALL_DB` env var, else the platform data dir.
pub fn default_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("WEBRECALL_DB") {
        return PathBuf::from(p);
    }
    data_dir().join("index.redb")
}

/// Where embedding models are cached: `WEBRECALL_MODELS`, else `<data dir>/models`.
/// A fixed location matters for MCP, where the working directory is whatever the editor uses.
pub fn model_cache_dir() -> PathBuf {
    if let Ok(p) = std::env::var("WEBRECALL_MODELS") {
        return PathBuf::from(p);
    }
    data_dir().join("models")
}

/// `WEBRECALL_EMBEDDINGS=off` (or `0` / `false`) disables embeddings even in builds that
/// include them.
pub fn embeddings_disabled_by_env() -> bool {
    std::env::var("WEBRECALL_EMBEDDINGS")
        .map(|v| {
            matches!(
                v.trim().to_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            )
        })
        .unwrap_or(false)
}
