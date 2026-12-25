# [VALKEY]

`zirbana-valkey` runs a Valkey or Redis server, gives each user its own keys and channels, rotates passwords without a failed login and copies a live dataset.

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
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, Host, Project};
use zirbana_valkey::container::{Engine, ServerConfig, Storage};
use zirbana_valkey::{Server, copy_dataset};

async fn run_carts(administrator: &SecretString, former: &SecretString, next: &SecretString) -> Result<(), Box<dyn Error>> {
    let (port, bound) = (NonZero::new(6379_u16).unwrap(), NonZero::<usize>::MIN);
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let image = docker.image("ghcr.io/valkey-io/valkey:9.2.1", None).await?.ok_or("pull the image first")?;
    let carts = ServerConfig { engine: Engine::Valkey, storage: Storage::Durable, max_memory: NonZero::new(1 << 30), administrator };
    let observed = docker.observe_project(&project, bound).await.map_err(|failures| failures.first().to_string())?;
    let plan = Plan::new(&project, &[carts.container(&project, "carts", image.reference(), Some(port))], &[], &observed)?;
    docker.apply_plan(&project, plan, bound).await.map_err(|failures| failures.first().to_string())?;

    let server = Server::connect(port, administrator, Duration::from_secs(5)).await?;
    server.reconcile(&BTreeMap::from([("cart", vec![former, next])])).await.map_err(|failures| failures.first().to_string())?;

    let connection = TcpStream::connect(("127.0.0.1", port.get())).await?;
    copy_dataset(connection, administrator, &mut File::create("carts.rdb").await?).await?;
    Ok(())
}
```

## [01]-[SERVER]

- `ServerConfig` gives a server's container, command, first user file and readiness command. Enable the `docker` feature for it
- `Storage::Cache` evicts the least recently used keys and keeps nothing on disk
- `Storage::Durable` refuses writes past `max_memory` and flushes its append-only file every second
- `Server::connect` opens a local port. `Server::from` takes a connection opened elsewhere, over TLS or to another host

## [02]-[USERS]

- `Server::reconcile` sets the passwords of each user it is given and leaves every other user alone. An empty list removes the user
- Users reach keys and channels under their own name and a colon. Commands that read or write without naming a key are refused to them
- Rotate a password by passing the former and the next one, restarting the clients, then passing the next one alone
- Dropping a password ends the user's sessions
- Rotate `default`, which keeps every command, the same way. Start the container again with the next password before dropping the former
- Passwords a container starts with always sign in
- `Server::clear` removes a user, its sessions and every key under its name
- Changes the server accepts stay. Each refused one names its user and command, `ACL SAVE` included

## [03]-[COPIES]

- `copy_dataset` streams an RDB snapshot over any connection to the server, expirations included. Writes continue during the copy
- Upload the file as `container::SNAPSHOT` before the first start of a durable server to restore it. A server with data ignores the file
- Servers of this package hold database 0 alone, and refuse to start from a copy with keys in another one
- Snapshots hold no users. Reconcile them again on the restored server

## [04]-[STATISTICS]

- `Server::statistics` reads every field of `INFO` with the key counts of each database
- `ServerSample::from_info` reads the same from text
- `ServerSample::get` parses one field by its native name
- `ServerSample::troubles` lists the fields that report a failed write or rewrite, a lost primary, loading or memory over its limit
- `opentelemetry` maps the sample to metrics
