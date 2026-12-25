# [ZIRBANA]

Teams define their backend once in code. One Rust engine resolves that definition against each environment and operates the systems the team selects.

## [01]-[PRODUCT]

- Start with the [brief and companies](docs/BRIEF.md). Follow the [consumer interface](docs/SHAPE.md) to the [owner](docs/ARCHITECTURE.md)
- Use the [roadmap](docs/ROADMAP.md) and [designs](docs/design/). Distinguish an offer, a library operation and a deployable capability
- Select compute, network, ingress, DNS, data, state, secrets, backup and observation independently. Explain required dependencies in the plan
- Keep individual accounts, machines and projects out of defaults. Changing suppliers should preserve the app request
- Account for sharing, partial failure, moves, recovery and removal. Identify unsupported operations before a purchase or data change

## [02]-[IMPLEMENTATION]

- Keep capabilities usable with ordinary inputs. Resolve declarations in the engine. Place native options in the supplier’s module
- Use the current maintained SDK or published protocol. Generate a client when the supplier publishes a specification without an SDK
- Record ownership and request identity. After a lost reply, recover the original request. A failed observation leaves the outcome unknown
- Name concepts in domain terms. Rename declarations, consumers, help and examples together. Remove the obsolete path
- Give a failure a distinct type or variant when a caller can act on it. Preserve the source, partial result and resource involved
- Put application-independent calculations in the library that owns their inputs. Keep entry points small and transport concerns at the boundary
- Remove superseded code and guidance. Explain what the added code enables

## [03]-[GUIDES]

[Architecture](docs/quality/Architecture.md) · [API](docs/quality/API.md) · [File organization](docs/quality/FileOrganization.md) · [Naming](docs/quality/Naming.md) · [Functional programming](docs/quality/Functional.md) · [Rust](docs/quality/Rust.md) · [Testing](docs/quality/Testing.md)

Keep the current contract in the subject's document. Update remaining work when the consumer can rely on the new behavior. Keep session reports, inventories and research notes outside the repository. Run the `writing:prose` script on edited Markdown and source with `uv run --frozen --script`.
