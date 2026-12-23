# zirbana-configuration

Typed access to the environment variables an app receives, in TypeScript, JavaScript, Python, C# and Rust. Generated files import no package, read each variable once and name every missing or malformed one together.

```rust
use zirbana::App;
use zirbana_configuration::Target;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let app: App = serde_json::from_str(r#"{"id":"app:web","source":{"node":{"folder":"./web"}},"needs":{"db":{"postgres":{}}}}"#)?;
    print!("{}", Target::TypeScript.render(&app));
    Ok(())
}
```

- `SourceTree::locate` asks the app's compiler where the file belongs: TypeScript 7, a Python build backend, MSBuild's compile items or a Cargo target
- `SourceTree::locate_all` evaluates a Cargo workspace or a TypeScript program once for all apps sharing it, and reports every fault together
- `SourceTree::write` places the files of all apps beside a `.gitignore`, and leaves a file whose bytes are current untouched
- `Toolchain` states the command search path and where to find a TypeScript compiler
- `ProjectError` names the project file and keeps the tool's own diagnostic
