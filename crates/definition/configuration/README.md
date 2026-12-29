# [ZIRBANA_CONFIGURATION]

`zirbana-configuration` writes a source file through which an app reads its environment variables with types, in TypeScript, JavaScript, Python, C# or Rust. It takes the variables from an `App` of [`zirbana`](../project/README.md) and finds the folder where the compiler or interpreter of the app expects the file.

```rust
#![feature(default_field_values)]

use std::path::Path;

use zirbana::project::Document;
use zirbana_configuration::SourceTree;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let document = Document::decode(&std::fs::read("document.json")?)?;
    let tree = SourceTree { root: Path::new("."), .. };
    let mut files = Vec::new();
    for (app, reader) in tree.locate(&document.apps, |_, _| None).await? {
        files.extend(reader?.render(&document, app).into_iter().map(|(path, text)| (app.id.name(), path, text)));
    }
    let written = tree.write(&document.apps, files).await.map_err(|(_, error)| error)?;
    written.files.iter().for_each(|path| println!("{}", path.display()));
    Ok(())
}
```

`zirbana config` prints such a document. With an app `web` that has a database `db`, its code then imports `getDb` from `zirbana/resources.ts`. [App access](../../../docs/design/definition.md#06-app_access) lists the file and folder of each language. The crate needs a nightly Rust toolchain and a Tokio runtime with I/O enabled.

## [01]-[SOURCES]

`locate` returns each app's result in input order. `SourceTree::bound` limits concurrent app discovery and compiler processes. Apps with an existing image or Dockerfile read environment variables directly and have no generated file.

Python discovery reads Hatch wheel and build packages, explicit Poetry package paths and uv module names and roots before searching for package folders.

For a C# app with a private project SDK, supply its build secrets through the second argument to `locate`, a function of the app and the ID of a secret. MSBuild receives each as an environment variable of that ID. A missing value affects only the app that requests it.

These programs have to be installed:
- Node 26 and TypeScript 7.1 or later, for Node apps with a `tsconfig.json` or `jsconfig.json`
- `dotnet` for C# apps, and `cargo` for Rust apps

`Toolchain::path` replaces `PATH` for them. `compiler_root` names a folder with TypeScript for apps that have none.

## [02]-[WRITING]

`write` replaces a file it wrote before, with any change somebody made in it. In a folder that holds other code of the app, it returns `Taken`. A refusal, a full disk or a missing right changes no file. A kill or a failed rename can leave some new and others old, and the next call completes them.

Other files can stand beside the reader, for its [connection types](#031-connection_types) and [messages](#04-messages). They move and go with it. `write` adds a `.gitignore` beside them. Switching between JavaScript and TypeScript in one folder keeps that rule. Delete it to commit the reader. Regeneration preserves that choice.

`write` records each file's path and digest in `.zirbana/generated.json` under `root`. Git ignores that folder too, except for a `Cargo.lock`, which belongs in the repository. Pass every app of the definition with the files you write now. A recorded file goes when its app disappears, switches to a Dockerfile or existing image, or moves its file elsewhere. Files of the other apps stay.

`Written::removed` lists the files that went. `Written::kept` lists a file whose text somebody changed, and a folder that holds other files. They stay, and the record forgets them. Runs that write in one `root` at once wait for each other.

## [03]-[GENERATED_CODE]

| [INDEX] | [LANGUAGE]             | [ONE_RESOURCE]         | [ALL]                         |
| :-----: | :--------------------- | :--------------------- | :---------------------------- |
|  [01]   | TypeScript, JavaScript | `getDb()`              | `resources()`                 |
|  [02]   | Python                 | `get_db()`             | `resources()`                 |
|  [03]   | Rust                   | `resources::DB.read()` | `resources::RESOURCES.read()` |
|  [04]   | C#                     | `Resources.Db.Read()`  | `Resources.Load()`            |

Importing the file reads nothing. Each call reads the variables of that moment, and its error names all that are missing or malformed. Read all of them at the start of a process that must not run with a part. Rust apps declare `mod resources;` in the root file of their target. In .NET, only C# projects receive generated source. F# and Visual Basic apps can use the [.NET SDK](../../../sdks/dotnet/Zirbana/README.md) directly.

Declare each credential as a secret. Records and errors show the value of any other setting, and can end in a log.

C# files declare everything in a namespace of their own, so no name of the project conflicts with theirs. The app `shop` states `using Zirbana.ShopApp;`.

`authority` is the file of the certificate authority to trust a database, cache or bucket by. It is `null` or `None` without TLS, and when the system trusts the certificate.

### [03.1]-[CONNECTION_TYPES]

An app that depends on the SDK of its language gets the SDK's connection types, and any other app gets a copy of its own. With the SDK's types, a library takes a connection as a parameter and depends on the SDK alone:

```ts
import type { RelationalDatabase } from 'zirbana/connections';

export const address = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
```

| [INDEX] | [LANGUAGE]             | [SDK]                 | [DEPENDENCY_THAT_COUNTS]                                        | [COPY]                         |
| :-----: | :--------------------- | :-------------------- | :-------------------------------------------------------------- | :----------------------------- |
|  [01]   | TypeScript, JavaScript | `zirbana/connections` | `dependencies` or `peerDependencies` in the next `package.json` | In the reader                  |
|  [02]   | Python                 | `zirbana.connections` | In `pyproject.toml`, or `requirements.txt` where it lists none  | `app_resources/connections.py` |
|  [03]   | Rust                   | `zirbana-resources`   | Under `[dependencies]` by its own name, and not optional        | In the reader                  |
|  [04]   | C#                     | `Zirbana`             | In every target framework, also through a referenced project    | `zirbana/Connections.g.cs`     |

A dependency for development, for one platform or in an extra does not count, as the app can run without it. In Python, a library of the app can bring the SDK too, as `uv.lock` or `poetry.lock` records it. [`zirbana-resources`](../resources/README.md) builds on stable Rust. Static apps always have a copy, with public fields alone. Named SQL queries need the driver they are written for.

### [03.2]-[FIXTURES]

Readers of a server app also state what a test can lease from the definition: each resource that has a server, and the app with all its resources and running processes. Each entry has the key of the definition, and what the definition states about the servers of the development computer. A leased queue sends and receives, whichever side the app has, as a test has nobody else for the other one. In Rust and C# that is `resources::RECEIPTS.queue()` and `Resources.Receipts.Queue`. A process answers with its host, port, URL and a public URL. The SDK of each language leases them, and Rust and C# readers have them only with the SDK.

| [INDEX] | [LANGUAGE]                     | [RESOURCE]      | [APP]            | [PROCESS]                   |
| :-----: | :----------------------------- | :-------------- | :--------------- | :-------------------------- |
|  [01]   | TypeScript, JavaScript, Python | `fixtures.db`   | `fixtures.app`   | `fixtures.app.processes`    |
|  [02]   | Rust                           | `resources::DB` | `resources::APP` | `resources::processes::WEB` |
|  [03]   | C#                             | `Resources.Db`  | `Resources.App`  | `Processes.Web`             |

## [04]-[MESSAGES]

When a queue or stream declares a `message`, a second file beside the reader has its types. It holds no connection and no credential, so a browser module or a library can import it alone.

| [INDEX] | [LANGUAGE] | [FILE]                      | [OBJECT]    | [ONE_OF_OBJECTS]           | [CONNECTION_OF_A_RECEIVER]                 |
| :-----: | :--------- | :-------------------------- | :---------- | :------------------------- | :----------------------------------------- |
|  [01]   | TypeScript | `zirbana/messages.ts`       | `interface` | Union                      | `QueueReceiver<ReceiptsMessage>`           |
|  [02]   | JavaScript | `zirbana/messages.d.ts`     | `interface` | Union                      | `QueueReceiver<ReceiptsMessage>`           |
|  [03]   | Python     | `app_resources/messages.py` | `TypedDict` | Union                      | `QueueReceiver[ReceiptsMessage]`           |
|  [04]   | C#         | `zirbana/Messages.g.cs`     | `record`    | `[JsonPolymorphic]` record | `QueueReceiverConnection<ReceiptsMessage>` |
|  [05]   | Rust       | `resources/messages.rs`     | `struct`    | Tagged `enum`              | `Channel<QueueReceiver, ReceiptsMessage>`  |

Such a connection also holds the JSON Schema of its messages, and the SDK checks what the app sends and receives against it. In C# and Rust that takes the [SDK's types](#031-connection_types), and so does the type of the messages in JavaScript.

### [04.1]-[SCHEMA]

- `type`, `enum`, `const`, `anyOf` and `oneOf` describe values, `items` those of an array
- `properties`, `required` and `additionalProperties` describe objects
- `$defs`, `$ref` and `description` complete the JSON Schema keywords that `message` takes
- Each schema has to state one type, so an object needs `properties` or `additionalProperties`, and an array `items`
- `$ref` points to `#/$defs/<name>` or to `#`, the message itself. A schema can refer to itself inside an object or array
- Fields that `properties` does not name pass and have no type. `additionalProperties` gives them one, or refuses them with `false`
- `anyOf` and `oneOf` give the same types. The check of a message refuses a value that fits more than one schema of a `oneOf`

### [04.2]-[TYPES]

Types are named after the queue, or else the key of the resource, with `Message` at the end. Keys of one named queue share it. Types inside it add their place, as in `ReceiptsMessageLinesItem`, or their name under `$defs`, as in `ReceiptsMessageLine`. A second type of one name gets a number.

Objects of one `anyOf` or `oneOf` are told apart by a required field with a constant text of its own in each. `{ "type": { "const": "paid" } }` gives `EventsMessagePaid`, a case of `EventsMessage`. In C# and Rust that field is the tag of the case, and its record leaves it out. A definition that the schema also uses elsewhere keeps the field, and then the union has no tag.

- Constants that `anyOf` or `oneOf` lists are one enumeration, each with its `description`
- TypeScript has `number | bigint` for `integer`, as a whole number beyond 2^53 arrives as `bigint`. Declare a field that can hold one as `integer`
- Python apps with a message need Python 3.15, as its types state other fields through `closed` and `extra_items`
- C# has other fields in `Others`, and `JsonElement` for a union without a tag whose values differ in kind
- `MessagesJson` in C# has the contracts for trimmed apps and Native AOT. Other options need `AllowOutOfOrderMetadataProperties` to read a tag
- Rust apps need `serde` with its feature `derive`, and discovery refuses an app without it. Other fields are in `others`
- Unions without a tag in Rust try narrow types first: words before text, integers before numbers, and records by their required fields

## [05]-[SQL_QUERIES]

With the `postgres` feature, `Reader::render_with_queries` also writes a file with a typed function for each SQL statement of a server app, grouped by resource. Pass each statement with its [description](../../databases/postgres/README.md#061-statement_description) from PostgreSQL. The functions are for [Postgres.js, Psycopg, Npgsql or `sqlx`](../../../docs/design/postgresql.md#07-named_queries). It returns every `QueryError` of the statements together: repeated columns, names that become one, types `sqlx` cannot read with the features of the app, and an app without `sqlx`.
