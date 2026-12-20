# [DOCUMENT]

Zirbana document reads and compiles backend declarations emitted by the TypeScript and Python SDKs. Rust callers can construct and compile the same definitions.

## [01]-[DEFINITIONS]

Use `Project::from_json` to decode a declaration and resolve its static requirements. The project owns the document and indexes its applications and environments by name.

```rust
use zirbana_document::definition::Project;
use zirbana_document::names::Name;

let project = Project::from_json(json)?;
let production: Name = "production".parse()?;
let selected = project.environment(&production);
```

Use `Document::decode` to read a declaration without compiling it. Call `Document::compile` after editing the declaration. `Document::schema` describes the wire format. `definition::DocumentError` carries the JSON path for a shape error. Each semantic refusal retains the primary declaration path and any related paths. Use `Sites` to resolve those paths to source files and lines.

## [02]-[TYPES]

A process reference keeps its application and process identities when stored under a request key. Release tasks use `Once::Release`. Database seeds use `Once::Seed` with a PostgreSQL request key from the same app.

Named environments own machine assets, placements and networks. `machine::Retirement` names the recorded machine and its storage disposition. `network::vpc::VirtualNetwork` describes a private routing domain and its provider. Backup policy sets when attempts run and how many copies to retain. The engine's state store and backup bucket have separate configurations.
