# [DOCUMENT]

`zirbana-document` reads backend definitions emitted by the TypeScript and Python SDKs. Rust callers can also construct typed applications, environments, provider forms, and requests.

## [01]-[DEFINITIONS]

Add `zirbana-document` to your Cargo dependencies and use the repository's pinned Rust nightly. Pass JSON bytes from a matching declaration SDK to `Document::validated`. Decode failures include a Serde path. Semantic refusals identify the declarations involved.

```rust
use zirbana_document::definition::Document;
use zirbana_document::names::Name;

let document = Document::validated(json)?;
let production: Name = "production".parse()?;
let selected = document.environment(&production);
```

## [02]-[TYPES]

Use `Document::decode` to read a document before semantic analysis. Call `document.analyze()` for semantic refusals and `Document::schema()` for the JSON schema.

A process reference keeps its application and process identities when stored under a request key. Release tasks use `Once::Release`. Database seeds use `Once::Seed` with a PostgreSQL request key from the same app.

Named environments own machine assets, placements, and network declarations. Backup policy sets when attempts run and how many copies to retain. The engine's state store and backup bucket have separate configurations.
