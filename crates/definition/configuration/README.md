# [ZIRBANA_CONFIGURATION]

Typed access to the environment variables an app receives, in TypeScript, JavaScript, Python, C# and Rust. Each read names every missing or malformed variable together.

```rust
use zirbana::App;
use zirbana_configuration::Target;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let app: App = serde_json::from_str(r#"{"id":"app:web","source":{"node":{"path":"./web"}},"resources":{"db":{"postgres":{}}}}"#)?;
    print!("{}", Target::TypeScript.render(&app));
    Ok(())
}
```

- `SourceTree::locate` finds the file of each app through TypeScript 7.1 or later, a Python build backend, MSBuild compile items or a Cargo target. It answers for each app, so one fault hides no other file
- `SourceTree::write` writes rendered text to the located paths with a `.gitignore`. It refuses a folder that holds other code, and leaves a deleted `.gitignore` deleted for a team that checks the file in
- `SourceTree { root, .. }` takes a `Toolchain` with the command search path and TypeScript compiler, and a `bound` on concurrent tools
- `ProjectError` distinguishes a project change from a missing tool, a name that is taken and a file that cannot be read or written. It keeps the tool's own diagnostic and names files relative to the tree

With the `postgres` feature, pass each SQL statement, resource key and [PostgreSQL description](../../databases/postgres/README.md) to `Target::render_with_queries` as a `queries::Query`, then pass the rendered text to `SourceTree::write`. Node apps get Postgres.js operations. Python apps get statements and positional arguments for Psycopg raw cursors.

## [01]-[RUST_AND_CSHARP]

Each declared resource is one value to import. Reading it takes the variables as they stand at that call.

```rust
mod resources;

fn main() -> Result<(), resources::Unset> {
    let database = resources::DB.read()?;
    println!("{}", database.host);
    Ok(())
}
```

```csharp
await using var source = NpgsqlDataSource.Create(Resources.Db.Read().PoolConnectionString);
```

- `resources::RESOURCES.read()` and `Resources.Load()` read everything the app declares, so a process can refuse to start with every fault listed
- `read_from` and `Read(source)` take another source, such as `Resources.Db.Read(name => configuration[name])` in ASP.NET Core
- Depend on [`zirbana-resources`](../resources) or [`Zirbana`](../../../sdks/dotnet/Zirbana) to share connection types with other libraries
- Without that dependency, the generated file holds the types its app uses. `Library` states the choice, read from Cargo or MSBuild
- Passwords and connection URLs are `Secret`. They print as `<hidden>` and pass to a driver as text
