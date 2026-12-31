# [RESOURCES]

`zirbana-resources` reads connection details from environment variables into Rust records. One error names every variable that is missing or malformed. The crate opens no connection and builds on stable Rust. Without features, it has no dependencies.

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

[`zirbana-fixtures`](../fixtures/README.md) leases a `Resource<T, Request>` for a test. Generated constants have that type for each resource with a server, and `with_request` gives it to one of your own. When the app only sends to a queue or only receives from it, `RECEIPTS.queue()` is the resource whose connection does both, for a test.

After `read`, the error advises to start the program with `zirbana exec`. Outside of a Zirbana project, call `read_from(|name| std::env::var_os(name))`, which leaves this out.

`ORIGIN` reads the process a program runs as from `ZIRBANA_PROCESS` and the release that started it from `ZIRBANA_RELEASE`. Its `replica` is the copy of the process, from `ZIRBANA_REPLICA`, if that is set. Process and release are set in a named environment. During development there is no release, so its `read` fails there.

## [01]-[RECORDS_OF_YOUR_OWN]

State each field once with its type and the end of its variable's name. Fields share the visibility of the record.

```rust
use zirbana_resources::{RelationalDatabase, Resource, Scalar, Secret, Unset, record};

record! {
    pub struct Search {
        database: RelationalDatabase = "DATABASE",
        token: Secret = "TOKEN",
        timeout: Option<Seconds> = "TIMEOUT",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seconds(pub u64);

impl Scalar for Seconds {
    const EXPECTED: &'static str = "a number of seconds";

    fn parse(text: &str) -> Option<Self> { text.parse().ok().map(Self) }
}

const SEARCH: Resource<Search> = Resource::new("shop", "SEARCH");

fn main() -> Result<(), Unset> {
    println!("{:?}", SEARCH.read()?.timeout);
    Ok(())
}
```

`SEARCH` reads `SEARCH_DATABASE_HOST`, `SEARCH_TOKEN` and `SEARCH_TIMEOUT`.

- Text, `bool`, whole numbers of every width, `PathBuf`, `IpAddr` and `SocketAddr` are scalars
- Implement `Scalar` for a type of your own, as for `Seconds`
- `Scalar` reads one variable. When `parse` returns `None`, the error says which text stands in the variable and what `EXPECTED` asks for
- Only a scalar can be an `Option`, as a record has no variable of its own that could be absent
- Types that take more than one variable without being a record implement `Value`
- Implementations of `Value` read each variable under a name of its own, as in `u32::read(source, &format!("{name}_FROM"))?`
- They answer with a `Fault` where the parts do not fit together

Read each credential as `Secret`, which prints as `<hidden>` with `{:?}`. Values of other types appear in logs, and in the error when they are malformed. `Secret` derefs to `str` for a driver, and its memory is not erased.

PostgreSQL URLs are a `DatabaseUrl`, which hides and derefs like a `Secret`. A URL that ends in `sslrootcert=system` trusts the public certificate authorities, and SQLx would open a file of that name. `DatabaseUrl` writes `sslmode=verify-full` instead, which SQLx checks against its own copy of these authorities. Without the parameter libpq looks for a file in the home folder, so add it again for a driver on libpq, such as Diesel.

## [02]-[MESSAGES]

`Channel` is a queue or stream whose messages have a type. The reader of an app returns one wherever the definition declares `message`, and implements `Message` for the generated type.

```rust
use zirbana_resources::{Channel, Message, QueueSender, Resource, Unset};

pub struct Receipt {
    pub order: String,
}

impl Message for Receipt {
    const SCHEMA: &'static str = r#"{"type":"object","properties":{"order":{"type":"string"}},"required":["order"]}"#;
}

const RECEIPTS: Resource<Channel<QueueSender, Receipt>> = Resource::new("shop", "ZIRBANA_RECEIPTS");

fn main() -> Result<(), Unset> {
    println!("{}", RECEIPTS.read()?.name);
    Ok(())
}
```

It derefs to its connection. Send and handle its messages with [`zirbana-jobs`](../../messaging/jobs/README.md#014-message_schemas), which checks each one against `SCHEMA`.

## [03]-[CLIENT_ERRORS]

`zirbana generate` writes a [typed client](../configuration/README.md#072-rust_clients) for each described process an app requests. With the feature `clients`, its errors and events are types of this crate, so a library can handle them for the clients of any app:

```rust
use zirbana_resources::clients::CallError;

pub fn is_temporary<Failure>(error: &CallError<Failure>) -> bool {
    match error {
        CallError::Documented(status, _) => status.is_server_error(),
        CallError::Unexpected { answer, .. } => answer.status.is_server_error() || answer.status == 429,
        CallError::Transport(error) => error.is_timeout() || error.is_connect(),
        CallError::Request(_) => false,
    }
}
```

| [INDEX] | [CASE]       | [MEANING]                                                                         |
| :-----: | :----------- | :-------------------------------------------------------------------------------- |
|  [01]   | `Documented` | Failure that the description names for this operation, with its status            |
|  [02]   | `Unexpected` | Any other answer, with status, headers, body, and `source` when its form is wrong |
|  [03]   | `Request`    | Nothing was sent, as with an empty value in the path                              |
|  [04]   | `Transport`  | Error of `reqwest`, before or during the answer                                   |

Messages leave out the body of an answer. Print the error with `{:?}` to see it.
