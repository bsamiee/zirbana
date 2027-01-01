# [VALKEY]

`zirbana-valkey` gives each app a login of its own on a Valkey or Redis server, which reaches the keys and channels under one prefix and nothing else. It changes passwords without a failed login, copies the data of a live server and reads its statistics. It can also run the server in Docker and restore a copy into it. [Caches and key-value stores](../../../docs/design/caches-and-key-value.md) describes what a deployment does with it, and what a crash loses.

## [01]-[ADD_A_TENANT]

```toml
[dependencies]
nonempty-collections = "1"
secrecy = "0.10"
url = "2"
zirbana-valkey = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function adds the login `cart` to a server you run, Valkey or Redis 7.2 and later. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::time::Duration;

use nonempty_collections::nev;
use secrecy::SecretString;
use url::{Host, Url};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Grant, Login, PORT, Scope, Server, Transport, Trust, key_prefix};

async fn add_cart(host: Host, administrator: &SecretString, password: &SecretString) -> Result<(Url, String), Box<dyn Error>> {
    let endpoint = Endpoint { host, port: PORT, transport: Transport::Tls(Trust::Public) };
    let server = Server::connect(&endpoint, Login { user: ADMINISTRATOR, password: administrator }, Duration::from_secs(5)).await?;

    let grant = Grant { scope: Scope::Namespace { name: "cart", access: Access::Write }, passwords: nev![password] };
    server.reconcile(&Changes { users: [("cart", Some(grant))].into(), .. }).await?;
    Ok((endpoint.url(Login { user: "cart", password })?, key_prefix("cart")))
}
```

Give both results to the app. It opens the URL with any Redis client and puts the prefix, here `cart:`, before every key and channel.

- `Trust::Public` trusts the certificate authorities of the computer, `Trust::Authority` and `Trust::Server` those of a PEM bundle
- No URL names a certificate authority, so give the app that bundle beside it. `Transport::Plain` sends everything in the clear
- `Trust::Unverified` is for a server whose authority nobody knows. Its URL is that of an encrypted one, and `Server::connect` sends it no password
- `Endpoint::loopback` names a port of this computer without TLS
- For a client certificate or a tunnel, pass the open stream to `Server::over`, or a connection of the `redis` crate to `Server::from`
- Each `Server` reads and changes one node, so a cluster needs one connection for each
- `ADMINISTRATOR`, `Endpoint`, `Engine`, `Login`, `PORT`, `TLS_PORT`, `Transport`, `Trust` and `key_prefix` work without the default feature `client`

## [02]-[USERS]

`key_prefix` returns the beginning of every key in a namespace, also for names with special characters. Commands that read or write without naming a key, such as `SCAN`, `FLUSHALL` and the searches of Redis 8 over an index, are refused, and so are those the server counts as dangerous, such as `SORT` and `RESTORE`. `PSUBSCRIBE` takes the pattern of the whole prefix alone (`cart:*`), as servers compare patterns as text. With `Access::Read`, a user reads keys, also through `EVAL_RO` and the vector searches of Redis, and has no channels. Both kinds of access include `INFO` and `TIME`, which clients send when they connect.

`Server::reconcile` applies one set of `Changes` in one transaction and saves the users:

| [INDEX] | [CHANGE]             | [EFFECT]                                                                               |
| :-----: | :------------------- | :------------------------------------------------------------------------------------- |
|  [01]   | `users` with a grant | Users have these passwords and this scope alone, whatever they had before              |
|  [02]   | `users` with `None`  | Sessions end and the login goes. The user `default` is disabled                        |
|  [03]   | `retired_namespaces` | Every login that reaches this namespace alone goes, unless `users` names it            |
|  [04]   | `erased_namespaces`  | Its keys are deleted, unless a change of a user was refused. Nothing else deletes keys |

- Logins no change names stay as they are. Any number of programs can grant and revoke logins of their own on one server at once
- Refused changes hold back none of the others. `NEVec::from(error)` lists them
- Each refused change has its `ValkeyError::Command`, with the user or namespace as `subject`
- `ValkeyError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you, such as `PermissionDenied` another login
- Call `reconcile` again with the same changes after a lost connection

| [INDEX] | [QUESTION]                                       | [ANSWER]                                                                    |
| :-----: | :----------------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Does a login still have what a grant gives it    | `Server::login_states`, `Altered` for any other password, prefix or command |
|  [02]   | Who can sign in                                  | `Server::users`, with the names as bytes                                    |
|  [03]   | Can the login of this connection use a prefix    | `Server::check_prefix`, `ValkeyError::Prefix` with the reason of the server |
|  [04]   | Who else has keys here, before the server leaves | `Server::other_prefixes`, up to a limit                                     |

Users are saved to the server's ACL file. A server without the setting `aclfile` gets them in its configuration file through `CONFIG REWRITE`, which also writes settings somebody changed at run time. When `ACL SAVE`, `CONFIG REWRITE` or `ValkeyError::Unsaved` is among the failures, the changes are in effect and lost at the next restart. Changes that only erase save nothing.

- Servers started from command-line options alone always report `CONFIG REWRITE`, as they have neither file
- Servers without `aclfile` that loaded modules from files report `Unsaved`, and their configuration stays as it is
- Set `aclfile` for the official Redis image. It loads its modules at every start, so a file that names them too would keep it from starting

To change a password, grant the former and the next one, restart the clients, then grant the next one alone. A grant ends every session of a user who had a password, a right or any other rule that it does not give, so clients have to reconnect. For uninterrupted access, grant a second login on the same namespace, move the clients, then revoke the former one.

## [03]-[SERVER_ON_DOCKER]

Feature `docker` adds the module `container`. This example starts a server, adds a login and copies every key to a file.

```toml
[dependencies]
tokio = { version = "1", features = ["fs"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-valkey = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
```

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::num::NonZero;
use std::path::Path;
use std::time::Duration;

use secrecy::SecretString;
use tokio::fs::File;
use zirbana_docker::{Docker, Host, Namespace, Project};
use zirbana_valkey::container::{Container, Dataset, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Engine, Login, PORT, Scope, Snapshot, ValkeyError};

async fn run_carts(image: &str, administrator: &SecretString, password: &SecretString) -> Result<Dataset, Box<dyn Error>> {
    let administrator = Login { user: ADMINISTRATOR, password: administrator };
    let project = Project::new(Namespace::new("example"), "shop");
    let shop = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?.project(&project, NonZero::new(4).unwrap());
    let config = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable { volume: Some(project.container_name("carts")) }, max_memory: NonZero::new(1 << 30), administrator, .. };
    let container = config.container(&project, "carts", image.parse()?, Some(PORT))?;
    let id = shop.install(&container).await?;

    let carts = Container { docker: &shop, name: &id, engine: config.engine };
    let scope = Scope::Namespace { name: "cart", access: Access::Write };
    carts.issue(administrator, Login { user: "cart", password }, scope, Duration::from_secs(5)).await?;

    let mut file = File::create("carts.rdb").await?;
    let copying = async |dataset, snapshot: Snapshot| snapshot.write(&mut file).await.map(|_| dataset);
    Ok(carts.capture::<_, ValkeyError>(administrator, Duration::from_mins(1), copying).await?)
}
```

`image` names an official Valkey or Redis image with its digest, such as `ghcr.io/valkey-io/valkey:9.2.2@sha256:…`. `Container` addresses the server by name or ID, also on a Docker host behind SSH, and `Container::connected` opens a `Server` through its published port. `Container::issue` grants a login and proves that it can sign in.

| [INDEX] | [STORAGE] | [FULL_AT_MAX_MEMORY]             | [KEPT_ON_DISK]                             |
| :-----: | :-------- | :------------------------------- | :----------------------------------------- |
|  [01]   | `Cache`   | Evicts least recently used keys  | Users, until the container is removed      |
|  [02]   | `Durable` | Refuses writes, reads still work | Users and every write, flushed each second |
|  [03]   | `Memory`  | Refuses writes, reads still work | Nothing, so a restart keeps administrators |

- `Storage::Durable` keeps its data in the Docker volume you name. Without a name, the data survives restarts and goes with the container
- Without `max_memory`, the server can take all memory of its host
- Volumes with the `dump.rdb` of another server are adopted with their keys at the first start
- `settings` passes any other option of `valkey.conf` or `redis.conf`. The server refuses what it does not know when it starts
- Options that the config writes itself, such as `appendonly`, are refused as `ValkeyError::Configured`
- Caches discard RDB files on startup. Restarts and same-engine replacements on the same volume keep users
- Switching engines starts a new container with administrator entries alone. Reconcile app users after the switch
- During rollback, the previous container can still read its own logins

With a `certificate`, chain and key in PEM, the server also listens with TLS on `TLS_PORT`, beside the plain port for programs of its machine. The spec publishes that port on loopback, so publish it at the address your clients dial. To renew the certificate, pass the container with the next one to `ProjectClient::install`. The server takes it for new connections and ends none. When it refuses the file, such as a key of another certificate, `install` fails and the server goes on with the former one. A stopped server gets a new container with the next certificate, on the same volume.

Administrators start as `default`. `Container::issue_administrator` creates another, signs in with it and stores both logins in one file of the container, from which every start restores them. Once clients moved, `Container::retire_administrator` ends the former login, and `default` unless that is the new one. Repeat either after an interruption. Once `retire_administrator` has stored the new login alone, no restart brings the former one back, also when the call fails later. For a password change under one name, call both with that name. `Container::administrator` reads the login a container holds.

## [04]-[COPIES]

`Container::capture` passes a `Snapshot` to a closure as soon as the server has fixed the moment, and a `Dataset` that describes it. `Snapshot::write` then transfers all keys with their expirations, while clients go on writing. When it fails, delete the file, as it holds only a part. The copy holds no users. `captured` is the clock of the server before it fixed that moment, so every write until then is in the copy.

`timeout` limits the connection, then each wait for more data, and not the copy as a whole. Servers that still prepare one send a byte each second. A minute, which replicas allow by default (`repl-timeout`), fits servers of any size. When the network goes away, the copy fails after that time.

`Snapshot::take` does the same at any `Endpoint`, also through TLS, and `Snapshot::over` on a stream you opened. To copy more than one server at one moment, pause their writers, take each snapshot, resume the writers and write the copies. Start writing within the `repl-timeout` of the server, 60 seconds by default. Until the transfer ends, the server needs memory for every page that changes.

Servers of this package send each copy straight from memory. One with `repl-diskless-sync no` can hand out a file it already writes for another replica, which lacks the writes since that began, so `captured` is too late there.

`Container::rehearse` loads a copy into a second server beside the running one, with its image and memory limit and without network. It checks the checksum and returns how many keys the server has now and would have with the copy, the memory these take, and as `Capacity` what the server does with them. A copy the container has no memory for fails there as `ValkeyError::Memory`, before anything stops. To check a copy without a server for it, call `Dataset::rehearse` with an image, which answers with the statistics of the server that loaded it. A `Restoration` puts the copy into the container of a durable server that `ServerConfig` started, also a new one:

```rust
use std::error::Error;
use std::path::Path;

use tokio::fs::File;
use zirbana_valkey::container::{Container, Dataset, Rehearsal, Restoration};

async fn restore(server: Container<'_>, dataset: &Dataset, copy: &Path, restoration: &Restoration) -> Result<(), Box<dyn Error>> {
    let Rehearsal { current_keys, archived_keys, used_memory, capacity } = server.rehearse(dataset, File::open(copy).await?).await?;
    println!("{archived_keys} keys in {used_memory} bytes in place of {current_keys}. The server {capacity}");
    restoration.stage(server, File::open(copy).await?).await?;
    restoration.install(server).await?;
    Ok(())
}
```

Servers load every copy their container has memory for, also beyond their own `max_memory`. What follows depends on the storage:

| [INDEX] | [CAPACITY]   | [SERVER_WITH_THE_COPY]                                                              |
| :-----: | :----------- | :---------------------------------------------------------------------------------- |
|  [01]   | `Sufficient` | Takes writes, or has no `max_memory`                                                |
|  [02]   | `Exhausted`  | Serves every key, and refuses writes with `OOM` until keys go or `max_memory` rises |
|  [03]   | `Evicting`   | Drops keys until the others fit, as every `Cache` does                              |

`Restoration::of` makes one for the data the server has now. Save it before the first call. Each dataset has a folder of its own on the volume, and the file `datasets` beside them says which one the server loads. Every call reads that file first and continues where the last one stopped, also from another program and in a container that was made again.

| [INDEX] | [CALL]    | [EFFECT]                                                       | [REFUSED]                                          |
| :-----: | :-------- | :------------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | `stage`   | Uploads the copy while the server answers                      |                                                    |
|  [02]   | `staged`  | Checks that `install` can begin                                | No copy is staged, or the server serves other data |
|  [03]   | `install` | Restarts the server with the copy and waits until it answers   | As `staged`                                        |
|  [04]   | `undo`    | Returns the former data, starts the server, deletes the copy   | Once `install` has answered                        |
|  [05]   | `settle`  | Undoes an open restore and finishes any other. `true` for that | Once a later restore has replaced the data         |
|  [06]   | `forget`  | Deletes the former data                                        | While a restore is open                            |

- Repeated calls do nothing twice. A repeated `install` keeps what clients have written since
- Clients reconnect after `install`. Users and passwords of the server stay
- `rehearse` and `install` return once the server has loaded the copy, however long that takes, or once it stops
- When the server could not load the copy, `ValkeyError::Unloaded` holds its last output. Call `undo`, or restore another copy under a new ID
- Hold every writer back until `install` has answered, and while you call `undo`
- When `install` is cut off after the server is ready, `undo` still works and drops what clients have written since
- Restores are open from the first call of `install` until it or `undo` has answered `Ok`. A later restore that has answered closes them too
- While any restore of the server is open, `forget` is refused for all of them and names the open one. Their former data may be the last that loads
- Once a later restore has exchanged the data, `undo` refuses the earlier one. Undo the later one first, then the earlier one works again
- Former data stays in `Restoration::former_directory` until you forget it
- When `install` or `undo` is cut off before the server restarts, it serves on, and its next start finishes the exchange, whoever starts it
- `Dataset::rehearse` needs `image` on the Docker host. State the image of the server that wrote the copy
- `Restoration::of` refuses a cache, which never reads a copy, and a server in memory, which has no volume for one
- Restore with the same engine, in the same or a later version. Only the same version is tested
- Servers of this package have database 0 alone, and do not start from a copy with keys in another one

### [04.1]-[KEYS_OF_ONE_NAMESPACE]

`Server::export_keys` writes the keys of a namespace with the time each has left, and `Server::import_keys` puts them under a namespace of another server. A closure leaves out keys by their name without the prefix. On a server with clients, keys that change meanwhile can arrive in either state, each with the lifetime it had then. For one moment, export from a copy, which `Dataset::with_server` loads into a server without network:

```rust
use std::error::Error;
use std::path::Path;

use tokio::fs::File;
use zirbana_valkey::container::{Container, Dataset};
use zirbana_valkey::Server;

async fn move_carts(server: Container<'_>, dataset: &Dataset, copy: &Path, target: &Server) -> Result<u64, Box<dyn Error>> {
    let mut exported = Vec::new();
    let exporting = async |source: Server| source.export_keys("cart", |name| name.starts_with(b"session:"), &mut exported).await;
    dataset.with_server(server.docker, &dataset.image, File::open(copy).await?, exporting).await?;
    Ok(target.import_keys("cart", &mut exported.as_slice()).await?)
}
```

- Arriving keys replace those of the same name. Others in the namespace stay
- Keys that expire before the export are left out
- Targets need the same engine in the same or a later version, as values keep the format of their server

## [05]-[STATISTICS]

`Server::statistics` reads `INFO` into a `ServerSample`. `Container::statistics` does it without a login, as a server of `ServerConfig` holds one. `ServerSample::from_info` reads a reply you already have. `keys` counts all databases and `max_memory` is the limit in bytes with 0 for none. `info` and `databases` keep the names of the server. `info` holds each field as a `Reading`: a count, a state such as `master_link_status` as `Health`, or text. `databases` has the counts of each database, such as `keys` and `expires`. Feature `opentelemetry` adds `ServerSample::metrics`.
