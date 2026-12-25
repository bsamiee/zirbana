# [ZIRBANA]

Teams define their backend once in code. One Rust engine resolves that definition against each environment and operates the systems the team selects.

## [01]-[PRODUCT]

- Start with the [brief and companies](docs/BRIEF.md). Follow the [consumer interface](docs/SHAPE.md) to the [owner](docs/ARCHITECTURE.md)
- Use the [roadmap](docs/ROADMAP.md) and [designs](docs/design/). Distinguish an offer, a library operation and a deployable capability
- Keep individual accounts, machines and projects out of defaults. Changing suppliers should preserve the app request
- Explain in the plan what a selected service requires. Identify unsupported operations before a purchase or data change
- Account for sharing, partial failure, moves, recovery and removal in each capability

## [02]-[IMPLEMENTATION]

Read the guide of your subject before you write: [architecture](docs/quality/Architecture.md) · [API](docs/quality/API.md) · [file organization](docs/quality/FileOrganization.md) · [naming](docs/quality/Naming.md) · [functional programming](docs/quality/Functional.md) · [Rust](docs/quality/Rust.md)

- No package is published. Change names and formats without a compatibility path, and update every consumer in the same change
- Remove superseded code and guidance. Explain what the added code enables
- Put application-independent calculations in the library that owns their inputs. Keep entry points small and transport concerns at the boundary

## [03]-[COMMANDS]

Run commands in the development shell with `flakenv exec -- <command>`, or `nix develop --command <command>` without `flakenv`. Where [`devSandbox`](flake.nix) applies, `cargo`, `docker`, `dotnet`, `pnpm` and `uv` run in the checkout's cloud sandbox and their file changes come back.

| [INDEX] | [COMMAND]                                                   | [USE]                                                    |
| :-----: | :---------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | `cargo clippy --workspace --all-targets --all-features`     | Lints of libraries, the engine and portable tests        |
|  [02]   | `cargo clippy --workspace --test host --all-features`       | Lints of host suites, which `--all-targets` leaves out   |
|  [03]   | `cargo nextest run --workspace`                             | Portable tests                                           |
|  [04]   | `cargo nextest run -p <package> --test host --profile host` | Host suite of a package against Docker and real services |
|  [05]   | `cargo xtask generate`                                      | SDK declarations after a change to `definition/project`  |

## [04]-[DOCUMENTS]

- Keep the current contract in the subject's document. Update remaining work when the consumer can rely on the new behavior
- Keep session reports, inventories and research notes outside the repository

Run the script of the `writing:prose` skill on edited Markdown and source.

```sh
uv run --no-config --locked --script <skill>/scripts/prose.py --fix <path>
```
