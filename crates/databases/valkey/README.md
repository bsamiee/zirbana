# [VALKEY]

`zirbana-valkey` runs a Valkey or Redis server in Docker, gives each user its own keys and channels, changes passwords without a failed login, and copies the data of a live server. [Caches and key-value stores](../../../docs/design/caches-and-key-value.md) describes what a deployment does with it, and what a crash loses.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["fs", "net"] }
zirbana-docker = "0.0.0"
zirbana-registry = "0.0.0"
zirbana-valkey = { version = "0.0.0", features = ["docker"] }
```

Start a server, give the user `cart` its former and its next password, and copy every key into a file:

```rust
use std::collections::BTreeMap;
use std::error::Error;
use std::num::NonZero;
use std::path::Path;
use std::time::Duration;

use secrecy::SecretString;
use tokio::fs::File;
use tokio::net::TcpStream;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, Host, Project};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{Engine, ServerConfig, Storage};
use zirbana_valkey::{Server, copy_dataset};

async fn run_carts(image: &str, administrator: &SecretString, former: &SecretString, next: &SecretString) -> Result<(), Box<dyn Error>> {
    let port = NonZero::new(6379_u16).unwrap();
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let carts = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable, max_memory: NonZero::new(1 << 30), administrator };
    let container = carts.container(&project, "carts", PinnedImage::parse(image)?, Some(port));
    docker.converge(&container).await.map_err(|failures| failures.first().to_string())?;

    let server = Server::connect(port, administrator, Duration::from_secs(5)).await?;
    server.reconcile(&BTreeMap::from([("cart", vec![former, next])])).await.map_err(|failures| failures.first().to_string())?;

    let connection = TcpStream::connect(("127.0.0.1", port.get())).await?;
    copy_dataset(connection, administrator, &mut File::create("carts.rdb").await?).await?;
    Ok(())
}
```

`image` names an official Valkey or Redis image with its digest, such as `ghcr.io/valkey-io/valkey:9.2.1@sha256:…`. The feature `docker` adds the module `container`. Users, copies and statistics work without it, on Valkey and on Redis 7 or later.

## [01]-[SERVER]

| [INDEX] | [STORAGE] | [FULL_AT_MAX_MEMORY]             | [KEPT_ON_DISK]                             |
| :-----: | :-------- | :------------------------------- | :----------------------------------------- |
|  [01]   | `Cache`   | Evicts least recently used keys  | Users, until the container is removed      |
|  [02]   | `Durable` | Refuses writes, reads still work | Users and every write, flushed each second |

- Without `max_memory`, nothing limits the server
- `PORT` and `key_prefix` are there without the default feature `client`, which brings everything else and the connection to a server
- `container` mounts a volume for either. The one of a cache has no name, so it goes with its container. Reconcile the users again when you replaced that container yourself
- `Server::connect` opens a port of this computer without TLS. Its timeout bounds the connection and each answer
- For another host or TLS, open a `MultiplexedConnection` of the `redis` crate as the user `default` and pass it to `Server::from`

## [02]-[USERS]

Users reach keys and channels that begin with their name and a colon, such as `cart:42`, and nothing of another user. Commands that read or write without naming a key, such as `SCAN` and `FLUSHALL`, are refused.

`key_prefix` returns that beginning for any name. It percent-encodes each character of the name except ASCII letters, digits, `-`, `.`, `_` and `~`. So the user `shop:cart` has the keys under `shop%3Acart:`, which `shop` cannot reach.

`Server::reconcile` changes the users you name and leaves every other one alone. An empty list of passwords removes a user and keeps its keys. Repeat the call after a lost reply. It compares first, and returns a user altered by hand to its rights.

- For another password, pass the former and the next one, restart the clients, then pass the next one alone
- Dropping a password ends every session of that user, those with the next password too. Clients have to reconnect
- Administrators sign in as `default`, with passwords changed in the same way. Converge the container with the next one before you drop the former
- Otherwise the former password is valid again after each restart, as the container brings its own
- Changes the server accepted stay when another one is refused. Each failure names its user and command
- `ACL SAVE` among the failures means that the changes hold until the server restarts

`Server::clear` removes a user, ends its sessions and deletes every key under its prefix. Repeat it after an interruption. Before you remove a server, `Server::other_data` names up to eight prefixes that belong to none of the users you list.

## [03]-[COPIES]

`copy_dataset` writes all keys of one moment with their expirations, while clients go on writing. It needs the password of `default` and a connection nobody else uses, over TLS if you open it so. When it fails, delete the file, as it holds a part. The copy holds no users.

To restore, start a new durable server with that file in place:

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::path::Path;

use zirbana_docker::containers::files::Upload;
use zirbana_docker::{Docker, Project};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{SNAPSHOT, ServerConfig};

async fn restore(docker: &Docker, project: &Project, config: &ServerConfig<'_>, image: PinnedImage, copy: &Path) -> Result<(), Box<dyn Error>> {
    let mut container = config.container(project, "carts-restored", image, None);
    container.uploads.push(Upload { path: SNAPSHOT.to_owned(), bytes: tokio::fs::read(copy).await?.into(), .. });
    docker.converge(&container).await.map_err(|failures| failures.first().to_string())?;
    Ok(())
}
```

- Use `Storage::Durable`. A cache never reads the file
- Use a new name. A server whose volume holds data ignores the file, so its keys stay as they are
- Uploads hold the whole copy in memory
- Restores are tested within one engine and version. A Valkey copy is not meant for Redis, nor a copy for an older server
- Servers of this package have database 0 alone, and refuse to start from a copy with keys in another one
- Reconcile the users afterwards. Then point the clients at the new server, as writes since the copy stay on the old one

## [04]-[STATISTICS]

`Server::statistics` reads every field of `INFO` and the number of keys, and `ServerSample::from_info` does so from text you fetched. The feature `opentelemetry` turns a sample into metrics.
