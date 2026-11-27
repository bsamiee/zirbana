# [ZIRBANA]

Zirbana is a software development kit for the whole backend and infrastructure of a company built from nothing, with a Rust engine: one definition grows from one machine to a cluster, to more regions, and from self-hosted to hosted with no code moved.

## [01]-[DOCUMENTS]

`docs/BRIEF.md` governs every other file, and where files disagree, a lower row yields to a higher one:

| [INDEX] | [FILE]                 | [HOLDS]                                                                                  |
| :-----: | :--------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `docs/BRIEF.md`        | Product, audience, scope, and owner decisions                                            |
|  [02]   | `docs/SHAPE.md`        | What a consumer writes and sees                                                          |
|  [03]   | `docs/ARCHITECTURE.md` | Engine, crates, packages, and trials                                                     |
|  [04]   | `docs/DESIGN.md`       | Decisions, one row each in section 16, found with `rg -n '^\| +\[NNN\] ' docs/DESIGN.md` |
|  [05]   | `docs/STANDARD.md`     | Gate, rules particular to this repository, crate ledger, and phases                      |

## [02]-[PRODUCT]

- One definition holds a new company's whole backend and infrastructure, and a category in doubt is inside (`docs/BRIEF.md` decisions [69] to [72])
- Designs are held against the ten companies of `docs/research/coverage.md`, and one that makes any of them write a second file is refused
- Growth to more machines, a cluster, a region, or a vendor's hosted form moves no consumer code
- Choices that shape the product take one proper form found by research, never an optional field or a second paradigm beside it
- Requests never share a server, a limit, or a failure in silence
- Vendor free or personal plans count as full plans, and who can read a credential is never raised
- Crates, tools, and settings stay at their newest release, a prerelease included, and nothing is written for an older one

## [03]-[TOOLING]

- Load `rust:coding`, `typescript:coding`, `python:coding`, or `dotnet:coding` for each language a change writes or reviews
- Use `code:refactor` skill whenever code or configuration is written, reduced, rebuilt, or judged for quality
- Use `code:test` skill for every test written, changed, or reviewed
- Use `search:code` skill for any fact regarding an external dependency
- Use `writing:prose` skill when writing, editing, or reviewing prose of any kind
- `mise run gate` passes before a change is called done, with a metrics change accepted in the commit that causes it
