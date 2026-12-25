# [NAMING]

Use the words of the capability or protocol, and one word for a concept in the Rust model, the language SDKs, command help and documentation.

## [01]-[SUBJECTS]

- Name a type or module for the concept it models, and an operation for the result or effect its caller requests
- Qualify an ambiguous name with what the caller needs (`RecordSet`, `RecordKey`). The module path provides the rest
- Name a capability with a specific noun in place of `Manager`, `Helper` or `Info`
- Use verbs for operations, and `is` or `has` for predicates (`Zone::is_delegated`)
- Use one name for an operation in all implementations, and other names where behavior differs (`create`, `adopt`, `read` and `recover` of `Supplier`)
- Keep the spelling of a provider at the wire and SDK boundary. Public operations across providers use the terms of the shared contract
- Use field terms for packages and directories. The product name belongs in the package identifier or executable name alone

`PullRequest` of `code-hosts` shows the wire rule. GitHub sends `state`, and the field that callers read is `is_open`.

## [02]-[LANGUAGES]

| [INDEX] | [LANGUAGE] | [TYPES]          | [FUNCTIONS]  | [CONSTANTS]        | [FILES]      |
| :-----: | :--------- | :--------------- | :----------- | :----------------- | :----------- |
|  [01]   | Rust       | `UpperCamelCase` | `snake_case` | `UPPER_SNAKE_CASE` | `snake_case` |
|  [02]   | TypeScript | `PascalCase`     | `camelCase`  | `UPPER_SNAKE_CASE` | `kebab-case` |
|  [03]   | Python     | `CapWords`       | `snake_case` | `UPPER_SNAKE_CASE` | `snake_case` |
|  [04]   | C#         | `PascalCase`     | `PascalCase` | `PascalCase`       | `PascalCase` |
|  [05]   | SQL        | `snake_case`     | `snake_case` |                    | `snake_case` |

- Use kebab case for Cargo packages, features and CLI subcommands
- Name an error type for its operation or subject, and treat an acronym as a word (`DnsError`). TypeScript follows the first half (`FixtureError`)
- Make the file of a TypeScript subject its entry point, as `testing.ts` is for `zirbana/testing`
- Prefix a Python module that is private to the distribution with `_` (`_records.py`)
