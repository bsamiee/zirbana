# [MANAGED_DATABASES]

`zirbana-managed-databases` orders, resizes, restores and removes database servers at AWS, Azure, Google Cloud and DigitalOcean through one interface. It runs PostgreSQL at all four, and Valkey at DigitalOcean.

No operation was ever sent to a real account. Try an order, a restore and a removal in an account of your own before you depend on them.

## [01]-[ORDER]

```toml
[dependencies]
tokio = { version = "1", features = ["time"] }
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-managed-databases = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Order a PostgreSQL server that one Droplet can reach, and wait until it accepts connections:

```rust
use std::collections::BTreeSet;
use std::error::Error;
use std::time::Duration;

use tokio::time::sleep;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Lookup, Observation, Supplier};
use zirbana_managed_databases::servers::{Access, Capacity, Connection, Engine, Origin, Request, Server, Source};

pub async fn order(token: &str, droplet: &str, owner: Uuid) -> Result<Connection, Box<dyn Error>> {
    let team = Team::new(Client::connect(token)?, Some("fra1".to_owned()));
    let servers: &dyn Supplier<Server> = &team;
    let capacity = Capacity { size: "db-s-2vcpu-4gb".to_owned(), nodes: None, storage_bytes: None };
    let sources = BTreeSet::from([Source::Machine(droplet.to_owned())]);
    let request = Request {
        name: "orders",
        engine: Engine::Postgres,
        origin: Origin::Empty { version: Some("18"), administrator: None },
        capacity: &capacity,
        network: None,
        sources: Some(&sources),
    };
    if servers.made(&request, owner).await?.is_none() {
        servers.create(request, owner).await?;
    }
    loop {
        match servers.read(Lookup::Owner(owner)).await? {
            Some(server) if server.ready => break Ok(team.connection(&server, true).await?),
            Some(Observation { failure: Some(failure), .. }) => break Err(failure.into()),
            _ => sleep(Duration::from_secs(15)).await,
        }
    }
}
```

Draw `owner` once for each order and store it before you call. The server is tagged with it, so the same call after an interruption finds the server and buys no second one. Billing begins when the supplier accepts the order. DigitalOcean reports no `failure`, so limit the wait yourself.

`Connection` holds a login only at DigitalOcean, and for a password that RDS drew. Create databases and roles with [`zirbana-postgres`](../postgres/README.md).

## [02]-[SUPPLIERS]

Each supplier is a feature, and none is on by default.

| [INDEX] | [SUBJECT]           | [AWS]                    | [AZURE]                    | [GOOGLE]                | [DIGITALOCEAN]           |
| :-----: | :------------------ | :----------------------- | :------------------------- | :---------------------- | :----------------------- |
|  [01]   | Service             | RDS                      | Flexible Server            | Cloud SQL               | Managed Databases        |
|  [02]   | Account             | `aws::Account`           | `azure::Subscription`      | `google::Project`       | `digitalocean::Team`     |
|  [03]   | Administrator       | Yours, or drawn by RDS   | Yours, required            | `postgres`              | Drawn by the supplier    |
|  [04]   | `sources`           | Security groups          | IPv4 networks              | Networks                | Networks, Droplets, tags |
|  [05]   | `sources` is `None` | Default group of the VPC | Closed                     | Closed                  | Open to every address    |
|  [06]   | Restore to a time   | While the source exists  | Until 5 days after removal | While the source exists | While the source exists  |
|  [07]   | After removal       | Final snapshot stays     | Restorable for 5 days      | Final backup stays      | Backups are deleted      |

- Cloud SQL leaves `postgres` without a password when you state none. Set one before you connect
- Azure takes no `sources` in the order. Send `Change::Admit` once the server is ready
- Every supplier runs PostgreSQL, and DigitalOcean runs Valkey too. A server of any other engine can be read and changed, and not ordered
- `Request::network` puts a server on a private network. At Azure, such a server has no firewall

`offers::Catalog::offer` returns price, versions and storage of a size before you order it. `notes` records missing information and `restrictions` gives reasons an order can fail. Cloud SQL states no price.

## [03]-[CHANGES]

`Supplier::change` sends a change only if the server differs from it. The [accounts package](../../cloud/accounts/README.md#03-operations) explains how to record, adopt and list servers, and what to do after a lost reply.

- `Change::Resize` starts at once and not in a maintenance window. Expect sessions to end while the server restarts
- Storage only grows. A smaller number is left out without an error
- `Change::Admit` replaces the whole set of `sources`, so a source you leave out loses its access

## [04]-[RESTORE_AND_REMOVE]

Restoring creates another server and leaves the source as it is. Order it with `Origin::Restored`, at a `Point::Backup` with an ID from `Access::backups`, or at a `Point::Time`. The new server has the data, version and logins of its source, and the size you state.

- Azure restores without a standby. Add it afterwards with `Change::Resize`
- RDS can restore a retained snapshot after source removal
- Use `Change::ManageAdministrator` on restored RDS and wait for a ready observation before reading the login
- Use `Access::reset_administrator` on Azure or Cloud SQL. Wait for any returned operation and connect with the new password
- DigitalOcean restores in the selected region with the source engine
- Omit `sources` to copy DigitalOcean firewall rules. Supply replacement rules when DigitalOcean cannot report the originals
- Cloud SQL returns to a time by cloning, and refuses a time its log does not reach before anything is ordered
- Clones inherit their source's engine, region, network, size and `sources`. Change size and `sources` afterwards
- Clones copy the labels of their source, so the mark that counts is `owning-request-<hash of the server's name>`
- Cost reports of Google read `owning-request`, which names the owner of the source on a clone
- For a server you removed at Azure, pass the time of removal as `Point::Time`

`Supplier::remove` deletes the server with its data. Copy what you need out of a DigitalOcean server first, as nothing of it stays. RDS bills the snapshot `final-<request ID>` until you delete it. Replicas are removed without a copy. RDS can take no snapshot of some failed servers, and keeps their automated backups instead.

## [05]-[CONNECTION_POOLS]

`Supplier<Pool>` creates a transaction pool on an online DigitalOcean PostgreSQL cluster. After a lost reply, `Supplier::made` looks up the order on that cluster and refuses a different database, login or mode.

`Pool::record` identifies the pool by cluster, order, mode and login. A change or removal refuses a pool that has switched mode or login. `Supplier::change` resizes the pool or moves it from `previous_database` to the requested database. A retry accepts the requested database if the move already took effect.

## [06]-[PERMISSIONS]

| [INDEX] | [SUPPLIER]     | [CREDENTIAL_NEEDS]                                                                             |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `aws`          | Describe, create, restore, modify, delete and tag in RDS. For offers `pricing:GetProducts`     |
|  [02]   | `aws`          | For a password that RDS draws, `secretsmanager:GetSecretValue` and the right to create secrets |
|  [03]   | `azure`        | Contributor on the resource group, and Reader on the subscription to list servers              |
|  [04]   | `google`       | Cloud SQL Admin on the project                                                                 |
|  [05]   | `digitalocean` | All `database` scopes with `database:view_credentials`, and `tag:create` to adopt a server     |
