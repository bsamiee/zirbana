# [ZIRBANA]

Zirbana is the one tool a company built from nothing needs for its whole backend and infrastructure, in place of OpenTofu, Pulumi, Alchemy, and Aspire, with a Rust engine: one definition grows from one machine to a cluster, to more regions, and from self-hosted to hosted with no code moved.

- One definition holds a new company's whole backend and infrastructure, and a category in doubt is inside
- Designs are held against ten different new companies, and one that makes any of them write a second file is refused
- Growth to more machines, a cluster, a region, or a vendor's hosted form moves no consumer code
- Choices that shape the product take one proper form found by research, never an optional field or a second paradigm beside it
- Requests never share a server, a limit, or a failure in silence
- Vendor free or personal plans count as full plans, and who can read a credential of this project is never raised
- Every language uses functional programming: domain logic stays pure and expression-oriented, imperative code stays at system boundaries
- Data dependency decides composition: dependent operations bind and short-circuit, independent operations combine and accumulate every error
- Defects and findings are fixed at their cause, never suppressed, lowered, or guarded
- Removals delete every mention and adjust each consumer to the absence, nothing stands in for removed content
- Code files hold section dividers and tool directives alone, with no comment, as names and types state each contract
- Documents and code state each fact themselves and cite no file, decision, report, or source, `docs/PLAN.md` alone points at what owed work reads
- Settings differing by platform or build mode use the tool's own switch (profile, condition, glob, per-OS file), never a script or flag
- Tasks and sessions delete scratch files written to reach a result (downloads, extractions, captures, conversions) once the result is recorded
- Research notes under `docs/research` leave in the change that lands their facts in a document

## [01]-[TOOLING]

[DOCUMENTS]: `docs/BRIEF.md` governs every other file, and where files disagree, a lower row yields to a higher one

| [INDEX] | [FILE]                 | [HOLDS]                                                 |
| :-----: | :--------------------- | :------------------------------------------------------ |
|  [01]   | `docs/BRIEF.md`        | Product, audience, scope, and owner decisions           |
|  [02]   | `docs/SHAPE.md`        | What a consumer writes and sees                         |
|  [03]   | `docs/ARCHITECTURE.md` | Engine, crates, packages, and trials                    |
|  [04]   | `docs/design/`         | Design of each subject, one file per subject            |
|  [05]   | `docs/STANDARD.md`     | Gate, rules particular to this repository, crate ledger |
|  [06]   | `docs/PLAN.md`         | Phases, the current one, and what each owes             |

[TOOL_ROUTING]:
- ALWAYS load the coding skill of each language a change writes or reviews
- Use `code:rebuild` skill whenever code or configuration is written, rebuilt, or restructured, and `code:reduce` when it is reduced or judged for quality
- Use `code:test` skill for every test written, changed, or reviewed
- Use `search:code` skill for any fact regarding an external dependency
- Use `search:web` skill for any fact outside the repository
- Use `terminal:history` skill before rerunning, re-deriving, or asking what earlier work ran, printed, found, or settled
- Use `writing:prose` skill when writing, editing, or reviewing prose of any kind
- Run the workspace gate in `docs/STANDARD.md` before completing a change

## [02]-[IMPLEMENTATION_STANDARDS]

Values come from the code, host, or package that already states them:
- Code calls the API that provides a capability directly, and a layer adding what it lacks attaches where that API's own adapters do
- ALWAYS make invalid states unrepresentable at construction, every consumer receives a validated value without re-validating it
- ALWAYS reference members by compiler-checked symbol or generated accessor, never a name string, hand-written lookup per member, or custom generator
- ALWAYS derive values from the operation and its target, a caller passing what the operation knows (value, flag, description) is a defect

## [03]-[DEPENDENCY_POLICY]

[DEPENDENCY_SOURCES]: External dependencies, SDKs, and APIs are primary sources
- ALWAYS group manifest items and dependency rows by responsibility and order each group consistently
- ALWAYS close a dependency gap with a package, its configuration, a newer release, or a typed decode at the boundary, never a copy of its types
- ALWAYS target the newest package, host, and language release, prereleases included, an older release from memory is a defect
- ALWAYS pin dependencies in their package manifests and lockfiles, toolchains in `rust-toolchain.toml` and `flake.lock`
- ALWAYS reference a package directly in every crate or package that names its types

## [04]-[CODE_QUALITY]

Architecture: no flat folders, no tiny or oversized files, no coined names (`writing:prose`):
- Crates and packages hold one concern of `docs/ARCHITECTURE.md` whole, and their folders group files of one concept
- Growth lives in names, categories, and general shapes, never in speculative code, exports, constants, types, or folders today's work lacks
- Checkers report defects: a rule flagging correct code or forcing a declaration is rebuilt or deleted in its own repository, never obeyed
- Rebuild code with its consumers, never move, alias, re-export, forward, wrap, or extract helpers, and leave no adapter or old path
- Reduce surface (internal and external), lines, and logic by removing content and folding its capability into a smaller surface, never into nesting
- Public API and capability a plan names never go for lacking readers, reader count folds private declarations alone, weak API is rebuilt in place
- New code adds a capability the existing code lacked, at the depth and quality of the code it joins

- ALWAYS treat external packages as first class: newest release, every capability integrated, deep usage over surface usage
- ALWAYS derive values and logic from the host, packages, and declarations, a hand-rolled, hardcoded, or wrapped form of them is a defect
- NEVER let a string decide behavior: rebuild the logic over the value it stands for, never an enum renaming the strings
- NEVER nest code more than 3 levels, flatten it by rebuilding the logic chain, never by extracting helpers or forwarding
- Declared structs, enums, types, constants, and strings stay only where no host, package, or declaration states their fact and they remove logic
- Fewer, richer objects: one object replaces objects of different types, and consumers are rebuilt to its shape
- Values and control flow are algebraic: one parameterized value, field, or member replaces a family of near-identical ones
- Logic walks and parses its input once, bounds recursion, and looks keyed data up by key, never a repeated pass or linear search

## [05]-[FILE_ORGANIZATION]

Source files group declarations into sections and a type's members into groups named by what they do, `<marker>` is the language's line comment:

```text
<marker> --- [<SECTION>] -----------------------------------------------------------------

<type>

    <marker> --- [<GROUP>]

    <member>
```

[SECTIONS]: Sections follow table order, and a file omits a section it holds no declaration for

| [INDEX] | [LABEL]         | [HOLDS]                                                        |
| :-----: | :-------------- | :------------------------------------------------------------- |
|  [01]   | `[TYPES]`       | Aliases, interfaces, protocols, delegates, enums               |
|  [02]   | `[CONSTANTS]`   | Literals, limits, and error codes reading no later declaration |
|  [03]   | `[MODELS]`      | Records, unions, value objects, schemas, data classes          |
|  [04]   | `[ERRORS]`      | Error variants                                                 |
|  [05]   | `[SERVICES]`    | Types owning a resource, handle, or host dependency            |
|  [06]   | `[OPERATIONS]`  | Pure transforms, effects, and algorithms over models           |
|  [07]   | `[COMPOSITION]` | Host entry points, command registration, layers, wiring        |
|  [08]   | `[EXPORTS]`     | Export lists, `__all__`                                        |

[DIVIDERS]: One label names one concept in every file
- ALWAYS open a section with a full divider: comment marker, `---`, one `[UPPER_SNAKE]` label, dashes to column 90
- ALWAYS open a subsection with a divider without dashes, indented with its members, when one type or section holds more than one member group
- ALWAYS place every declaration under a divider, the preamble (imports, namespace, shebang, `set` flags, assembly attributes) precedes the first one
- ALWAYS place every member of a subdivided type or section under a `[<GROUP>]` subsection that names what its members do
- ALWAYS keep a type's fields in one group with the members that only set or compute them, and each constant or helper in the group reading it
- ALWAYS place every declaration and table of one concept in one section, each group under a subsection in place of a separate section
- ALWAYS add a `[<SECTION>]` label the table lacks only when it names its declarations better, placed after the closest table section
- ALWAYS keep a type's members, nested types, union cases, and companion factories in the section of the type
- ALWAYS order inside a section by type, then dependency, then domain order (lifecycle, severity, case order), then public before private
- ALWAYS place a registry, lookup table, or decoder that reads a later declaration in a section after it, `[CONSTANTS]` holds no such value

[LANGUAGES]: Each language maps its constructs to the same labels
- C#: a static class of extension or IO functions is `[OPERATIONS]`
- C#: static fields keep declaration order when a later initializer reads an earlier field
- Python: `TYPE_CHECKING` blocks and conditional imports join the preamble, `__all__` under `[EXPORTS]` closes a module other modules import
- TypeScript: runtime schemas and data classes are `[MODELS]`
- Rust: traits and unit enums are `[TYPES]`, payload enums `[MODELS]`, error enums `[ERRORS]`
- Rust: `impl` blocks sit in the section of their type
- Rust: `mod` lines are `[COMPOSITION]`, `pub use` lists `[EXPORTS]`
- SQL: types and domains are `[TYPES]`, tables `[MODELS]`, functions `[OPERATIONS]`, indexes, triggers, and grants `[COMPOSITION]`
- Configuration files: sections name the tool or table they configure (`[RUFF]`, `[TOOLS]`)
