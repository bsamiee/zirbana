# [ZIRBANA_DECLARATIONS]

`zirbana-declarations` declares a backend in one Rust file, `backend.rs`: its apps, the databases, queues and buckets they use, and the environments that run them. [Zirbana](https://github.com/bsamiee/zirbana) starts that backend on a laptop and deploys it to Linux machines. The apps themselves can be written in any language, and none of them depends on this crate.

| [INDEX] | [CRATE_FOR_PROGRAMS]             | [USE]                                              |
| :-----: | :------------------------------- | :------------------------------------------------- |
|  [01]   | [`zirbana-resources`][resources] | Typed connections in an app                        |
|  [02]   | [`zirbana-jobs`][jobs]           | Jobs sent in the app's transactions, and handled   |
|  [03]   | [`zirbana-fixtures`][fixtures]   | Services leased for a test                         |
|  [04]   | [`zirbana`][zirbana]             | Reading, checking and changing a finished document |

[resources]: https://github.com/bsamiee/zirbana/blob/main/crates/definition/resources/README.md
[jobs]: https://github.com/bsamiee/zirbana/blob/main/crates/messaging/jobs/README.md
[fixtures]: https://github.com/bsamiee/zirbana/blob/main/crates/definition/fixtures/README.md
[zirbana]: https://github.com/bsamiee/zirbana/blob/main/crates/definition/project/README.md

Install [rustup](https://rustup.rs). The file needs no package around it: the engine runs it with `cargo -Zscript` and the nightly toolchain it was built with, which rustup downloads on the first run. A Cargo from elsewhere has to be a nightly one. Until the crate is public, take it from the [installation bundle](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start). The engine reads this variable and passes the folder to Cargo.

```sh
export ZIRBANA_DEFINITION_CRATE="$bundle/rust"
```

## [01]-[DECLARE]

Put `backend.rs` at the root of the project. Replace `<version>` with the version of your bundle. [`zirbana init`](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#031-initialization) writes one for apps it finds.

```rust
---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = "<version>"
---

use zirbana_declarations::{Backend, Process, app, backend, environment, join, local, machine, postgres, route, rust, setting, ssh};

fn main() -> Backend {
    let db = postgres().structure("./sql").queries("./queries").extensions("pg_trgm");
    let title = setting("Guestbook");
    let api = app("api", rust("./api").bin("api"))
        .resources("db", &db)
        .settings("title", &title)
        .env("DATABASE_URL", db.pool_url())
        .env("LABEL", join!(&title, " on ", db.host(), ":", db.port()))
        .processes("web", Process::new().port(8080));
    let web = machine("web", ssh("203.0.113.7"));

    backend("guestbook")
        .environments(environment("production").machines(&web).routes(route(api.select("web"))))
        .apps(api)
        .local(local())
}
```

Run the commands of the engine in that folder.

```sh
zirbana up
zirbana plan production
```

Functions take what a declaration cannot do without, as `container("search", "busybox:1.37.0")` and `grant(&db, "shop/production")` do. The compiler names an argument you left out. Everything else is a method with the name of its field.

| [INDEX] | [FIELD] | [TAKES]                                                   | [EXAMPLE]                                                         |
| :-----: | :------ | :-------------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | Value   | One value. A later call replaces it                       | `.port(8080)`                                                     |
|  [02]   | List    | One item, an iterator of items, or a tuple of unlike ones | `.extensions(("pg_trgm", Extension::version("vector", "0.8.7")))` |
|  [03]   | Map     | One key and its value. Each call adds an entry            | `.settings("retries", 3)`                                         |
|  [04]   | Record  | Record, whose `new` takes its required fields             | `.sanitized(BackupSchedule::new("1d", "30d"))`                    |
|  [05]   | Choice  | Function of its type per case, or a value that converts   | `.ready(Ready::http("/").within("10s"))`                          |

- Handles come back from functions. Pass them on by reference, or read their outputs, such as `db.pool_url()`
- Outputs with the name of a method end in `_output`, as `port_output` of a container
- Objects of other backends come from `granted`
- `granted::database(address)` is a `Postgres<Granted>`, which has the outputs of `postgres()` and none of its methods
- Queues, buckets and secrets take a name or `Unnamed`. Without one, a secret of a setting reads the entry of its key, and a queue belongs to its app
- `receive` takes a queue with a name alone
- `join!` keeps outputs until the program runs. `format!` takes plain values alone
- `api.select(&db)`, `api.select(&title)` and `api.select("web")` take a part of one app, which another place needs when more than one app holds it
- `json` and `toml` write data as text: `json(tree!({ "hosts": [db.host(), "localhost"], "retries": 3 }))`
- Records such as `Process` also take plain JSON, as in `.keep(json!({ "ready": { "http": "/" } }))`. The engine checks these, not the compiler
- Suppliers have modules of their own, as in `cloudflare::r2("state")`
- Functions of your own can take what ours do: `impl Into<Zone>` for a choice and `impl Into<Input>` for a value of a program
- For a build argument, they take `impl Into<Input<Public>>`
- They return a handle such as `App`, or an `Expression`
- Traits this crate exports stand in its own signatures alone, so your functions need none of them

### [01.1]-[COMMANDS]

Programs that declare a backend and run the engine on it need no second copy of its names. `address()` gives the address that commands, plans and records use, and `document()` the JSON of any handle, record or choice.

```rust
let api = app("api", node("./api")).resources("db", &db);
engine(&["logs", &api.select("web").address()])?;
engine(&["backup", "create", "production", &api.select(&db).address()?])?;
engine(&["state", "move", "--to", &postgres_store(url).document()?.to_string()])?;
```

Apps, machines, instances, containers and a process selected by its name always have an address. Requests have one within an app, so `db.address()` is an error while no app declares `db`. Asking an app for the address of its only process is an error too, once it has a second one.

### [01.2]-[SECRETS]

Types say who can read a value. `db.host()` is an `Expression<Public>`, `db.password()` an `Expression`, and a `join!`, `json` or `setting` is as private as what stands in it. Build arguments end up in an image, so `env` of a source such as `node("./site")` takes public values alone:

```text
error[E0277]: a place for `Public` values cannot hold one that is `Private`
 |
 |     node("./site").env("DATABASE_URL", db.pool_url())
 |                    ---                 ^^^^^^^^^^^^^ this value is `Private`
```

`output(address, field)` counts as private whatever the field, so a build argument takes the output of a handle in its place, such as `granted::process(address).public_url()`.

Give such a value to the build through `secrets` of the source, or to the running program through `env` of the app.

## [02]-[EVALUATION]

`main` returns the backend, and the program writes the document into the folder in its first argument. Without one it prints the document, which any command takes with [`--definition -`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#011-compiled_definitions).

## [03]-[SEVERAL_FILES]

Declare modules with `mod`, as in any program. `mod parts;` reads `parts.rs` beside `backend.rs`. Errors name the file and line of the function call.

## [04]-[CARGO]

- Definitions can depend on other crates. Name them under `[dependencies]` at the top of the file
- Cargo keeps their versions in `.zirbana/Cargo.lock`. Commit that file
- Each definition file is a workspace of its own, also inside another one. It shares no dependencies or profiles with it
- Settings in `.cargo/config.toml` of the folder apply to it
- Cargo builds it for the computer that runs the command, whatever target those settings name
