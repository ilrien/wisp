# Curated local catalog format (EVE-48)

A catalog is a **local JSON file you curate by hand**. It lists
plugins available for explicit install from local paths or local
prebuilt bundles. It is not a registry: nothing serves it, nothing resolves
versions from it, and nothing in it implies review, endorsement, or
security certification. The `community` crate validates the
shape; the operator still decides what to install.

## Schema

```json
{
  "catalog_version": 1,
  "plugins": [
    {
      "name": "echo-tool",
      "version": "0.1.0",
      "description": "Starter echo tool (local template copy).",
      "source": {"kind": "local-path", "path": "/abs/path/to/plugin-rust"},
      "entry": "target/debug/wisp-echo-tool",
      "files": [{"path": "src/main.rs", "sha256": "<64 lowercase hex>"}]
    },
    {
      "name": "echo-bundle",
      "version": "0.1.0",
      "description": "Same tool materialized as a local prebuilt bundle.",
      "source": {"kind": "local-path", "path": "/opt/plugins/echo-bundle"},
      "entry": "bin/echo-tool",
      "files": [{"path": "bin/echo-tool", "sha256": "<64 lowercase hex>"}]
    }
  ]
}
```

## Rules (enforced by `community::validate_catalog`)

- `catalog_version` must be exactly `1`.
- `plugins` is a non-empty array, at most 256 entries; names must
  be unique within the file.
- `name`: identifier rules (non-empty printable ASCII except `"`
  and `\`, at most 128 bytes).
- `version`: non-empty, at most 64 bytes, printable ASCII.
- `description`: at most 1024 bytes.
- `source.kind` is `local-path`; remote Git sources are not an
  installation input in the offline contract. A catalog may describe
  only an already-materialized local checkout or bundle.
  - `local-path`: `path` is absolute, at most 1024 bytes, with
    `Component::Normal` segments only (no `..`, no embedded
    empty or current-dir segments that escape the root).
- `entry`: relative path with `Component::Normal` segments only,
  at most 1024 bytes, and listed in `files`.
- `files`: non-empty, at most 1024 entries; each `path` follows
  the same relative-path rules; each `sha256` is exactly 64
  lowercase hex characters.
- Unknown members are ignored (forward-compatible reads), but
  malformed JSON, duplicate keys inside one object, or depths
  rejected by the bounded reader fail validation.

## Deliberate non-fields

There is intentionally **no** `trust`, `reviewed`, `verified`,
`official`, or `downloads` member. Provenance is expressed with
checkable facts (source pin + file hashes), not badges. Do not add
badge-like fields: the validator ignores unknown members, and
reviewers should treat badge claims in descriptions as untrusted
text.

## Example

`catalog.example.json` next to this file is a minimal valid
catalog (hashes are illustrative placeholders of the correct
shape). Validate it with the `community` gate.
