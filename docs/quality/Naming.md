# [NAMING]

Names come from the documentation of their field, and casing from each language's own style guide.

## [01]-[RULES]

- Words are the field's documented terms, one per concept: nouns for values, verbs for functions, `is` or `has` for predicates
- Look the term up where practitioners read it (PostgreSQL, Docker, OCI, systemd, the provider's API) before naming a type for it
- One word names one concept in the definition, the engine, the CLI and the documents
- Files and folders name their concept. A module and its primary export share one name
- Name the capability callers use. A mechanism belongs in a name when callers work with it directly
- Kind suffixes (`Manager`, `Helper`, `Data`, `Info`, `Support`) leave a name
- Broad words naming one kind among many take that kind's qualifier (`DnsRecord`, never `Record` beside a state record)
- Past participles name no type or module. `Wanted` becomes `ContainerSpec`
- Crates binding a host or SDK take that host's terms for its subsystems
- Product names appear in package identifiers alone
- Renames change every reference, file and folder in one commit

## [02]-[LANGUAGES]

| [INDEX] | [LANGUAGE] | [TYPES]      | [FUNCTIONS]  | [CONSTANTS]        | [FILES]      |
| :-----: | :--------- | :----------- | :----------- | :----------------- | :----------- |
|  [01]   | Rust       | `PascalCase` | `snake_case` | `UPPER_SNAKE_CASE` | `snake_case` |
|  [02]   | TypeScript | `PascalCase` | `camelCase`  | `UPPER_SNAKE_CASE` | `kebab-case` |
|  [03]   | Python     | `PascalCase` | `snake_case` | `UPPER_SNAKE_CASE` | `snake_case` |
|  [04]   | C#         | `PascalCase` | `PascalCase` | `PascalCase`       | `PascalCase` |
|  [05]   | SQL        | `snake_case` | `snake_case` | None               | `snake_case` |

- Rust conversions take `as_` for a free borrowed view, `to_` for one that does work and `into_` for a consuming one
- Rust acronyms are one word (`DnsZone`, `Uuid`)
- TypeScript holds no `index.ts`, and `errors.ts` exports `*Error` names
- Python marks a name private to a module or distribution with `_`
