# [MANAGED_DATABASES]

`zirbana-managed-databases` manages database servers a cloud runs, from the offer to the final backup. PostgreSQL and Valkey share one server model.

Each server and connection pool follows the `Supplier` contract of [`zirbana-accounts`](../../cloud/accounts/README.md), so finding, adopting, creating, changing and removing one works as it does for a machine or a disk.

## [01]-[PROVIDERS]

Each provider is a feature. No feature is on by default.

| [INDEX] | [FEATURE]      | [ACCOUNT]             | [SERVICE]                               | [POOLS] | [RESTORES_FROM]       |
| :-----: | :------------- | :-------------------- | :-------------------------------------- | :-----: | :-------------------- |
|  [01]   | `aws`          | `aws::Account`        | RDS                                     |   No    | Backup, point in time |
|  [02]   | `azure`        | `azure::Subscription` | Database for PostgreSQL Flexible Server |   No    | Backup, point in time |
|  [03]   | `digitalocean` | `digitalocean::Team`  | Managed Databases                       |   Yes   | Backup, point in time |
|  [04]   | `google`       | `google::Project`     | Cloud SQL                               |   No    | Backup                |

## [02]-[CREATE_A_SERVER]

```toml
[dependencies]
tokio = { version = "1", features = ["time"] }
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-managed-databases = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use std::collections::BTreeSet;
use tokio::time::{Duration, sleep};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Lookup, ProviderError, Supplier};
use zirbana_managed_databases::servers::{Access, Capacity, Connection, Engine, Origin, Request, Server, Source};

pub async fn orders(token: &str, droplet: &str, owner: Uuid) -> Result<Connection, ProviderError> {
    let team = Team::new(Client::connect(token)?, Some("fra1".to_owned()));
    let servers: &dyn Supplier<Server> = &team;
    let capacity = Capacity { size: "db-s-2vcpu-4gb".to_owned(), nodes: None, storage_bytes: None };
    let sources = BTreeSet::from([Source::Machine(droplet.to_owned())]);
    let request = Request {
        name: "orders",
        engine: Engine::Postgres,
        origin: Origin::Empty { edition: None, version: Some("18"), administrator: None },
        capacity: &capacity,
        network: None,
        sources: Some(&sources),
    };
    servers.create(request, owner).await?;
    loop {
        match servers.read(Lookup::Owner(owner)).await? {
            Some(server) if server.ready => break team.connection(&server, true).await,
            _ => sleep(Duration::from_secs(15)).await,
        }
    }
}
```

`Connection` holds the endpoint, the maintenance database, the administrator where the provider keeps one, and the authorities that verify the server. Without an authority, the certificate chains to a public root.

## [03]-[OPERATIONS]

Fields you leave out keep what the provider has or chooses. Fields you state are applied exactly or refused.

- `Origin::Empty` makes a new server. `Origin::Backup` and `Origin::Time` copy data, version and logins of another one by its ID
- Cloud SQL restores backups alone
- `Origin::Empty` takes the administrator. Azure requires one, Cloud SQL accepts `postgres`, and DigitalOcean issues its own
- Without an administrator, RDS keeps a generated password in Secrets Manager, where `Access::connection` reads it
- Without an administrator, Cloud SQL leaves `postgres` without a password
- `Request::network` places the server on a private network, and `sources` is the exact set that can reach it
- With an empty set of sources, nobody reaches the server. RDS and DigitalOcean cannot do that and refuse it
- DigitalOcean clusters without rules are open to every address, and read as `0.0.0.0/0`
- Azure takes no sources with the order. Send `Change::Admit` once the server is ready. `Source::Tag("AzureCloud")` admits every address of Azure
- On a private network, Azure servers have no firewall and refuse any set
- `Change::Resize` sets size, nodes and storage. Storage never shrinks, and a standby stays while `Capacity::nodes` is `None`
- `Supplier::survey` lists the servers of an account with their holders before you adopt one
- `Engine::Other` names a server of another engine, which can be read and not created
- `Server::zone` is where the primary runs now. A failover changes it
- `Access::backups` lists what `Origin::Backup` accepts, on RDS and Cloud SQL also for a server that is gone
- Removal on RDS and Cloud SQL takes a final backup first, except of a replica. RDS cannot copy a failed server, and keeps its automated backups
- Azure restores a removed server for five days, with `Origin::Time` at the time of removal. Give the copy another name
- DigitalOcean destroys the backups with the cluster
- `Pool` takes a server and `Settings`: database, user, mode and size. Its change states them again
- `Pooler::pools` reads the pools of one server, where `Supplier::discover` asks every cluster of the account
- `offers::Catalog::offer` reads versions, zones, storage, extensions, parameters and prices of one size. `warnings` lists what the provider left out
- `Terms::nodes` selects the RDS price, which differs for one node and two. The other providers price each node
