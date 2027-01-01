# [NAMING]

Use the words of the capability or protocol, and one word for a concept in the Rust model, the language SDKs, command help and documentation.

## [01]-[SUBJECTS]

- Name a type or module for the concept it models, and an operation for the result or effect its caller requests
- Qualify an ambiguous name with what the caller needs (`RecordSet`, `RecordKey`). The module path provides the rest
- Name a capability with a specific noun in place of `Manager`, `Helper` or `Info`
- Use verbs for operations, and `is` or `has` for predicates (`RecordSet::is_proxied`)
- Use one name across implementations. Distinguish operations with different effects, as `Supplier` does with `remove` and `release`
- Keep the spelling of a provider at the wire and SDK boundary. Public operations across providers use the terms of the shared contract
- Use field terms for packages and directories. The product name belongs in the package identifier or executable name alone
- Name a file for its primary declaration or the concept its declarations share
- Catch-all words (`utils`, `helpers`, `common`, `types`) name no concept, so no file has such a name
- Leave out words the enclosing package, folder, module or type states. Nested modules never share one name
- Name an operation that returns a value for its result (`extent`) and one that acts with a verb (`write`)
- Rename every reference, string, file and folder in one change

GitHub sends `closed_at`. The [code host client](../../crates/infrastructure/code-hosts/github.rs) decodes that field into `PullRequest::closed`.

## [02]-[TRADE_TERMS]

Trade terms already have a meaning outside this repository. Coined terms have one only here, even when the word is in a dictionary. Take a name from the first of these sources that covers the subject with the same meaning.

1. Documentation of the SDK, server or host the code calls
2. Standard or language reference of the field
3. Textbook, paper or established library of the field

- Take the term of the API the code calls when sources disagree
- Write plain words for the subject when the field has no term (`stop_timeout`). Metaphors and shortened words are coined
- Judge a word by its field. A lease is a trade term for expiring ownership and coined for a database row
- Use a vendor's feature name for that feature alone

| [INDEX] | [COINED]                              | [TRADE]               | [SOURCE]                         |
| :-----: | :------------------------------------ | :-------------------- | :------------------------------- |
|  [01]   | `stated`, `wanted`, `asked`           | `declared`, `desired` | Kubernetes object specifications |
|  [02]   | `found`, `seen`, `standing`           | `observed`, `current` | Kubernetes controller references |
|  [03]   | `keeper` for a process that cleans up | `reaper`              | Testcontainers and Docker        |
|  [04]   | `held`, `kept`, `named`, `made`       | Noun of the value     | `lease`, `record`, `container`   |

Participles alone (`held`, `refused`, `listed`) say what happened to a value and hide what it is. Bind the noun.

## [03]-[LANGUAGES]

Follow the language's naming conventions. Where the language leaves a choice, use these rules.

- Write constants in TypeScript as `UPPER_SNAKE_CASE`, its files in `kebab-case` and all names in SQL as `snake_case`
- Use kebab case for Cargo packages, features and CLI subcommands
- Name an error type for its operation or subject, as in `FixtureError`. In Rust, treat acronyms as words, as in `DnsError`
- Make the file of a TypeScript subject its entry point, as `testing.ts` is for `zirbana/testing`
- Prefix a Python module that is private to the distribution with `_` (`_records.py`)
