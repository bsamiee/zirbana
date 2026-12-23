# Managed databases

`zirbana-managed-databases` works with database servers a cloud runs: which sizes and versions it offers, how a server is doing, and on DigitalOcean its creation, resize, connection pools and deletion. PostgreSQL and Valkey share one server model.

Each provider is a feature: `aws` (RDS), `azure` (Database for PostgreSQL Flexible Server), `digitalocean` (Managed Databases) and `google` (Cloud SQL). No feature is on by default.

| [INDEX] | [OPERATION]                                                  | [AWS] | [AZURE] | [DIGITALOCEAN] | [GOOGLE] |
| :-----: | :----------------------------------------------------------- | :---: | :-----: | :------------: | :------: |
|  [01]   | Read an offer                                                |   ●   |    ●    |       ●        |    ●     |
|  [02]   | Read a server                                                |   ●   |    ●    |       ●        |    ●     |
|  [03]   | List, find, create, update, delete, read its connection      |       |         |       ●        |          |
|  [04]   | Apply and remove a connection pool                           |       |         |       ●        |          |

## Create a server

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-managed-databases = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use std::num::NonZero;

use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;
use zirbana_managed_databases::servers::digitalocean::Servers;
use zirbana_managed_databases::servers::{Engine, Server, ServerSpec};

pub async fn orders(token: &str, request: Uuid) -> Result<Server, ProviderError> {
    let servers = Servers { client: Client::connect(token)?, region: "fra1".to_owned() };
    let spec = ServerSpec {
        name: "orders",
        engine: Engine::Postgres,
        version: Some("18"),
        size: "db-s-2vcpu-4gb",
        nodes: NonZero::<u32>::MIN,
        network: None,
        storage_bytes: None,
    };
    servers.create(&spec, request).await
}
```

Store `request` before the call. It marks the server's owner, so repeating the call after a lost reply returns the same server, and `update`, `delete` and `connection` refuse a server another request created. Creation finishes when `Server::ready` is true.

Each provider implements `servers::ServerProvider` and `offers::OfferProvider`, so one call reads any of them.
