# Clippy and rustfmt

`cargo clippy` runs hundreds of lints. `cargo fmt` rewrites files to the standard
formatting. In CI, run `cargo fmt --check` and `cargo clippy -- -D warnings` so pull
requests fail on lint warnings or unformatted files.
