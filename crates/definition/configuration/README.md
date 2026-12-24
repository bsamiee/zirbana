# [ZIRBANA_CONFIGURATION]

Typed access to the environment variables an app receives, in TypeScript, JavaScript, Python, C# and Rust. Each read names every missing or malformed variable together.

```rust
use zirbana::App;
use zirbana_configuration::Target;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let app: App = serde_json::from_str(r#"{"id":"app:web","source":{"node":{"folder":"./web"}},"resources":{"db":{"postgres":{}}}}"#)?;
    print!("{}", Target::TypeScript.render(&app));
    Ok(())
}
```

- `SourceTree::locate` asks the app's compiler where the file belongs: TypeScript 7, a Python build backend, MSBuild's compile items or a Cargo target
- `SourceTree::locate_all` reads a Cargo workspace or a TypeScript project for all apps sharing it together, and reports every fault
- `SourceTree::write` places the files `locate_all` found beside a `.gitignore`, and leaves a file whose bytes are current untouched
- `Toolchain` states the command search path and where to find a TypeScript compiler
- `ProjectError` tells a project to change from a tool to install, a name to free and a file that cannot be read, and keeps the tool's own diagnostic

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
- Generated files hold the same types when the app has no such dependency. `Library` states the choice, read from Cargo or MSBuild
- Passwords and connection URLs are `Secret`. They print as `<hidden>` and pass to a driver as text
