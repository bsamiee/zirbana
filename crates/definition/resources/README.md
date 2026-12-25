# [RESOURCES]

Connections a program reads from its environment, as types a library can accept. It has no dependencies and builds on stable Rust.

```rust
use zirbana_resources::{RelationalDatabase, Resource, Unset};

const DB: Resource<RelationalDatabase> = Resource::new("shop", "ZIRBANA_DB");

fn pool_url(database: &RelationalDatabase) -> &str { &database.pool_url }

fn main() -> Result<(), Unset> {
    let database = DB.read()?;
    println!("{} reads {} bytes of URL", database.user, pool_url(&database).len());
    Ok(())
}
```

`zirbana generate` writes these constants for each resource an app declares. Add this crate to share the types between an app and its libraries.

- `Resource::read` takes the process environment and `read_from` any other source
- `Unset` holds one `Fault` per variable that is missing or malformed, with the name of the variable and the `Reason`
- `Unset` advises `zirbana exec` in its message after `read` alone
- `Secret` derefs to `str`, prints as `<hidden>` and is built from text with `Secret::from`
- `SOURCE` is the text of the reading types, for a generator writing them into an app without this dependency. Leave out its `#[macro_export]` there

## [01]-[TESTS]

Functions that accept a connection take one from a literal or from a map of variables, without a change to the process environment.

```rust
use std::collections::HashMap;

use zirbana_resources::{Process, Resource, Unset};

const SEARCH: Resource<Process> = Resource::new("shop", "ZIRBANA_SEARCH");

fn health(search: &Process) -> String { format!("{}/health", search.url) }

fn main() -> Result<(), Unset> {
    let values = HashMap::from([
        ("ZIRBANA_SEARCH_HOST", "localhost"),
        ("ZIRBANA_SEARCH_PORT", "9200"),
        ("ZIRBANA_SEARCH_URL", "http://localhost:9200"),
    ]);
    let search = SEARCH.read_from(|name| values.get(name))?;
    assert_eq!(health(&search), "http://localhost:9200/health");
    Ok(())
}
```

## [02]-[RECORDS_OF_YOUR_OWN]

State each field once with its type and the end of its variable's name. An error names the faults of all fields together.

```rust
use zirbana_resources::{RelationalDatabase, Resource, Secret, Unset, Value, Variables, record};

record! {
    /// What the search service needs.
    pub struct Search {
        database: RelationalDatabase = "DATABASE",
        token: Secret = "TOKEN",
        /// Seconds to wait for an answer.
        timeout: Seconds = "TIMEOUT",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seconds(pub u64);

impl Value for Seconds {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        variables.parsed("a number of seconds", |text| text.parse().ok()).map(Self)
    }
}

const SEARCH: Resource<Search> = Resource::new("shop", "SEARCH");

fn main() -> Result<(), Unset> {
    println!("{} seconds", SEARCH.read()?.timeout.0);
    Ok(())
}
```

`SEARCH` reads `SEARCH_DATABASE_HOST`, `SEARCH_TOKEN` and `SEARCH_TIMEOUT`. A field takes any type with `Value`, `Debug`, `Clone` and `Eq`. The message of a malformed value shows the value, so read a credential as `Secret`.

## [03]-[POSTGRESQL_URLS]

| [INDEX] | [FIELD]    | [USE]                                                            |
| :-----: | :--------- | :--------------------------------------------------------------- |
|  [01]   | `url`      | Direct connection for session state, `LISTEN` and advisory locks |
|  [02]   | `pool_url` | Transaction pool for request handlers and workers                |
|  [03]   | `read_url` | Read-only role on configured reader endpoint or primary          |
