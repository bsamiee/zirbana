# [NAMING]

Use the words of the capability or protocol, and one word for a concept in the Rust model, the language SDKs, command help and documentation.

## [01]-[SUBJECTS]

- Name a type or module for the concept it models, and an operation for the result or effect its caller requests
- Qualify an ambiguous name with what the caller needs (`RecordSet`, `RecordKey`). The module path provides the rest
- Name a capability with a specific noun in place of `Manager`, `Helper` or `Info`
- Use verbs for operations, and `is` or `has` for predicates (`Zone::is_delegated`)
- Use one name across implementations. Distinguish operations with different effects, as `Supplier` does with `create` and `recover`
- Keep the spelling of a provider at the wire and SDK boundary. Public operations across providers use the terms of the shared contract
- Use field terms for packages and directories. The product name belongs in the package identifier or executable name alone

GitHub sends `state`. The [code host client](../../crates/infrastructure/code-hosts/github.rs) decodes that field into `PullRequest::is_open`.

## [02]-[LANGUAGES]

Follow the language's naming conventions. Where the language leaves a choice, use these rules.

- Write constants in TypeScript as `UPPER_SNAKE_CASE`, its files in `kebab-case` and all names in SQL as `snake_case`
- Use kebab case for Cargo packages, features and CLI subcommands
- Name an error type for its operation or subject, as in `FixtureError`. In Rust, treat acronyms as words, as in `DnsError`
- Make the file of a TypeScript subject its entry point, as `testing.ts` is for `zirbana/testing`
- Prefix a Python module that is private to the distribution with `_` (`_records.py`)
