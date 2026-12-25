# [ZIRBANA_CONFIGURATION]

`zirbana-configuration` writes a source file through which an app reads its environment variables with types, in TypeScript, JavaScript, Python, C# or Rust. It takes the variables from an `App` of [`zirbana`](../project/README.md) and finds the folder where the compiler or interpreter of the app expects the file.

```rust
#![feature(default_field_values)]

use core::slice;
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
    let written = tree.write(slice::from_ref(&web), files).await.map_err(|(_, error)| error)?;
    written.files.iter().for_each(|path| println!("{}", path.display()));
    Ok(())
}
```

Code in `web` then imports `getDb` from `zirbana/resources.ts`. [App access](../../../docs/design/definition.md#06-app_access) lists the file and folder of each language. The crate needs a nightly Rust toolchain and a Tokio runtime with I/O enabled.

## [01]-[SOURCES]

`locate` runs the tools of the app to find its folder. It returns one result for each app, so a fault in one leaves the others alone. Apps that are images are left out.

These programs have to be installed:
- Node 26 and TypeScript 7.1 or later, for Node apps with a `tsconfig.json` or `jsconfig.json`
- `dotnet` for C# apps, and `cargo` for Rust apps

`Toolchain::path` replaces `PATH` for them. `compiler_root` names a folder with TypeScript for apps that have none.

## [02]-[WRITING]

`write` replaces a file it wrote before, with any change somebody made in it. In a folder that holds other code of the app, it returns `Taken` and writes no file at all. If a later file fails, earlier ones are already new, so repeat the call.

`write` also adds a `.gitignore`, which keeps the file out of the repository. Delete it to check the file in, and it stays deleted.

`write` records the path and digest of each file in `.zirbana/generated.json` under `root`, also out of the repository. Pass every app of the definition with the files you write now, as a recorded file goes once its app is gone, is an image or has its file elsewhere. Files of the other apps stay.

`Written::removed` lists the files that went. `Written::kept` lists a file whose text somebody changed, and a folder that holds other files. They stay, and the record forgets them. After an error, call `write` again to finish the removal. Runs that write in one `root` at once wait for each other.

## [03]-[GENERATED_CODE]

| [INDEX] | [LANGUAGE]             | [ONE_RESOURCE]         | [ALL]                         |
| :-----: | :--------------------- | :--------------------- | :---------------------------- |
|  [01]   | TypeScript, JavaScript | `getDb()`              | `resources()`                 |
|  [02]   | Python                 | `get_db()`             | `resources()`                 |
|  [03]   | Rust                   | `resources::DB.read()` | `resources::RESOURCES.read()` |
|  [04]   | C#                     | `Resources.Db.Read()`  | `Resources.Load()`            |

Importing the file reads nothing. Each call reads the variables of that moment, and its error names all that are missing or malformed. Read all of them at the start of a process that must not run with a part. Rust apps declare `mod resources;` in the root file of their target.

Declare each credential as a secret. Records and errors show the value of any other setting, and can end in a log.

C# files declare everything in a namespace of their own, so no name of the project conflicts with theirs. The app `shop` states `using Zirbana.ShopApp;`.

Generated files need no package, except for SQL queries and [messages](#04-messages). To pass a Rust or C# connection to another library, make the app depend on [`zirbana-resources`](../resources/README.md) or [`Zirbana`](../../../sdks/dotnet/Zirbana/README.md), and the file uses their types. In Cargo this has to be a normal dependency, not optional, renamed or for one platform. In .NET, every target framework needs it.

## [04]-[MESSAGES]

When a queue or stream states a `message`, the file declares its type and a connection that carries it. The type is named after the queue, or else the key of the resource, with `Message` at the end. Keys of one named queue share it. The jobs functions of the SDK then check what the app sends and give a handler its payload in that type.

| [INDEX] | [LANGUAGE] | [TYPE]                      | [CONNECTION_OF_A_RECEIVER]                                    | [PACKAGE] |
| :-----: | :--------- | :-------------------------- | :------------------------------------------------------------ | :-------- |
|  [01]   | TypeScript | `type ReceiptsMessage`      | `QueueReceiver & jobs.QueueReceiver<ReceiptsMessage>`         | `zirbana` |
|  [02]   | Python     | `TypedDict` or `type` alias | `QueueReceiver[ReceiptsMessage]`                              | `zirbana` |
|  [03]   | C#         | `record`, or the plain type | `MessageConnection<QueueReceiverConnection, ReceiptsMessage>` | `Zirbana` |

- `message` takes the JSON Schema keywords `type`, `properties`, `required`, `items`, `enum`, `const`, `anyOf`, `oneOf` and `description` alone
- Each schema has to state one type, so an object needs `properties` and an array `items`
- Nested objects are named after their place, as `ReceiptsMessageLinesItem`. A second type of one name gets a number
- C# reads a value of more than one kind as `JsonElement`, and an `enum` as the type of its values
- Only C# checks a message when it arrives, and only for its required fields
- JavaScript, Rust and browser apps get the connection without a type, and so do C# apps without the package

## [05]-[SQL_QUERIES]

With the `postgres` feature, `Target::render_with_queries` adds a typed function for each SQL statement of a Node or Python app. It takes the statement and its [description](../../databases/postgres/README.md#051-statement_description), which a real PostgreSQL server supplies. The functions work with [Postgres.js and Psycopg](../../../docs/SHAPE.md#03-app_access). Rust and C# apps cannot have queries.
