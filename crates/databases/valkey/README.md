# [VALKEY]

`zirbana-valkey` runs a Valkey or Redis server in Docker, gives each user its own keys and channels, changes passwords without a failed login, and copies the data of a live server. It also reads the statistics of a server. [Caches and key-value stores](../../../docs/design/caches-and-key-value.md) describes what a deployment does with it, and what a crash loses.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["fs", "net"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-valkey = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
```

This example starts a server, grants `cart` access with both its former and its next password, then copies every key to a file.

```rust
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
use zirbana_valkey::{ADMINISTRATOR, PORT, Server, copy_dataset};

async fn run_carts(image: &str, administrator: &SecretString, former: &SecretString, next: &SecretString) -> Result<(), Box<dyn Error>> {
    let login = (ADMINISTRATOR, administrator);
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let carts = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable, max_memory: NonZero::new(1 << 30), administrator };
    let container = carts.container(&project, "carts", PinnedImage::parse(image)?, Some(PORT));
    docker.converge(&container).await.map_err(|failures| failures.first().to_string())?;

    let server = Server::connect(PORT, login, Duration::from_secs(5)).await?;
    server.reconcile([("cart", "cart", [former, next].as_slice())], []).await.map_err(|failures| failures.first().to_string())?;

    let connection = TcpStream::connect(("127.0.0.1", PORT.get())).await?;
    copy_dataset(connection, login, &mut File::create("carts.rdb").await?).await?;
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
- Caches discard RDB files on startup. Restarts and same-engine replacements on the same volume keep users
- Switching engines starts a new container with administrator entries alone. Reconcile app users after the switch
- During rollback, the previous container can still read its own logins
- `PORT` and `key_prefix` work without the default feature `client`
- `Server::connect` opens a port of this computer without TLS. Elsewhere, pass a connection of the `redis` crate to `Server::from`

## [02]-[USERS]

Users reach keys and channels that begin with their namespace and a colon, such as `cart:42`. `key_prefix` returns that beginning, also for names with special characters. Commands that read or write without naming a key, such as `SCAN` and `FLUSHALL`, are refused.

`Server::users` returns the login names as bytes. `Server::reconcile` takes a collection of `(login, namespace, passwords)` and a collection of namespaces to retire. An empty password slice removes the named login. Retirement also removes unlisted logins whose only key and channel patterns both match the retired namespace. Both operations keep the keys.

`Server::clear` retires the namespace and deletes its keys. A login serving another namespace or more than one prefix survives, even when its name matches the retired namespace. Before removing a server, use `Server::other_data` to find prefixes outside the namespaces you manage.

To change a password, pass the former and the next one, restart the clients, then pass the next one alone. That last call ends every session of the user, so clients have to reconnect.

For uninterrupted access, give each replacement its own login. Pass both logins with one namespace to `Server::reconcile`. After moving clients, pass an empty password slice for the former login. Its sessions end and the replacement keeps access to the same keys.

Administrators start as `default`. Call `Server::issue_administrator`, then connect with `Server::connect` under the replacement name. Replace both container files from `administration` in order, first with both logins and then with the replacement alone once clients move. Call `Server::retire_administrator` from the replacement session. Retiring `default` disables it. For a password change under one name, `administration` combines both passwords into one startup entry.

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
- Users and passwords of the server stay. Each recovery keeps former data in `/data/restore-<id>/former`
- Reuse the same hexadecimal ID for `stage_restore` and `install_restore` on retries. Each call to `recover` starts a new restore
- `stage_restore` publishes a complete upload once per ID. Repeat it after an interrupted upload
- After an interruption, `install_restore` finishes the exchange before restarting the server. Repeating it preserves later writes
- `forget` removes staged and former data for that ID. It refuses removal during an interrupted exchange
- `rehearse` needs `image` on the Docker host. State the image of the server that wrote the copy
- New servers take the copy as an `Upload` to `SNAPSHOT` in the `uploads` of their container, which holds it whole in memory
- Use `Storage::Durable`. A cache never reads the file, and neither does a server that starts with data in its volume
- Restore with the same engine, in the same or a later version. Only the same version is tested
- Servers of this package have database 0 alone, and do not start from a copy with keys in another one
