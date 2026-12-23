# [NAMING]

Use the vocabulary of the capability or protocol. Keep the concept consistent across the Rust model, the language SDKs, command help and documentation.

## [01]-[SUBJECTS]

- Name types and modules for the concept they model. Name operations for the result or effect the caller requests
- Qualify an ambiguous name with the information the caller needs (`RecordSet`, `RecordKey`). Let the module path provide the rest
- Name capabilities with specific nouns in place of `Manager`, `Helper` or `Info`. Use verbs for operations and `is` or `has` for predicates
- Preserve distinctions that change behavior (`create`, `adopt`, `read`, `recover`). Use the same name for the same operation across implementations
- Retain provider spellings at wire and SDK boundaries. Use the shared contract's terms in public operations across providers
- Use field terms in package and directory names. Put the product name in its package identifier or executable name
- Rename the declaration and every owned reference, including imports, exports, schemas and paths that resolve by name

## [02]-[LANGUAGES]

| [INDEX] | [LANGUAGE] | [TYPES]          | [FUNCTIONS]  | [CONSTANTS]        | [FILES]      |
| :-----: | :--------- | :--------------- | :----------- | :----------------- | :----------- |
|  [01]   | Rust       | `UpperCamelCase` | `snake_case` | `UPPER_SNAKE_CASE` | `snake_case` |
|  [02]   | TypeScript | `PascalCase`     | `camelCase`  | `UPPER_SNAKE_CASE` | `kebab-case` |
|  [03]   | Python     | `CapWords`       | `snake_case` | `UPPER_SNAKE_CASE` | `snake_case` |
|  [04]   | C#         | `PascalCase`     | `PascalCase` | `PascalCase`       | `PascalCase` |
|  [05]   | SQL        | `snake_case`     | `snake_case` |                    | `snake_case` |

- Use kebab case for Cargo package and feature names and CLI subcommands. Cargo derives the default library name in snake case
- In Rust, use `as_` for a cheap borrowed conversion, `to_` for a conversion that does work and `into_` for one that consumes the receiver
- Treat acronyms as words in Rust (`DnsError`) and use an operation or subject to qualify error types
- Use the TypeScript subject file as the entry point and name exported failures for their operation or subject
- Prefix distribution-private Python modules with `_`

[Rust naming](https://rust-lang.github.io/api-guidelines/naming.html) · [Python naming](https://peps.python.org/pep-0008/#naming-conventions) · [C# naming](https://learn.microsoft.com/en-us/dotnet/csharp/fundamentals/coding-style/identifier-names)
