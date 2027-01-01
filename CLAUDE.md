# [ZIRBANA]

Teams define their backend once in code. One Rust engine resolves that definition in each environment and operates the systems the team selects.

## [01]-[PRODUCT]

- Read the [brief](docs/BRIEF.md) for scope, the [interface](docs/SHAPE.md) for declarations and the [design](docs/design/) for behavior
- Use the [architecture](docs/ARCHITECTURE.md) for ownership and the [roadmap](docs/ROADMAP.md) for missing work
- Identify the definition, command or library a capability uses. Definitions accept choices that no deployment can order
- Keep individual accounts, machines and projects out of defaults, and an app's request the same when its supplier changes
- Name in the plan what a selected service requires, and any unsupported operation before a purchase or data change
- Account for sharing, partial failure, moves, recovery and removal in each capability

## [02]-[IMPLEMENTATION]

Before writing or reviewing code, every agent and subagent must read all files in [docs/quality/](docs/quality/) and load `rust:coding`, `rust:build`, `rust:debugging` and `rust:testing`.

[Architecture](docs/quality/Architecture.md) · [API](docs/quality/API.md) · [File organization](docs/quality/FileOrganization.md) · [Naming](docs/quality/Naming.md) · [Functional programming](docs/quality/Functional.md) · [Rust](docs/quality/Rust.md) · [SQL](docs/quality/SQL.md) · [Testing](docs/quality/Testing.md)

- No package is published. Change names and formats without a compatibility path, and update every consumer in the same change
- Remove the code and guidance your change replaces
- Put a calculation in the library that owns its inputs. Keep entry points small and transport at the boundary
- After changes to `crates/definition`, run `cargo xtask generate` to update SDK builders, operation bindings and shared connection types

## [03]-[LANGUAGES]

Use the language guides for implementation, package design and expressions.

| [INDEX] | [LANGUAGE]                                  | [PACKAGES]                                 | [EXPRESSIONS]                               |
| :-----: | :------------------------------------------ | :----------------------------------------- | :------------------------------------------ |
|  [01]   | [Rust](docs/rust/Rust.md)                   | [Crates](docs/architecture/Rust.md)        | [Rust](docs/functional/Rust.md)             |
|  [02]   | [Python](docs/python/Python.md)             | [Modules](docs/architecture/Python.md)     | [Python](docs/functional/Python.md)         |
|  [03]   | [TypeScript](docs/typescript/TypeScript.md) | [Modules](docs/architecture/TypeScript.md) | [TypeScript](docs/functional/TypeScript.md) |
|  [04]   | [JavaScript](docs/javascript/JavaScript.md) | [Modules](docs/architecture/TypeScript.md) | [TypeScript](docs/functional/TypeScript.md) |
|  [05]   | [.NET](docs/dotnet/DotNet.md)               | [Assemblies](docs/architecture/CSharp.md)  | [C#](docs/functional/CSharp.md)             |

Use [MSBuild](docs/dotnet/MSBuild.md) for project files, [Bash](docs/functional/Bash.md) for shell commands, [jq](docs/functional/Jq.md) for JSON filters and [SQL](docs/quality/SQL.md) for schemas and queries.

## [04]-[DOCUMENTS]

- State what the code does, in the one document that owns the subject, and change it with the code
- Decisions about unbuilt work stand in the last section of a design, `[NOT_BUILT]`, with their reason
- Keep session reports, inventories and research notes outside the repository

Run the script of the `writing:prose` skill on edited Markdown and source.

```sh
uv run --no-config --locked --script <skill>/scripts/prose.py --fix <path>
```
