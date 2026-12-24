# [VALKEY]

`zirbana-valkey` runs a Valkey or Redis server, gives each user its own keys and channels, rotates passwords without a failed login and copies a live dataset.

```rust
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
use zirbana_valkey::Server;
use zirbana_valkey::container::{Engine, Installation, Storage};
use zirbana_valkey::snapshot::copy_dataset;

async fn run_carts(administrator: &SecretString, former: &SecretString, next: &SecretString) -> Result<(), Box<dyn Error>> {
    let (port, bound) = (NonZero::new(6379_u16).unwrap(), NonZero::<usize>::MIN);
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let image = docker.image("ghcr.io/valkey-io/valkey:9.2.1", None).await?.ok_or("pull the image first")?;
    let carts = Installation { engine: Engine::Valkey, storage: Storage::Durable, max_memory: NonZero::new(1 << 30), administrator };
    let observed = docker.observe_project(&project, bound).await.map_err(|failures| failures.first().to_string())?;
    let plan = Plan::new(&project, &[carts.container(&project, "carts", image.reference(), port)], &[], &observed)?;
    docker.apply_plan(&project, plan, Vec::new(), &Default::default(), bound).await.map_err(|failures| failures.first().to_string())?;

    let server = Server::connect(port, administrator, Duration::from_secs(5)).await?;
    let both = server.observe().await?.plan("cart", &[former, next]);
    server.apply(both.as_slice()).await.map_err(|failures| failures.first().to_string())?;

    let connection = TcpStream::connect(("127.0.0.1", port.get())).await?;
    copy_dataset(connection, administrator, &mut File::create("carts.rdb").await?).await?;
    Ok(())
}
```

## [01]-[SERVER]

- `Installation` gives a server's command, first user file, password variable and readiness command
- `Installation::container` turns them into a `ContainerSpec` under the `docker` feature
- `Storage::Cache` evicts the least recently used keys and keeps nothing on disk
- `Storage::Durable` refuses writes past `max_memory` and flushes its append-only file every second
- `Server::connect` opens a local port. `Server::from` takes a connection opened elsewhere, over TLS or to another host

## [02]-[USERS]

- Users reach keys and channels under their own name and a colon, with no server-wide command
- `Users::plan` returns nothing for a user that already matches, and removes a user when no password is passed
- Rotate a password by planning the former and the next one, restarting the clients, then planning the next one alone
- `Users::plan_administrator` does the same for the `default` user, which `plan` never changes
- `apply` keeps the changes the server accepts, and names the user and command of each one it refuses, `ACL SAVE` included

## [03]-[COPIES]

- `copy_dataset` streams an RDB snapshot over any connection to the server, expirations included. Writes continue during the copy
- Upload the file as `container::SNAPSHOT` before the first start of a durable server to restore it. A server with data ignores the file
- Snapshots hold no users. Plan them again on the restored server

## [04]-[STATISTICS]

- `statistics::ServerSample` holds every field of `INFO`, read over a connection or from text, with the key counts of each database
- `ServerSample::get` parses one field by its native name
- `opentelemetry` maps the sample to metrics
