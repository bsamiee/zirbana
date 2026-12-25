# [VALKEY]

`zirbana-valkey` runs a Valkey or Redis server in Docker, gives each user its own keys and channels, changes passwords without a failed login, and copies the data of a live server. It also reads the statistics of a server. [Caches and key-value stores](../../../docs/design/caches-and-key-value.md) describes what a deployment does with it, and what a crash loses.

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

`image` names an official Valkey or Redis image with its digest, such as `ghcr.io/valkey-io/valkey:9.2.1@sha256:…`. The feature `docker` adds the module `container`. Everything else works without it, on Valkey and on Redis 7 or later.

## [01]-[SERVER]

| [INDEX] | [STORAGE] | [FULL_AT_MAX_MEMORY]             | [KEPT_ON_DISK]                             |
| :-----: | :-------- | :------------------------------- | :----------------------------------------- |
|  [01]   | `Cache`   | Evicts least recently used keys  | Users, until the container is removed      |
|  [02]   | `Durable` | Refuses writes, reads still work | Users and every write, flushed each second |

- Without `max_memory`, the server can take all memory of its host
- When you replace the container of a cache yourself, its users are gone. Reconcile them again
- `PORT` and `key_prefix` are there without the default feature `client`, which brings everything else
- `Server::connect` opens a port of this computer without TLS. Elsewhere, pass a connection of the `redis` crate to `Server::from`

## [02]-[USERS]

Users reach keys and channels that begin with their name and a colon, such as `cart:42`, and nothing of another user. `key_prefix` returns that beginning, also for names with special characters. Commands that read or write without naming a key, such as `SCAN` and `FLUSHALL`, are refused.

`Server::reconcile` changes the users you name and leaves every other one alone. It can be repeated. An empty list of passwords removes a user and keeps its keys. `Server::clear` removes the user with its keys. Before you remove a server, `Server::other_data` names prefixes that belong to none of the users you list.

To change a password, pass the former and the next one, restart the clients, then pass the next one alone. That last call ends every session of the user, so clients have to reconnect.

Administrators sign in as `default`, and their password changes in the same way. Before you drop the former one, converge the container with the next one. Otherwise the former password is valid again after each restart.

When `ACL SAVE` is among the failures, the changes are lost at the next restart. Call `reconcile` again.

## [03]-[COPIES]

`copy_dataset` writes all keys of one moment with their expirations, while clients go on writing. When it fails, delete the file, as it holds only a part. The copy holds no users.

With the feature `docker`, `Dataset` describes such a copy. `rehearse` starts a server without network from it, which checks the checksum, and returns the number of loaded keys. `Engine::recover` puts the copy into the container of a durable server:

```rust
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use tokio::fs::File;
use zirbana_docker::Docker;
use zirbana_docker::projects::Namespace;
use zirbana_valkey::container::{Dataset, Engine};

async fn recover(docker: &Docker, namespace: &Namespace, image: &str, captured: Timestamp, copy: &Path) -> Result<(), Box<dyn Error>> {
    let dataset = Dataset { engine: Engine::Valkey, captured, image: image.to_owned() };
    let keys = dataset.rehearse(docker, namespace, image, File::open(copy).await?).await?;
    println!("{keys} keys");
    dataset.engine.recover(docker, namespace, "example.shop.carts", File::open(copy).await?).await?;
    Ok(())
}
```

- `recover` receives the file while the server answers, then restarts it with the copy in place of its data. Clients reconnect
- Users and passwords of the server stay. What it held before is in `/data/replaced` until the next `recover`
- `rehearse` needs `image` on the Docker host. State the image of the server that wrote the copy
- For a server that does not exist yet, pass the copy as an `Upload` to `SNAPSHOT` in the `uploads` of its container. Uploads hold the whole copy in memory
- Use `Storage::Durable`. A cache never reads the file, and neither does a server that starts with data in its volume
- Restore with the same engine, in the same or a later version. Only the same version is tested
- Servers of this package have database 0 alone, and do not start from a copy with keys in another one
