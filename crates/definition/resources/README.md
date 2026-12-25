# [RESOURCES]

`zirbana-resources` reads the connections of a program from environment variables into types that a library can accept, such as a PostgreSQL database or a bucket. One error names every variable that is missing or malformed. It opens no connection, has no dependencies and builds on stable Rust.

```rust
use zirbana_resources::{RelationalDatabase, Resource, Unset};

const DB: Resource<RelationalDatabase> = Resource::new("shop", "ZIRBANA_DB");

fn address(database: &RelationalDatabase) -> String { format!("{}:{}", database.host, database.port) }

fn main() -> Result<(), Unset> {
    let database = DB.read()?;
    println!("{} at {}", database.database, address(&database));
    Ok(())
}
```

`DB` reads `ZIRBANA_DB_HOST`, `ZIRBANA_DB_PORT` and the other fields of its type. The first argument is the name of the program in the error.

In a Zirbana project, `zirbana generate` writes these constants for each app that depends on this crate. [SHAPE](../../../docs/SHAPE.md#03-app_access) says when to use `url`, `pool_url` or `read_url`.

- `read` looks at the environment each time you call it and keeps nothing
- `read_from` takes the variables from a function, such as a map in a test: `DB.read_from(|name| values.get(name))`
- Ports, whole numbers and flags have one spelling, so `080`, `+80` and `True` are malformed. An empty text is a value

After `read`, the error advises to start the program with `zirbana exec`. Outside of a Zirbana project, call `read_from(|name| std::env::var_os(name))`, which leaves this out.

## [01]-[RECORDS_OF_YOUR_OWN]

State each field once with its type and the end of its variable's name.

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

`SEARCH` reads `SEARCH_DATABASE_HOST`, `SEARCH_TOKEN` and `SEARCH_TIMEOUT`. Import `Value` and `Variables` beside `record`, as the macro names them. Every field is required.

Read each credential as `Secret`, which prints as `<hidden>` with `{:?}`. Values of other types appear in logs, and in the error when they are malformed. `Secret` derefs to `str` for a driver, and its memory is not erased.
