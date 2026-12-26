# [RESOURCES]

`zirbana-resources` reads connection details from environment variables into Rust records. One error names every variable that is missing or malformed. The crate opens no connection, has no dependencies and builds on stable Rust.

Add the crate from a local checkout with `cargo add --path /path/to/Zirbana/crates/definition/resources`.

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
- `DB.read_from(|name| values.get(name))` leaves the map intact for another read
- `DB.read_from(|name| values.remove(name))` moves values in declaration order. Failed reads still consume all available values
- Ports, whole numbers and flags have one spelling, so `080`, `+80` and `True` are malformed. An empty text is a value

After `read`, the error advises to start the program with `zirbana exec`. Outside of a Zirbana project, call `read_from(|name| std::env::var_os(name))`, which leaves this out.

## [01]-[RECORDS_OF_YOUR_OWN]

State each field once with its type and the end of its variable's name. Fields share the visibility of the record.

```rust
use zirbana_resources::{RelationalDatabase, Resource, Secret, Unset, Value, Variables, record};

record! {
    pub struct Search {
        database: RelationalDatabase = "DATABASE",
        token: Secret = "TOKEN",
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
