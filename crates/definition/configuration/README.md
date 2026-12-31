# [ZIRBANA_CONFIGURATION]

`zirbana-configuration` writes a source file through which an app reads its environment variables with types, in TypeScript, JavaScript, Python, C# or Rust. It takes the variables from an `App` of [`zirbana`](../project/README.md) and finds the folder where the compiler or interpreter of the app expects the file.

```rust
#![feature(default_field_values)]

use std::path::Path;

use zirbana::project::Document;
use zirbana_configuration::{Inputs, SourceTree};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let document = Document::decode(&std::fs::read("document.json")?)?;
    let tree = SourceTree { root: Path::new("."), .. };
    let mut files = Vec::new();
    for (app, reader) in tree.locate(&document.apps, |_, _| None).await? {
        let rendered = reader?.render(&document, app, Inputs { .. }).map_err(|refusals| refusals.first().clone())?;
        files.extend(rendered.into_iter().map(|(path, text)| (app.id.name(), path, text)));
    }
    let written = tree.write(&document.apps, files).await.map_err(|refusals| refusals.first().1.clone())?;
    written.files.iter().for_each(|path| println!("{}", path.display()));
    Ok(())
}
```

`zirbana config` prints such a document. With an app `web` that has a database `db`, its code then imports `getDb` from `zirbana/resources.ts`. [App access](../../../docs/design/definition.md#06-app_access) lists the file and folder of each language. The crate needs a nightly Rust toolchain and a Tokio runtime with I/O enabled.

## [01]-[SOURCES]

`locate` returns each app's result in input order. `SourceTree::bound` limits concurrent app discovery and compiler processes. Apps with an existing image or Dockerfile read environment variables directly and have no generated file.

Each project answers for itself, in the form its own tools use:

| [INDEX] | [LANGUAGE]             | [SOURCE]                                                                                 |
| :-----: | :--------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | TypeScript, JavaScript | Compiler of the app, asked which folder its projects would include the file in           |
|  [02]   | Python                 | `pyproject.toml` with the settings of uv, Hatch, Poetry and setuptools, and the lockfile |
|  [03]   | C#                     | MSBuild, evaluated for each target framework, and what NuGet restored for it             |
|  [04]   | Rust                   | `cargo metadata` without dependencies, so it needs no network and writes no `Cargo.lock` |

`ProjectError` names the file at fault: a setting of another form, a project that leaves the generated file out, or a referenced project that cannot be evaluated.

For a C# app with a private project SDK, supply its build secrets through the second argument to `locate`, a function of the app and the ID of a secret. MSBuild receives each as an environment variable of that ID. A missing value affects only the app that requests it.

These programs have to be installed:
- Node 26 or later and TypeScript 7.1 or later, for Node apps with a `tsconfig.json` or `jsconfig.json`
- `dotnet` for C# apps, and `cargo` for Rust apps

`Toolchain::path` replaces `PATH` for them. `compiler_root` names a folder with TypeScript for apps that have none.

## [02]-[WRITING]

`write` compares each file with the digest it recorded, in `.zirbana/generated.json` under `root`:

| [INDEX] | [RECORDED] | [ON_DISK]         | [AN_APP_NEEDS_IT]                           | [NO_APP_NEEDS_IT]         |
| :-----: | :--------- | :---------------- | :------------------------------------------ | :------------------------ |
|  [01]   | Yes        | As it was written | Replaced                                    | Removed                   |
|  [02]   | Yes        | Changed           | Replaced, with the change                   | Stays, in `Written::kept` |
|  [03]   | Yes        | Gone              | Written                                     | Forgotten                 |
|  [04]   | No         | With our heading  | Replaced                                    | Stays                     |
|  [05]   | No         | Anything else     | Refused as `Taken`                          | Stays                     |
|  [06]   | No         | Gone              | Written, unless the folder holds other code | Nothing happens           |

One call returns all its refusals, each with the app it is about, and changes no file while one is left. Nor does a full disk or a missing right. A kill or a failed rename can leave some new and others old, and the next call completes them.

Other files can stand beside the reader, for its [connection types](#031-connection_types) and [messages](#04-messages). They move and go with it. `write` adds a `.gitignore` beside them. Switching between JavaScript and TypeScript in one folder keeps that rule. Delete it to commit the reader. Regeneration preserves that choice.

Git ignores the folder of the record too, except for a `Cargo.lock`, which belongs in the repository. Pass every app of the definition with the files you write now. A recorded file goes when its app disappears, switches to a Dockerfile or existing image, or moves its file elsewhere. Files of the other apps stay.

`Written::removed` lists the files that went. `Written::kept` also lists a folder that stays because it holds other files. The record forgets both. Runs that write in one `root` at once wait for each other.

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

Apps that depend on the SDK of their language get the SDK's connection types, and any other app gets a copy of its own. With the SDK's types, a library takes a connection as a parameter and depends on the SDK alone:

```ts
import type { RelationalDatabase } from 'zirbana/connections';

export const address = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
```

| [INDEX] | [LANGUAGE]             | [SDK]                 | [DEPENDENCY_THAT_COUNTS]                               | [COPY]                         |
| :-----: | :--------------------- | :-------------------- | :----------------------------------------------------- | :----------------------------- |
|  [01]   | TypeScript, JavaScript | `zirbana/connections` | `dependencies` or `peerDependencies`                   | In the reader                  |
|  [02]   | Python                 | `zirbana.connections` | In `pyproject.toml` or `requirements.txt`              | `app_resources/connections.py` |
|  [03]   | Rust                   | `zirbana-resources`   | In `[dependencies]` by its own name, and not optional  | `resources/connections.rs`     |
|  [04]   | C#                     | `Zirbana`             | In each target framework, also by a referenced project | `zirbana/Connections.g.cs`     |

Dependencies for development, for one platform or in an extra do not count, as the app can run without them. For TypeScript and JavaScript, the next `package.json` counts. In Python, a library of the app can bring the SDK too, as `uv.lock`, `poetry.lock`, `pylock.toml` or a pinned `requirements.txt` records it. The nearest of these files counts, and `requirements.txt` only in a folder without a lockfile, as in a [build](../../../docs/design/builds.md#01-sources). [`zirbana-resources`](../resources/README.md) builds on stable Rust. Static apps always have a copy, with public fields alone. Named SQL queries need the driver they are written for.

### [03.2]-[FIXTURES]

Readers of a server app also state what a test can lease from the definition: each resource that has a server, and the app with all its resources and running processes. Each entry has the key of the definition, and what the definition states about the servers of the development computer. A leased queue sends and receives, whichever side the app has, as a test has nobody else for the other one. In Rust and C# that is `resources::RECEIPTS.queue()` and `Resources.Receipts.Queue`. A process answers with its host, port, URL and a public URL. The SDK of each language leases them, and Rust and C# readers have them only with the SDK.

| [INDEX] | [LANGUAGE]                     | [RESOURCE]      | [APP]            | [PROCESS]                   |
| :-----: | :----------------------------- | :-------------- | :--------------- | :-------------------------- |
|  [01]   | TypeScript, JavaScript, Python | `fixtures.db`   | `fixtures.app`   | `fixtures.app.processes`    |
|  [02]   | Rust                           | `resources::DB` | `resources::APP` | `resources::processes::WEB` |
|  [03]   | C#                             | `Resources.Db`  | `Resources.App`  | `Processes.Web`             |

### [03.3]-[JAVASCRIPT_APPS]

JavaScript apps import the TypeScript files by their name, as in `import { getDb } from './zirbana/resources.ts'`. Node removes the types when it loads a file. Some versions and tools need a setting for that:

| [INDEX] | [TOOL]                                | [SETTING]                                                                           |
| :-----: | :------------------------------------ | :---------------------------------------------------------------------------------- |
|  [01]   | Node 22 before 22.18                  | `NODE_OPTIONS=--experimental-strip-types`, or a newer Node                          |
|  [02]   | `checkJs` in `jsconfig.json`          | `"allowImportingTsExtensions": true` in its `compilerOptions`                       |
|  [03]   | Jest with Babel                       | `'@babel/preset-typescript'` in the `presets` of Babel                              |
|  [04]   | Jest with `--experimental-vm-modules` | `transform: {}, extensionsToTreatAsEsm: ['.ts']`                                    |
|  [05]   | Rollup                                | `plugins: [sucrase({ transforms: ['typescript'] })]`, from `@rollup/plugin-sucrase` |
|  [06]   | Rspack                                | `module: { rules: [{ test: /\.ts$/, loader: 'builtin:swc-loader' }] }`              |

`Reader::incomplete_config` names the `jsconfig.json` of an app that lacks row 02, and `zirbana generate` warns about it.

Sites have a reader in plain JavaScript, `zirbana/resources.js`, with its types in `resources.ts` beside it. `files('public')` serves it without a build, and bundlers of a site with a `jsconfig.json` alone need no setting for it.

## [04]-[MESSAGES]

When a queue or stream declares a `message`, a second file beside the reader has its types. It holds no connection and no credential, so a browser module or a library can import it alone.

| [INDEX] | [LANGUAGE] | [FILE]                      | [OBJECT]    | [ONE_OF_OBJECTS]  | [CONNECTION_OF_A_RECEIVER]                 |
| :-----: | :--------- | :-------------------------- | :---------- | :---------------- | :----------------------------------------- |
|  [01]   | TypeScript | `zirbana/messages.ts`       | `interface` | Union             | `QueueReceiver<ReceiptsMessage>`           |
|  [02]   | Python     | `app_resources/messages.py` | `TypedDict` | Union             | `QueueReceiver[ReceiptsMessage]`           |
|  [03]   | C#         | `zirbana/Messages.g.cs`     | `record`    | Abstract `record` | `QueueReceiverConnection<ReceiptsMessage>` |
|  [04]   | Rust       | `resources/messages.rs`     | `struct`    | Tagged `enum`     | `Channel<QueueReceiver, ReceiptsMessage>`  |

Such a connection also holds the JSON Schema of its messages, and the SDK checks what the app sends and receives against it. In C# and Rust that takes the [SDK's types](#031-connection_types).

### [04.1]-[SCHEMA]

Pass the schema that your own tool writes, unchanged: `schemars::schema_for!`, `model_json_schema()` of Pydantic, `z.toJSONSchema()` or `JsonSchemaExporter`. Readers carry that document as it is, so every constraint in it holds when a message is sent and received.

Types come from the keywords that say what a value is:
- `type`, also as a list, with `enum`, `const`, `anyOf` and `oneOf`. `null` among them makes the type nullable
- `properties`, `required`, `additionalProperties`, `unevaluatedProperties`, `patternProperties` and `propertyNames`
- `items` and `prefixItems`. A list of fixed length has a type per place
- `minimum` and `maximum` of an integer, or its `format` such as `uint32`, which select its width
- `minItems`, which gives TypeScript a type for lists that have at least one item
- `allOf`, and keywords beside `anyOf` or `$ref`. Their objects become one type
- `$ref` to any place in the schema, such as `#/$defs/Line` or `#/properties/parent`. The schema can refer to itself inside an object or array

Where these keywords leave the type open, it is any JSON value. Constraints such as `pattern` never change it, and neither does the `format` of text, which refuses nothing. `description`, `default` and `deprecated` go into the documentation of a field. A field with a `default` stays optional, as a payload can lack it.

`JsonSchemaExporter` lets the message itself be `null` unless you pass `TreatNullObliviousAsNonNullable = true`.

Definitions refuse a schema of another draft, one that is no valid Draft 2020-12, a `$ref` out of the document, and one that refers to itself with no object or array in between. Each refusal names the place in the schema.

### [04.2]-[TYPES]

Types are named after the queue, or else the key of the resource, with `Message` at the end. Keys of one named queue share it. Types inside it add their place, as in `ReceiptsMessageLinesItem`, or their name under `$defs`, as in `ReceiptsMessageLine`. A schema that is only a `$ref` is the type it refers to. An object under the key that its holder is named after gets `Fields`, as in `EventsMessageMailFields`. A second type of one name gets a number.

| [INDEX] | [KEYWORD]                          | [TYPESCRIPT]       | [PYTHON]       | [CSHARP]            | [RUST]              |
| :-----: | :--------------------------------- | :----------------- | :------------- | :------------------ | :------------------ |
|  [01]   | `integer`                          | `number \| bigint` | `int`          | `long`              | `i64`               |
|  [02]   | `integer` within 2^53              | `number`           | `int`          | `long`              | `i64`               |
|  [03]   | `integer` within 32 bits           | `number`           | `int`          | `int`               | `u8` to `i32`       |
|  [04]   | `integer` from 0 without a maximum | `number \| bigint` | `int`          | `ulong`             | `u64`               |
|  [05]   | `prefixItems` of fixed length      | `readonly [A, B]`  | `list[A \| B]` | Record with `Item1` | `(A, B)`            |
|  [06]   | None that says what it is          | Union of all JSON  | `object`       | `JsonElement`       | `serde_json::Value` |

Types of a queue that the app sends to are strict. When it only receives, unknown fields pass, and an unknown word is a case of its own: `Unrecognized` in C# and Rust, any other text in TypeScript and Python. A `const` or an `enum` of a single word stays a constant.

- Constants that `anyOf` or `oneOf` lists are one enumeration, each with its `description`
- Maps whose `propertyNames` are an `enum` have that enumeration as the type of their keys
- Whole numbers beyond 2^53 arrive in TypeScript as `bigint`
- Python apps with a message need Python 3.15, as its types state other fields through `closed` and `extra_items`
- C# has other fields in `Others`, and in `MessagesJson` the contracts for trimmed apps and Native AOT
- Rust apps need `serde` with its feature `derive`, and have other fields in `others`
- Rust apps need `serde_json` too where a message holds any JSON or a union is read by its content

### [04.3]-[UNIONS]

Reading a payload takes the first of these that tells every alternative of an `anyOf` or `oneOf` from the others:
1. Field with constants of its own in each, as `{ "type": { "const": "paid" } }`, that is required or named by a `discriminator`
2. Field that no other alternative has, such as the name of a variant that `schemars` writes around its content
3. JSON type, as with text or a number
4. Required field whose JSON type differs in each, such as an `id` that is a number or text

Constants that are numbers or booleans tell cases apart as well.

`{ "type": { "const": "paid" } }` gives `EventsMessagePaid`, a case of `EventsMessage`. TypeScript and Python have unions of the types themselves.

| [INDEX] | [ALTERNATIVES]                     | [CSHARP]                                        | [RUST]                                          |
| :-----: | :--------------------------------- | :---------------------------------------------- | :---------------------------------------------- |
|  [01]   | Objects this union alone uses      | Records that derive from the one of the union   | `Paid(EventsMessagePaid)`, without its constant |
|  [02]   | Definitions used elsewhere too     | `EventsMessage.Paid(EventsMessagePaid Value)`   | `Paid(EventsMessagePaid)`, with its constant    |
|  [03]   | Words and objects around a variant | `EventsMessage.Word`, `EventsMessageMail`       | `None`, `Mail(…)`, the default of `serde`       |
|  [04]   | Text, numbers, lists               | `EventsMessage.String(string Value)`            | `String(String)`                                |
|  [05]   | Unknown constant, when received    | `EventsMessage.Unrecognized(JsonElement Value)` | `Unrecognized(serde_json::Value)`               |
|  [06]   | Alternatives nothing tells apart   | Case that fits first                            | Case that fits first                            |

Unknown cases keep their whole content, so a worker can store them or pass them on. TypeScript and Python cannot type one without losing the check for the known cases. Give a `switch` or `match` a last branch there.

## [05]-[SQL_QUERIES]

Give `Reader::render` the SQL statements of a server app in `Inputs::queries`, each with its [description](../../databases/postgres/README.md#061-statement_description) from PostgreSQL. It then also writes a file with a typed function for each, grouped by resource. The functions are for [Postgres.js, Psycopg, Npgsql or `sqlx`](../../../docs/design/postgresql.md#07-named_queries). It returns every `QueryError` of the statements together: repeated columns, names that become one, types `sqlx` cannot read with the features of the app, and an app without `sqlx`.

## [06]-[LANGUAGES]

`Reader` is where a file goes and in which `Language`. What it contains is computed once from the definition: resources, settings, processes, messages and queries, with what a test can lease of them. Each language has one `Writer` that states its file names and turns this description into text. Queries go through one `Driver` per language, which says how a PostgreSQL type is sent and read.

- New kinds of resources are an `Interface` of the [project model](../project/README.md). All languages write their connection from there
- New kinds of generated files are a case of `Content`. One rule covers place, record and removal of all kinds
- Each writer has to answer for a new case before the crate compiles
- Code that is equal for all apps stands in whole files, such as `typescript/reading.js`. Writers copy them unchanged and add what differs
- `Language::library` writes the connection types that the SDK of a language ships
- `Language::client_types` writes those of typed clients where they stand apart

## [07]-[DESCRIPTIONS]

`SourceTree::interfaces` reads what the processes of an app answer, from the `api` they declare. Each `Interface` has a digest that changes with the description, and its `Calls` over OpenAPI or gRPC. `refresh_interfaces` runs the declared `print` commands and returns each document whose content changed. It takes the `Variables` of a process from you, with the names of those you cannot supply, for the message of a command that fails.

Programs that keep their files elsewhere call the modules below:
- `openapi::Documents` reads a document and the files it refers to through a function you supply
- `openapi::Description` holds the operations of a document with parameters, body, results and failures
- Each operation names its schemas by `Reference`, in `requests` or `answers`
- `protobuf::Protos` compiles `.proto` files. `calls` states how to call the official generator of a language, with its input
- `protobuf::Plugin::files` reads what a plugin answers, and `Protos::modules` generates Rust itself

`Description::omissions` lists what the operations leave out. Each `Omission` has its file and JSON pointer, a typed `Reason`, and the operation that is missing because of it.

```rust
use std::io;
use std::path::Path;

use zirbana_configuration::openapi::{Description, DocumentError, Documents};

fn describe(folder: &Path) -> Result<Description, Box<dyn std::error::Error>> {
    let read = |path: &Path| match std::fs::read(folder.join(path)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some).map_err(|_| DocumentError::Absent { file: path.to_owned() }),
    };
    let description = Description::from(&Documents::read(Path::new("openapi.json"), read)?);
    description.omissions.iter().for_each(|omission| eprintln!("{omission}"));
    Ok(description)
}
```

### [07.1]-[CLIENTS]

Give `Reader::render` the interfaces in `Inputs::interfaces`, each with the address of its process. It writes a [typed client](../../../docs/design/definition.md#063-typed_clients) for each process that the app requests. gRPC also takes `Inputs::stubs`, which `SourceTree::stubs` gets from the generators of the apps. Its last argument answers with a build secret of a C# app, as in `locate`, for a private feed of packages.

```rust
use zirbana::app::App;
use zirbana::project::Document;
use zirbana_configuration::{Inputs, InterfaceError, Reader, SourceTree};

async fn write(tree: &SourceTree<'_>, document: &Document, app: &App, reader: &Reader) -> Result<(), Box<dyn std::error::Error>> {
    let read = tree.interfaces(&document.apps).await.into_iter();
    let interfaces = read.map(|(process, interface)| Ok((process, interface?))).collect::<Result<Vec<_>, InterfaceError>>()?;
    let generated = tree.stubs(&[(app, reader)], &interfaces, |_, _| None).await.into_iter();
    let stubs = generated.map(|(_, process, files)| files.map(|files| (process, files))).collect::<Result<Vec<_>, _>>()?;
    let files = reader.render(document, app, Inputs { interfaces: &interfaces, stubs: &stubs, .. }).map_err(|refusals| refusals.first().clone())?;
    let written = tree.write(&document.apps, files.into_iter().map(|(path, text)| (app.id.name(), path, text))).await;
    written.map(drop).map_err(|refusals| refusals.first().1.clone().into())
}
```

`Reader::features` holds what a client may use: the packages of the app, and `allowImportingTsExtensions` when files may import each other with `.ts`, as in every JavaScript app. `locate` fills it. `RenderError::MissingDependency` names a package that is not there.

What all clients of an app share stands once, in `zirbana/clients.ts`, `app_resources/clients/_http.py`, `zirbana/Clients.g.cs` or `resources/clients/http.rs`, also with the SDK, so that it fits the clients beside it. The options of a call, an event and a failure are types of the SDK where the app has it. A library can take them as parameters then.

### [07.2]-[RUST_CLIENTS]

`resources/clients/orders.rs` holds the client of the request `orders`, with its types. Each operation is one method:

```rust
use crate::resources::clients::CallError;
use crate::resources::clients::orders::{Client, GetOrder, GetOrderError};

pub async fn note(orders: &Client, id: i64, tags: &[String]) -> Result<Option<String>, CallError<GetOrderError>> {
    match orders.get_order(id, GetOrder { tag: tags, ..GetOrder::default() }).await {
        Err(CallError::Documented(_, GetOrderError::NotFound(_))) => Ok(None),
        answer => answer.map(|order| order.note),
    }
}
```

| [INDEX] | [DESCRIPTION]                  | [RUST]                                                               |
| :-----: | :----------------------------- | :------------------------------------------------------------------- |
|  [01]   | Value in the path, body        | Argument, as `Option` when the body can be absent                    |
|  [02]   | Other parameters               | `GetOrder<'_>`, with `Default` when none is required                 |
|  [03]   | Optional list                  | Slice, which is not sent when empty                                  |
|  [04]   | Form with files                | `AddPhotosForm<'_>`, whose files are `reqwest::multipart::Part`      |
|  [05]   | URL-encoded form               | `SignInForm<'_>`, with bytes for a binary field                      |
|  [06]   | One successful answer          | Type of its content, `()` without one, `reqwest::Response` for bytes |
|  [07]   | More successful answers        | `CreateOrderAnswer`, with a case per status                          |
|  [08]   | Documented failure             | `CallError::Documented(status, failure)`, a case per status          |
|  [09]   | Any other answer               | `CallError::Unexpected`, with status, headers and body               |
|  [10]   | JSON Lines, server-sent events | `Items`, a `futures_core::Stream` with a `next` of its own           |
|  [11]   | Events with names              | `WatchOrdersEvent`, with `Unrecognized` for all other names          |

Answers without content are cases without a value. When the description also has events without a name, all other names arrive as `Message`, with their type.

Name each file with `Part::file_name`, as many servers read a part without a name as text. Its type is the one the description states, or that of the `Part`.

- `Client::new` builds a `reqwest::Client` that follows no redirect. When the process has an `authority`, it trusts that one alone
- Files of an `authority` that cannot be read are an `io::Error` with their name
- With its feature `system-proxy`, one of its defaults, `reqwest` calls through the proxy that the environment names
- `Client::with_http` takes your `reqwest::Client`, to share its connections and time limits. Give it the `authority` yourself
- `with_headers` returns a client that adds headers to each call, such as the `Authorization` of one user
- Headers you state there replace those the client sets, `Accept` and `Content-Type` included
- Default headers of your `reqwest::Client` add to those of a call and replace none
- Matches over `CallError` and the failures of an operation need no wildcard, so a new status in the description is a type error in the caller
- Text is read as UTF-8. Any other encoding is `CallError::Unexpected`, with the bytes
- `Items` goes on after an item in another form. It ends with the answer, or after `CallError::Transport`
- `serde_json` writes a number that is not finite as `null`, so such a parameter is not sent
- Dropping a call or a stream cancels it. Its future is `Send`, for `tokio::spawn`

Each operation the client lacks stands in the documentation of `Client`, with the reason. Records whose fields can all be absent have a `Default`.

In a test that [leases the app](../fixtures/README.md#04-running_app), its variables have the address of each process it calls:

```rust
let orders = Client::new(&resources::ORDERS.read_from(|name| shop.variables().get(name))?)?;
```

For gRPC, the messages and the client of `tonic` stand in modules named after their package:

```rust
use crate::resources::STOCK;
use crate::resources::clients::grpc::endpoint;
use crate::resources::clients::stock::stock::v1::{Item, stock_client::StockClient};

pub async fn count(id: String) -> Result<i64, Box<dyn std::error::Error>> {
    let mut stock = StockClient::new(endpoint(&STOCK.read()?)?.connect_lazy());
    Ok(stock.get(Item { id, count: 0 }).await?.into_inner().count)
}
```

Clients need these dependencies under their own names, and not optional. Another release than the one stated here counts as absent, as the generated code would not compile with it.

| [INDEX] | [CLIENT]             | [DEPENDENCY]                              | [FEATURE]                                            |
| :-----: | :------------------- | :---------------------------------------- | :--------------------------------------------------- |
|  [01]   | OpenAPI              | `reqwest` 0.13                            | `rustls`, `native-tls` or the defaults               |
|  [02]   | OpenAPI              | `serde`, `serde_json`                     | `derive` of `serde`                                  |
|  [03]   | OpenAPI with uploads | `reqwest` 0.13                            | `multipart`                                          |
|  [04]   | OpenAPI with streams | `futures-core`                            | None                                                 |
|  [05]   | OpenAPI with the SDK | `zirbana-resources`                       | `clients`                                            |
|  [06]   | Every gRPC client    | `tonic` 0.14                              | `channel`, `codegen`, and `tls-ring` or `tls-aws-lc` |
|  [07]   | Every gRPC client    | `tonic` 0.14                              | `tls-native-roots` or `tls-webpki-roots`             |
|  [08]   | Every gRPC client    | `prost` 0.14, `tonic-prost` 0.14          | `derive` of `prost`                                  |
|  [09]   | Every gRPC client    | `prost-types` 0.14, for `google.protobuf` | None                                                 |

`endpoint` uses TLS where the process does. It trusts the `authority`, or else the roots of `tonic`. Without the feature in row 07 it would trust nobody there.

Clients compile on stable Rust, also when the app denies lints that are off by default.

### [07.3]-[PYTHON_CLIENTS]

`app_resources/clients/orders.py` holds the clients of the request `orders`, with its types. `OrdersClient` blocks and `AsyncOrdersClient` is awaited. Both have a method for each operation, with the same arguments, and every argument is passed by name:

```python
from io import BytesIO
from shop.app_resources.clients import File
from shop.app_resources.clients.orders import CreateOrderAccepted, CreateOrderCreated, OrdersClient

with OrdersClient(headers={"Authorization": "Bearer amber"}) as orders:
    match orders.create_order(body={"state": "open"}):
        case CreateOrderCreated(body=order):
            orders.add_photos(id=str(order["id"]), body={"files": [File(BytesIO(b"..."), "front.png")]})
        case CreateOrderAccepted(body=job):
            print(job["job"])
```

| [INDEX] | [DESCRIPTION]                  | [PYTHON]                                                                      |
| :-----: | :----------------------------- | :---------------------------------------------------------------------------- |
|  [01]   | Parameter, body                | Keyword, `None` by default when it can be absent                              |
|  [02]   | Absent body that can be `null` | Keyword you leave out, as `None` sends `null`                                 |
|  [03]   | Form                           | `TypedDict` such as `AddPhotosForm`, whose files are `File`                   |
|  [04]   | Bytes to send                  | `bytes`, a file opened for reading them, or an iterable of pieces             |
|  [05]   | One successful answer          | Its content, `None` without one                                               |
|  [06]   | More successful answers        | Class for each status, such as `CreateOrderCreated`, with `status` and `body` |
|  [07]   | Documented failure             | Exception for operation and status, such as `GetOrderNotFoundError`           |
|  [08]   | Any other answer               | `UndocumentedAnswerError`, with status, headers and the bytes of the body     |
|  [09]   | JSON Lines, server-sent events | Generator, asynchronous for `AsyncOrdersClient`                               |
|  [10]   | Events with names              | Class for each name, `UnrecognizedEvent` for all others                       |
|  [11]   | Line or event in another form  | `UndocumentedAnswerError` at the end of the stream, with that line or event   |
|  [12]   | Deprecated operation           | Method under `warnings.deprecated`, which type checkers and a warning report  |

`AnswerError` is the base of all these exceptions. Lost connections and expired limits are the exceptions of `httpx2`. An app that depends on the SDK imports the shared types from `zirbana.clients`, where a library finds them too. Answers are decoded and not compared with their types, so a process that breaks its description shows in the code that reads the value.

- `with_options` returns a client that shares the connections, for calls with other headers or another `timeout`
- Headers of `with_options` replace those of the same name
- `http=` takes your `httpx2` client, with its transport, login and limits. It decides whom to trust, and stays open when this one closes
- Without `http=`, a call waits as long as the process takes, and any number of streams can be open. A proxy that the environment names is used
- Streams send their request with the first step, so a failure is raised there and not by the call
- Wrap a stream in `contextlib.closing` or `aclosing` when you may leave it early. Without that, `async for` closes the connection soon after
- `AsyncOrdersClient` reads files in the event loop
- Path arguments that are empty, `.` or `..` raise `ValueError`, as they lead to another path
- Operations named like a member of the client, a built-in type, `clients` or `deprecated` get an underscore, as in `list_`
- Apps need `httpx2` among their dependencies, and Python 3.13, or 3.15 where a type states other fields

Methods are plain functions, so a test or a function that needs one operation can take any object that has it:

```python
from typing import Protocol
from unittest.mock import create_autospec
from shop.app_resources.clients.orders import AsyncOrdersClient, Order


class OrderReader(Protocol):
    async def get_order(self, *, id: int) -> Order: ...


async def is_paid(orders: OrderReader, order: int) -> bool:
    return (await orders.get_order(id=order))["state"] == "paid"


async def test_an_open_order_is_unpaid() -> None:
    orders = create_autospec(AsyncOrdersClient, instance=True)
    orders.get_order.return_value = {"id": 7, "state": "open"}
    assert not await is_paid(orders, 7)
```

For gRPC, `app_resources/clients/stock/` holds what the generators of [Connect](https://github.com/connectrpc/connect-py) write. `StockClient` is awaited and `StockClientSync` blocks, as Connect names them, and both take the leased process of a test:

```python
from shop.app_resources.clients.stock import StockClientSync
from shop.app_resources.clients.stock.stock.v1.item_pb import Item

with StockClientSync() as stock:
    print(stock.get(Item(id="pen")).count)
```

Apps need `connectrpc`, and `protoc-gen-py` with `protoc-gen-connectrpc` in their `.venv` or on the search path. Both clients take the options of Connect, such as `timeout_ms`, `interceptors` and `codec`. Requests go out uncompressed unless you pass `send_compression`, as a server refuses a compression it does not know. With `http_client`, your client of `pyqwest` decides about TLS, limits and redirects, and needs HTTP/2. Without it, there is no limit and a redirect is a failure. Services of one name in different packages are told apart by the package, as in `StockV1StockClient`. With setuptools, let `tool.setuptools.packages.find` collect the packages, as each folder of `.proto` files is one.

### [07.4]-[TYPESCRIPT_CLIENTS]

`zirbana/clients/orders.ts` holds the client of the request `orders`, with its types. Each operation is a function of one input and the options of the call.

```ts
import { isOrdersFailure, ordersClient } from './zirbana/clients/orders.ts';

const orders = ordersClient();

export const note = async (id: bigint, signal: AbortSignal): Promise<string | undefined> => {
    try {
        return (await orders.getOrder({ id }, { signal })).note ?? undefined;
    } catch (error) {
        if (isOrdersFailure(error) && error.operation === 'getOrder' && error.status === 404) return undefined;
        throw error;
    }
};
```

| [INDEX] | [DESCRIPTION]           | [TYPESCRIPT]                                                                         |
| :-----: | :---------------------- | :----------------------------------------------------------------------------------- |
|  [01]   | Parameter, body         | Field of the input. The body is `body`                                               |
|  [02]   | Form                    | Record such as `AddPhotosBody`, whose files are `File`, `Blob` or `Uint8Array`       |
|  [03]   | One successful answer   | Promise of its content, `void` without one, `Uint8Array` for bytes                   |
|  [04]   | More successful answers | `Answer<201, Order>` or `Answer<202, Job>`, told apart by `status`                   |
|  [05]   | Documented failure      | Error that `isOrdersFailure` recognizes. `operation` and `status` decide its `body`  |
|  [06]   | `5XX`, `default`        | `StatusCode<5>` or the like, without each status that has an answer of its own       |
|  [07]   | Any other answer        | Error that `isFailure` of `zirbana/clients.ts` recognizes, whose `body` is `unknown` |
|  [08]   | JSON Lines              | `AsyncIterable` of its lines                                                         |
|  [09]   | Server-sent events      | `AsyncIterable` of `ServerSentEvent<'changed', Order>`, told apart by `event`        |
|  [10]   | Events of other names   | `UnrecognizedEvent`, with their `name` in place of `event`                           |

- `ordersClient(connection, options)` takes the process that a test leased
- `options` hold the `signal` and `headers` of all calls, such as the `authorization` of one user
- Headers of a call replace those of the client, and both replace what the client sets itself, `accept` and `content-type` included
- Aborted calls and streams fail with the reason of their signal. State a deadline as `AbortSignal.timeout(5_000)`
- Each loop over a stream makes a call of its own, and leaving the loop closes its connection
- `openAsBlob` of `node:fs` sends a file that is read while it is sent
- Lost connections and streams that break are an `Error` with the operation in its message and the reason as its `cause`
- Path arguments that are empty, `.` or `..`, and numbers that are not finite, raise a `RangeError` before anything is sent
- Every `authority` is read when the client is made, and trusted for its `https:` address alone

For gRPC, `zirbana/clients/stock.ts` has the [Connect](https://connectrpc.com/docs/node/using-clients) client of each service. Its second argument takes the options of Connect's gRPC transport, apart from `baseUrl`:

```ts
import { stockClient } from './zirbana/clients/stock.ts';

const { count } = await stockClient().get({ id: 'pen' });
```

Apps need `@connectrpc/connect`, `@connectrpc/connect-node` and `@bufbuild/protobuf` among their dependencies, and `@bufbuild/protoc-gen-es` for development. The generator comes from `node_modules/.bin`, else from the search path.
