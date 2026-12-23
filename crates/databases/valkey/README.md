# Valkey administration

`zirbana-valkey` reconciles the users of a Valkey or Redis server and samples its statistics. Each user reaches keys and channels under its own name and a colon, with no server-wide command.

```rust
use std::error::Error;
use std::num::NonZero;
use std::time::Duration;

use secrecy::SecretString;
use zirbana_valkey::Server;

async fn grant_cart(port: NonZero<u16>, administrator: &SecretString, password: &SecretString) -> Result<(), Box<dyn Error>> {
    let server = Server::connect(port, administrator, Duration::from_secs(5)).await?;
    let users = server.observe().await?;
    let changes = users.plan("cart", Some(password)).into_iter().collect::<Vec<_>>();
    server.apply(&changes).await.map_err(|failures| failures.first().to_string())?;
    Ok(())
}
```

- `Server::connect` opens a local port. `Server::from` takes a connection opened elsewhere, over TLS or to another host
- `Users::plan` returns nothing for a user that already matches, and removes a user when no password is passed
- `apply` keeps the changes the server accepts, and names the user and command of each one it refuses, `ACL SAVE` included
- `statistics::ServerSample` reads `INFO` over a connection or from text. The `opentelemetry` feature maps it to metrics
