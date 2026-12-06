# Error handling

The `?` operator returns early with the error from a `Result`. Applications usually use
`anyhow` for an easy catch-all error with context. Libraries usually define a precise
error enum with `thiserror`, so callers can match on each variant.
