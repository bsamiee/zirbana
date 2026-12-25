# [ZIRBANA_CONFIGURATION]

`zirbana-configuration` writes the file through which an app reads its environment variables, typed and in its own language: TypeScript, JavaScript, Python, C# or Rust. It finds the folder where the compiler or interpreter of the app takes such a file, renders it from an `App` of [`zirbana`](../project/README.md) and replaces it safely. The crate needs a nightly Rust toolchain and a Tokio runtime with I/O enabled.

```rust
#![feature(default_field_values)]

use std::path::Path;

use zirbana::App;
use zirbana_configuration::SourceTree;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let web: App = serde_json::from_str(r#"{"id":"app:web","source":{"node":{"path":"./web"}},"resources":{"db":{"postgres":{}}}}"#)?;
    let tree = SourceTree { root: Path::new("."), .. };
    let mut files = Vec::new();
    for (app, file) in tree.locate([&web]).await? {
        let file = file?;
        files.push((app.id.name(), file.path, file.target.render(app)));
    }
    let written = tree.write(files).await.map_err(|(app, error)| format!("app `{app}`: {error}"))?;
    written.iter().for_each(|path| println!("{}", path.display()));
    Ok(())
}
```

Code in `web` then imports `getDb` from `zirbana/resources.ts`. [App access](../../../docs/design/definition.md#06-app_access) lists the file and folder of each language.

## [01]-[LOCATING]

`SourceTree::locate` answers for each app on its own, so one fault hides no other file. It leaves out an app that is an image, and one without a folder or project file at its path. Compare the answer with your apps to notice a wrong path.

| [INDEX] | [SOURCE]           | [DECIDES]                                                        | [NEEDS]                          |
| :-----: | :----------------- | :--------------------------------------------------------------- | :------------------------------- |
|  [01]   | Node with a config | Files that `tsconfig.json` or `jsconfig.json` compiles           | Node 26, TypeScript 7.1 or later |
|  [02]   | Node without one   | Folder of the app                                                | Nothing                          |
|  [03]   | Python             | `pyproject.toml` and the packages on disk                        | Nothing                          |
|  [04]   | C#                 | Compile items and root namespace of each target framework        | `dotnet`                         |
|  [05]   | Rust               | Binary in `bin` or `default-run`, else library, else only binary | `cargo`                          |

`Toolchain::path` replaces `PATH` for these programs. `compiler_root` names a folder with TypeScript for apps that have none, by default the root. `bound` limits how many programs run at once, by default to the number of processors.

`ProjectError` says who has to act:
- `Refused` -> Change the project it names. It holds the message of the tool, such as the TypeScript diagnostic
- `Unavailable` -> Install the tool it names
- `Taken` -> Move the code, dependency or app that uses the name
- `Inaccessible` -> Repair the path that cannot be read or written

## [02]-[WRITING]

`SourceTree::write` looks at every folder before it writes. When one holds code of the app, it returns `Taken` and has written nothing. It then replaces each file whole, so no program reads half of one. When a later file fails, earlier ones are already new. Correct the cause and repeat the call.

- Files that would not change are left alone, and so is their modification time
- Changes made by hand in a generated file are lost
- `.gitignore` beside the file keeps it out of the repository. Delete it to check the file in. It returns only when the file is gone too

## [03]-[GENERATED_CODE]

Importing the file reads no variable. Each read takes them as they are at that moment and names all that are missing or malformed in one error.

- Values have one spelling. `true` and `false` are the only flags, and `+80` or `080` is no port. An empty text counts as a value
- Errors show a malformed value, but never one declared as a secret or password
- TypeScript, JavaScript and Python files use no package, unless they hold queries
- Rust and C# files hold connection types of their own, unless the app depends on a library with them

To pass a connection to another library, both have to use the same types. Add [`zirbana-resources`](../resources/README.md) to a Rust app, or [`Zirbana`](../../../sdks/dotnet/Zirbana/README.md) to a C# app. `locate` sees that dependency and puts the choice into `Target` as `Library`. In Cargo it has to be a normal dependency that is not optional, renamed or limited to a platform. In .NET, every target framework needs the reference.

Node and Python apps call `getDb()` and `get_db()`. Rust apps declare `mod resources;` in the root file of their target and call `resources::DB.read()`. C# apps call `Resources.Db.Read()` from their root namespace.

`resources()`, `resources::RESOURCES.read()` and `Resources.Load()` read everything the app declares. Call them at the start of a process that must not run with a part of its values. Each reader also takes another source than the environment, such as `read_from` in Rust, or `Resources.Db.Read(name => configuration[name])` in ASP.NET Core.

## [04]-[SQL_QUERIES]

With the `postgres` feature, `Target::render_with_queries` adds a typed function for each SQL statement of a Node or Python app. A `Query` holds the key of the database, the statement and its [description](../../databases/postgres/README.md#06-statement_description), which a real PostgreSQL server supplies.

- Node functions take a Postgres.js client or transaction. Python functions return the statement and its arguments for a Psycopg raw cursor
- Node reads `int8`, `numeric` and `money` as text, since a `number` cannot hold them all
- Every argument accepts `null`, as PostgreSQL does not say which ones can be
- Pass the queries of one database one after another, and name each one as an identifier
- Refused are queries of a Rust or C# app, repeated column names in Node, and names that become the same in Python, as `x1` and `x_1`
