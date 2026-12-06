//! GitHub file pages render their contents with JavaScript, so the HTML holds mostly interface
//! text. For `github.com/<owner>/<repo>/blob/<ref>/<path>` we fetch the raw file instead (after
//! checking github.com's robots.txt for the original URL) and index it under the original URL.

use reqwest::Url;

/// `https://github.com/o/r/blob/<ref>/<path>` -> `https://raw.githubusercontent.com/o/r/<ref>/<path>`.
/// Branch names containing `/` keep working because the raw host splits `<ref>/<path>` the same way.
pub fn raw_url(u: &Url) -> Option<Url> {
    if u.host_str()? != "github.com" {
        return None;
    }
    let segs: Vec<&str> = u.path_segments()?.collect();
    if segs.len() < 5 || segs[2] != "blob" || segs[4..].iter().all(|s| s.is_empty()) {
        return None;
    }
    let (owner, repo, rest) = (segs[0], segs[1], segs[3..].join("/"));
    Url::parse(&format!(
        "https://raw.githubusercontent.com/{owner}/{repo}/{rest}"
    ))
    .ok()
}

/// "select.rs · tokio-rs/tokio" for GitHub blob and raw file URLs.
pub fn file_title(u: &Url) -> Option<String> {
    let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    let (owner, repo) = match u.host_str()? {
        "github.com" if segs.len() >= 5 && segs[2] == "blob" => (segs[0], segs[1]),
        "raw.githubusercontent.com" if segs.len() >= 4 => (segs[0], segs[1]),
        _ => return None,
    };
    Some(format!("{} · {owner}/{repo}", segs.last()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn blob_urls_map_to_raw_files() {
        let raw = raw_url(&url(
            "https://github.com/tokio-rs/tokio/blob/master/tokio/src/macros/select.rs#L10",
        ))
        .unwrap();
        assert_eq!(
            raw.as_str(),
            "https://raw.githubusercontent.com/tokio-rs/tokio/master/tokio/src/macros/select.rs"
        );
        let raw = raw_url(&url(
            "https://github.com/a/b/blob/feature/x/README.md?plain=1",
        ))
        .unwrap();
        assert_eq!(
            raw.as_str(),
            "https://raw.githubusercontent.com/a/b/feature/x/README.md"
        );
    }

    #[test]
    fn other_github_pages_are_left_alone() {
        for u in [
            "https://github.com/tokio-rs/tokio",
            "https://github.com/tokio-rs/tokio/tree/master/tokio",
            "https://github.com/tokio-rs/tokio/issues/1",
            "https://github.com/a/b/blob/main/",
            "https://gitlab.com/a/b/blob/main/x.rs",
        ] {
            assert!(raw_url(&url(u)).is_none(), "{u}");
        }
    }

    #[test]
    fn titles() {
        assert_eq!(
            file_title(&url(
                "https://github.com/tokio-rs/tokio/blob/master/tokio/src/macros/select.rs"
            ))
            .as_deref(),
            Some("select.rs · tokio-rs/tokio")
        );
        assert_eq!(
            file_title(&url(
                "https://raw.githubusercontent.com/a/b/main/docs/guide.md"
            ))
            .as_deref(),
            Some("guide.md · a/b")
        );
        assert!(file_title(&url("https://docs.rs/tokio")).is_none());
    }
}
