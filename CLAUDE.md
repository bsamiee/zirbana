# [ZIRBANA]

Teams define their backend once in code. One Rust engine resolves that definition in each environment and operates the systems the team selects.

## [01]-[PRODUCT]

- Read the [brief](docs/BRIEF.md) for purpose and scope, and the [interface](docs/SHAPE.md) for what a team writes
- Find the package that owns a decision in [architecture](docs/ARCHITECTURE.md), and read the [design](docs/design/) of your subject
- Look for missing work in the [roadmap](docs/ROADMAP.md)
- State how a user reaches a capability: definition, command or library. Definitions accept choices that no deployment can order
- Keep the accounts, machines and projects of individuals out of defaults
- Keep an app's request the same when its supplier changes
- Name what a selected service requires, and any unsupported operation, in the plan before a purchase or data change
- Cover sharing, partial failure, moves, recovery and removal in the design of each capability

## [02]-[IMPLEMENTATION]

Read the guide of your subject before you write: [architecture](docs/quality/Architecture.md) · [API](docs/quality/API.md) · [file organization](docs/quality/FileOrganization.md) · [naming](docs/quality/Naming.md) · [functional programming](docs/quality/Functional.md) · [Rust](docs/quality/Rust.md) · [testing](docs/quality/Testing.md)

- Take commands from the testing guide. `cargo`, `pnpm`, `uv` and `docker` run in a sandbox, and `--workspace` skips the host suite
- Run `cargo xtask generate` after a change to `crates/definition`, as SDK builders and shared connection types are generated
- No package is published. Change names and formats without a compatibility path, and update every consumer in the same change
- Remove the code and guidance your change replaces
- Put a calculation in the library that owns its inputs. Keep entry points small and transport at the boundary

## [03]-[DOCUMENTS]

- State what the code does, in the one document that owns the subject, and change it with the code
- Put a decision about unbuilt work in the document's last section, `[NOT_BUILT]`, with its reason
- Keep session reports, inventories and research notes outside the repository

Run the script of the `writing:prose` skill on edited Markdown and source.

```sh
uv run --no-config --locked --script <skill>/scripts/prose.py --fix <path>
```
