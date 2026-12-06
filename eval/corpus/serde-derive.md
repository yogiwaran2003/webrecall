# Serde derive

Add `#[derive(Serialize, Deserialize)]` to structs and enums. Then `serde_json::to_string`
produces JSON and `serde_json::from_str` parses it back.

## Renaming fields

Use `#[serde(rename = "userId")]` on a field, or `#[serde(rename_all = "camelCase")]` on the
container, when the JSON names differ from the Rust names.
