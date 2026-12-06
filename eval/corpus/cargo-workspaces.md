# Cargo workspaces

A workspace groups several packages under one root `Cargo.toml` with a `[workspace]`
section listing its `members`. All members use a single `Cargo.lock` and a single `target`
directory, so dependency versions stay consistent and compiled artifacts are reused.
