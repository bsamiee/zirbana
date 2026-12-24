# [RESOURCES]

Connections an app reads from its environment, as types a library can accept. It has no dependencies and builds on stable Rust.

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

- `Resource::read` takes the process environment and `read_from` any other source. `Unset` holds one `Fault` per variable missing or malformed
- `Value` reads a type from the variables at a name. Implement it for a record to read its fields together
- `Secret` derefs to `str` and prints as `<hidden>`
- `SOURCE` is the text of these types, for a generator writing them into an app without this dependency

## [01]-[POSTGRESQL_URLS]

| [INDEX] | [FIELD]    | [USE]                                                                       |
| :-----: | :--------- | :-------------------------------------------------------------------------- |
|  [01]   | `url`      | Direct connection for session state, `LISTEN` and advisory locks            |
|  [02]   | `pool_url` | Transaction pool for request handlers and workers                           |
|  [03]   | `read_url` | Read-only role, on a replica when the server has one and the primary if not |
