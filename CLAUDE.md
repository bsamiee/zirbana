# Zirbana

One typed definition should carry a company from a laptop to a regional deployment without moving application code. Keep the product independent of infrastructure frameworks and their providers.

## Start here

- `docs/BRIEF.md` sets the first-release scope. `docs/SHAPE.md` describes the consumer contract. `docs/ARCHITECTURE.md` assigns behavior to code. `docs/PLAN.md` separates working capabilities from outstanding work.
- Keep each decision with its subject. Update its consumers in the same change. Retire research, historical instructions, scratch output and superseded paths once their useful conclusions are in place.
- Use the applicable language coding skill, `code:rebuild` for code and configuration, `code:reduce` for reductions and review, `code:test` for tests, and `writing:prose` for text. Use `terminal:history` for prior work, `search:code` for dependency sources and `search:web` for external facts.

## Engineering

- Read the current owner SDK or specification. Use its types and operations directly. Keep protocol spelling at the boundary. Pin the newest usable releases including prereleases, declare direct dependencies where used and update the lock with them.
- Follow `docs/quality/functional-code.md` and `docs/quality/Rust.md`. Construct valid values once. Combine independent diagnostics and short-circuit dependencies. Preserve each completed effect under its own identity. Derive limits and timings from the declaration, protocol or host.
- Keep one public path per concept. Group code by behavior and ownership. Give roots real work or a small module tree. Remove duplicate layers, broad export lists, speculative extension points and compatibility paths. Update every caller.
- Keep source commentary to section dividers and required tool directives. Use a section label in brackets with dashes to column 90 and a short label for a subgroup. Use domain names, no aliases, wildcard imports or `src` folders.
- Describe infrastructure and database structure as desired state. Keep image builds in the engine and schema reconciliation against the live catalog. No loose Dockerfiles or ordered SQL updates.
- Keep behavioral cases under `tests/`. Start from an independent expected result that a plausible mistake changes. Exercise a common contract once across implementations. Own fixtures and cleanup. Wait for evidence of the event and fail on deadline. A different failure cannot satisfy a refusal case.
- Use native tool profiles for platforms and build modes. Keep local commands direct and CI for builds, releases and remote hosts. No hooks, parallel check scripts or production test paths.
- Delegate by goal, context and scope. Read the edited files and reconcile interfaces before accepting the work.
