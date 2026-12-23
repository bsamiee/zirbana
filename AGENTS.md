# [ZIRBANA]

One typed definition and one Rust engine for a company's whole backend. Zirbana is a published product for any company, and nothing in it comes from the owner's accounts, machines or repositories.

## [01]-[DOCUMENTS]

- [Brief](docs/BRIEF.md): product, principles, companies and scope
- [Shape](docs/SHAPE.md): what a team writes, runs and receives
- [Architecture](docs/ARCHITECTURE.md): roles, operation graph, contracts and packages
- [Roadmap](docs/ROADMAP.md): unfinished work and its home
- `docs/design/`: contract of each subject
- `docs/quality/`: [Architecture](docs/quality/Architecture.md), [API](docs/quality/API.md), [FileOrganization](docs/quality/FileOrganization.md), [Naming](docs/quality/Naming.md), [Functional](docs/quality/Functional.md), [Rust](docs/quality/Rust.md)

## [02]-[DIRECTION]

- Judge designs against the finished product and the ten companies. Code and plans that fall short are replaced, never extended or defended
- Give every category a self-hosted implementation and hosted ones across providers. Supporting one provider alone is unfinished work
- Never let one supplier imply another, become a default for its own sake or appear outside its module
- Advance every category. No single subject, PostgreSQL and tests included, holds the others back
- Finish capabilities through create, change, observe, move, recover and remove. Offer in the definition what the engine performs
- Settle a question with an objective answer by research. Ask the owner about intent alone

## [03]-[CODE]

- Capability packages install alone, take plain values and never read the definition model
- Give a capability with more than one implementation one trait and one module per implementation. Adding one edits its module and one registration
- Call the owner's SDK, protocol or specification directly. Generate clients from the published specification where no SDK is maintained
- Numbers a user can want to change are fields with a stated default. Derive every other limit, timeout and interval from the protocol, provider or target
- Add an error type where a caller recovers differently, and an enum variant where a caller acts differently. Text alone earns neither
- Report every fault of a user's definition together. Elsewhere return the first failure and keep completed results
- Support the newest release alone. No path reads an earlier Zirbana layout, protocol or tool version
- State the net lines a change adds. Growth beyond the capability it adds is a defect in the change

## [04]-[TESTS]

- Test what a user notices: data kept, a resource created once, a connection that works, a refusal before an effect
- Exercise each provider operation against the real service, and each contract once over all its implementations
- Delete tests of wording, constants, copied fields, generated text and compiler guarantees. Removal needs no replacement
- Suites mirror package paths under `tests/`, own their fixtures and leave nothing behind

## [05]-[DOCUMENTATION]

- State the present rule in the subject's file and delete what it replaces in the same commit
- Commits finishing roadmap rows delete them. No status reports, decision logs, research notes or process terms enter the repository
- Run the `writing:prose` script over changed Markdown and source with `uv run --frozen --script`
