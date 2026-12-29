# [VALKEY]

`zirbana-valkey` gives each app a login of its own on a Valkey or Redis server, which reaches the keys and channels under one prefix and nothing else. It changes passwords without a failed login, copies the data of a live server and reads its statistics. It can also run the server in Docker and restore a copy into it. [Caches and key-value stores](../../../docs/design/caches-and-key-value.md) describes what a deployment does with it, and what a crash loses.

## [01]-[ADD_A_TENANT]

```toml
[dependencies]
secrecy = "0.10"
url = "2"
zirbana-valkey = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function adds the login `cart` to a server you run, Valkey or Redis 7 and later. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::time::Duration;

use secrecy::SecretString;
use url::{Host, Url};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Grant, PORT, Scope, Server, Tls, key_prefix};

async fn add_cart(host: Host, administrator: &SecretString, password: &SecretString) -> Result<(Url, String), Box<dyn Error>> {
    let endpoint = Endpoint { host, port: PORT, tls: Tls::Platform };
    let server = Server::connect(&endpoint, (ADMINISTRATOR, administrator), Duration::from_secs(5)).await?;

    let cart = Grant { user: "cart", scope: Scope::Namespace { name: "cart", access: Access::Write }, passwords: vec![password] };
    server.reconcile(&Changes { grants: vec![cart], .. }).await.map_err(|failures| failures.first().to_string())?;
    Ok((endpoint.url(("cart", password))?, key_prefix("cart")))
}
```

Give both results to the app. It opens the URL with any Redis client and puts the prefix, here `cart:`, before every key and channel.

- `Tls::Platform` trusts the certificate authorities of the computer, and `Tls::Authority` the PEM certificate it holds
- No URL names a certificate authority, so give the app that certificate beside it. `Tls::Disabled` sends everything in the clear
- `Endpoint::loopback` names a port of this computer without TLS
- For a client certificate, pass a connection of the `redis` crate to `Server::from`
- Each `Server` reads and changes one node, so a cluster needs one connection for each
- `PORT`, `Endpoint`, `Tls` and `key_prefix` work without the default feature `client`

## [02]-[USERS]

`key_prefix` returns the beginning of every key in a namespace, also for names with special characters. Commands that read or write without naming a key, such as `SCAN` and `FLUSHALL`, are refused. With `Access::Read`, a user reads keys and has no channels. Both kinds of access include `INFO` and `TIME`, which clients send when they connect.

`Server::reconcile` applies one set of `Changes` in one transaction and saves the users:

| [INDEX] | [CHANGE]             | [EFFECT]                                                                               |
| :-----: | :------------------- | :------------------------------------------------------------------------------------- |
|  [01]   | `grants`             | Users have these passwords and this scope alone, whatever they had before              |
|  [02]   | `revoked_users`      | Sessions end and the login goes. The user `default` is disabled                        |
|  [03]   | `retired_namespaces` | Every login that reaches this namespace alone goes, also one nobody named              |
|  [04]   | `erased_namespaces`  | Its keys are deleted, unless a change of a user was refused. Nothing else deletes keys |

- Users under both `grants` and another change keep their grant
- Logins no change names stay as they are. Any number of programs can grant and revoke logins of their own on one server at once
- Refused changes hold back none of the others. Each has its error, with the user and command
- Call `reconcile` again with the same changes after a lost connection
- `Server::users` returns the login names as bytes
- Before you remove a server, `Server::other_prefixes` finds prefixes in use outside the namespaces you name, up to a limit
- Each namespace that could not be erased has its `ValkeyError::Erasure`

Users are saved to the server's ACL file. A server without the setting `aclfile` gets them in its configuration file through `CONFIG REWRITE`, which also writes settings somebody changed at run time. When `ACL SAVE`, `CONFIG REWRITE` or `ValkeyError::Unsaved` is among the failures, the changes are in effect and lost at the next restart. Changes that only erase save nothing.

- Servers started from command-line options alone always report `CONFIG REWRITE`, as they have neither file
- Servers without `aclfile` that loaded modules from files report `Unsaved`, and their configuration stays as it is
- Set `aclfile` for the official Redis image. It loads its modules at every start, so a file that names them too would keep it from starting

To change a password, grant the former and the next one, restart the clients, then grant the next one alone. A grant that takes a password or a right away ends every session of the user, so clients have to reconnect. For uninterrupted access, grant a second login on the same namespace, move the clients, then revoke the former one.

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
use zirbana_valkey::container::{Container, Engine, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Grant, PORT, Scope};

async fn run_carts(image: &str, administrator: &SecretString, password: &SecretString) -> Result<(), Box<dyn Error>> {
    let login = (ADMINISTRATOR, administrator);
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let config = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable, max_memory: NonZero::new(1 << 30), administrator: login, .. };
    let container = config.container(&project, "carts", image.parse()?, Some(PORT));
    let id = docker.converge(&container).await.map_err(|failures| failures.first().to_string())?;

    let carts = Container { docker: &docker, namespace: &project.namespace, name: &id, engine: config.engine };
    let cart = Grant { user: "cart", scope: Scope::Namespace { name: "cart", access: Access::Write }, passwords: vec![password] };
    carts.reconcile(login, Duration::from_secs(5), &Changes { grants: vec![cart], .. }).await.map_err(|failures| failures.first().to_string())?;

    carts.copy(login, &mut File::create("carts.rdb").await?).await?;
    Ok(())
}
```

`image` names an official Valkey or Redis image with its digest, such as `ghcr.io/valkey-io/valkey:9.2.2@sha256:…`. `Container` addresses the server by name or ID, also on a Docker host behind SSH, and `Container::connected` opens a `Server` through its published port.

| [INDEX] | [STORAGE] | [FULL_AT_MAX_MEMORY]             | [KEPT_ON_DISK]                             |
| :-----: | :-------- | :------------------------------- | :----------------------------------------- |
|  [01]   | `Cache`   | Evicts least recently used keys  | Users, until the container is removed      |
|  [02]   | `Durable` | Refuses writes, reads still work | Users and every write, flushed each second |
|  [03]   | `Memory`  | Refuses writes, reads still work | Nothing, so a restart keeps administrators |

- Without `max_memory`, the server can take all memory of its host
- `settings` passes other options of `valkey.conf` or `redis.conf` to the server
- Caches discard RDB files on startup. Restarts and same-engine replacements on the same volume keep users
- Switching engines starts a new container with administrator entries alone. Reconcile app users after the switch
- During rollback, the previous container can still read its own logins

Administrators start as `default`. `Container::issue_administrator` creates another, signs in with it and stores both logins for the next start. Once clients moved, `Container::retire_administrator` leaves the new login alone. Repeat either after an interruption. Once `retire_administrator` has stored the new login alone, no restart brings the former one back, also when the call fails later. For a password change under one name, call both with that name. `Container::administrator` reads the login a container holds.

## [04]-[COPIES]

`Container::copy` writes all keys of one moment with their expirations, while clients go on writing, and returns a `Dataset` that describes the copy. When it fails, delete the file, as it holds only a part. The copy holds no users. `captured` is the clock of the server before it fixed that moment, so every write until then is in the copy.

`Snapshot::take` splits that work for any connection to a server, such as a `TcpStream`. It returns once the server has fixed the moment, and `Snapshot::write` transfers the data. To copy more than one server at one moment, pause their writers, take each snapshot, resume the writers and write the copies. `Container::snapshot` passes the snapshot of a container to a closure. Start writing within the `repl-timeout` of the server, 60 seconds by default. Until the transfer ends, the server needs memory for every page that changes.

`Dataset::rehearse` starts a server without network from a copy, which checks the checksum, and returns the number of loaded keys. A `Restoration` puts the copy into the container of a durable server that `ServerConfig` started, also a new one. The example needs one more dependency:

```toml
[dependencies]
uuid = "1"
```

```rust
use std::error::Error;
use std::path::Path;

use tokio::fs::File;
use uuid::Uuid;
use zirbana_valkey::container::{Container, Dataset, Restoration};

async fn restore(server: Container<'_>, dataset: &Dataset, copy: &Path, id: Uuid) -> Result<(), Box<dyn Error>> {
    let keys = dataset.rehearse(server.docker, server.namespace, &dataset.image, File::open(copy).await?).await?;
    println!("{keys} keys");
    Restoration(id).run(server, File::open(copy).await?).await?;
    Ok(())
}
```

Save the ID before the first call. The volume records how far a restoration came, so every call under that ID continues where the last one stopped.

| [INDEX] | [CALL]    | [EFFECT]                                                                 | [REPEATED]                             |
| :-----: | :-------- | :----------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | `stage`   | Uploads the copy while the server answers                                | Uploads again if incomplete            |
|  [02]   | `install` | Stops the server, puts the copy in place of its data and starts it       | Finishes an exchange. Keeps new writes |
|  [03]   | `run`     | Does both                                                                | As `stage` and `install`               |
|  [04]   | `discard` | Removes a staged copy or the former data, unless `install` is unfinished | Does nothing                           |

- Clients reconnect after `install`. Users and passwords of the server stay
- `rehearse` and `install` return once the server has loaded the copy, however long that takes, or once it stops
- When the server could not load the copy, `ValkeyError::Unloaded` holds its last output. Restore another copy under a new ID
- Former data stays in `Restoration::former_data` until you discard it
- Until `install` finishes an interrupted exchange, the server refuses to start and says so in its log
- `rehearse` needs `image` on the Docker host. State the image of the server that wrote the copy
- `stage` refuses a cache, which never reads the copy, and a server in memory, which has no volume for it
- Restore with the same engine, in the same or a later version. Only the same version is tested
- Servers of this package have database 0 alone, and do not start from a copy with keys in another one

### [04.1]-[KEYS_OF_ONE_NAMESPACE]

`Server::export_keys` writes the keys of a namespace with the time each has left, and `Server::import_keys` puts them under a namespace of another server. A closure leaves out keys by their name without the prefix. On a server with clients, keys that change meanwhile can arrive in either state. For one moment, export from a copy, which `Dataset::with_server` loads into a server without network:

```rust
use std::error::Error;
use std::path::Path;

use tokio::fs::File;
use zirbana_valkey::container::{Container, Dataset};
use zirbana_valkey::Server;

async fn move_carts(server: Container<'_>, dataset: &Dataset, copy: &Path, target: &Server) -> Result<u64, Box<dyn Error>> {
    let mut exported = Vec::new();
    let exporting = async |source: Server| source.export_keys("cart", |name| name.starts_with(b"session:"), &mut exported).await;
    dataset.with_server(server.docker, server.namespace, &dataset.image, File::open(copy).await?, exporting).await?;
    Ok(target.import_keys("cart", &mut exported.as_slice()).await?)
}
```

- Arriving keys replace those of the same name. Others in the namespace stay
- Keys that expire before the export are left out
- The target needs the same engine in the same or a later version, as values keep the format of their server

## [05]-[STATISTICS]

`Server::statistics` reads `INFO` into a `ServerSample`. `Container::statistics` does it without a login, as a server of `ServerConfig` holds one. `ServerSample::from_info` reads a reply you already have. `keys` counts all databases, `max_memory` is the limit in bytes with 0 for none, and `info` holds every field as the server wrote it. Feature `opentelemetry` adds `ServerSample::metrics`.
