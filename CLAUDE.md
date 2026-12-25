# [ZIRBANA]

Teams define their backend once in code. One Rust engine resolves that definition in each environment and operates the systems the team selects.

## [01]-[PRODUCT]

- Read the [brief](docs/BRIEF.md) for purpose and scope, the [interface](docs/SHAPE.md) for what a team writes and the [design](docs/design/) of your subject
- Find the package that owns a decision in [architecture](docs/ARCHITECTURE.md), and missing work in the [roadmap](docs/ROADMAP.md)
- State how a user reaches a capability: definition, command or library. Definitions accept choices that no deployment can order
- Keep individual accounts, machines and projects out of defaults, and an app's request the same when its supplier changes
- Name in the plan what a selected service requires, and any unsupported operation before a purchase or data change
- Account for sharing, partial failure, moves, recovery and removal in each capability

## [02]-[IMPLEMENTATION]

Read the guide of your subject before you write: [architecture](docs/quality/Architecture.md) · [API](docs/quality/API.md) · [file organization](docs/quality/FileOrganization.md) · [naming](docs/quality/Naming.md) · [functional programming](docs/quality/Functional.md) · [Rust](docs/quality/Rust.md) · [testing](docs/quality/Testing.md)

- No package is published. Change names and formats without a compatibility path, and update every consumer in the same change
- Remove the code and guidance your change replaces
- Put a calculation in the library that owns its inputs. Keep entry points small and transport at the boundary
- Run `cargo xtask generate` after a change to `crates/definition`, which writes the SDK builders and shared connection types

## [03]-[DOCUMENTS]

- State what the code does, in the one document that owns the subject, and change it with the code
- Decisions about unbuilt work stand in the last section of a design, `[NOT_BUILT]`, with their reason
- Keep session reports, inventories and research notes outside the repository

Run the script of the `writing:prose` skill on edited Markdown and source.

```sh
uv run --no-config --locked --script <skill>/scripts/prose.py --fix <path>
```
