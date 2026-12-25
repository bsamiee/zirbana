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
- `Option<T>` is `None` when none of the variables of `T` is set. A connection that is set in part is a fault, and an empty variable is set
- `SOURCE` is the text of the reading types, for a generator writing them into an app without this dependency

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

Implement `Value` to read a type from the variables that start with a name. Read every field before the first `?`, so the error names all faults together.

```rust
use core::time::Duration;

use zirbana_resources::{RelationalDatabase, Secret, Value, Variables};

struct Search {
    database: RelationalDatabase,
    token: Option<Secret>,
    timeout: Duration,
}

impl Value for Search {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let database = variables.property("DATABASE");
        let token = variables.property("TOKEN");
        let timeout = variables.at("TIMEOUT").parsed("a number of seconds", |text| text.parse().ok());
        Some(Self { database: database?, token: token?, timeout: Duration::from_secs(timeout?) })
    }
}
```

`Resource::<Search>::new("shop", "SEARCH")` reads `SEARCH_DATABASE_HOST`, `SEARCH_TOKEN` and `SEARCH_TIMEOUT`. `property` reads any `Value`, and `at` with `parsed` any other type. The message of a malformed value shows the value, so read a credential as `Secret`.

## [03]-[POSTGRESQL_URLS]

| [INDEX] | [FIELD]    | [USE]                                                            |
| :-----: | :--------- | :--------------------------------------------------------------- |
|  [01]   | `url`      | Direct connection for session state, `LISTEN` and advisory locks |
|  [02]   | `pool_url` | Transaction pool for request handlers and workers                |
|  [03]   | `read_url` | Read-only role on configured reader endpoint or primary          |
