# [MANAGED_DATABASES]

`zirbana-managed-databases` orders, resizes, restores and removes database servers at AWS, Azure, Google Cloud and DigitalOcean through one interface. It runs PostgreSQL at all four, and Valkey at DigitalOcean.

No operation was ever sent to a real account. Tests run against simulated suppliers, so try an order, a restore and a removal in an account of your own before you depend on them.

## [01]-[ORDER]

```toml
[dependencies]
tokio = { version = "1", features = ["time"] }
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-managed-databases = { version = "0.0.0", features = ["digitalocean"] }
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

Draw `owner` once for each order and store it before you call. Servers are tagged with it, so the same call after an interruption finds the server and buys no second one. `create` returns when the supplier has accepted the order, and billing begins. The server takes minutes until `ready`, and longer when it restores a large backup. Its `failure` is set once it will not get there by itself. DigitalOcean documents no such state for an order that fails, so limit that wait yourself.

`Connection` holds the endpoint, a database to connect to and the certificate authority. Without an authority, the certificate chains to a public root. It holds a login only where the supplier keeps one, at DigitalOcean and for a password that RDS drew. Create databases and roles with [`zirbana-postgres`](../postgres/README.md).

## [02]-[SUPPLIERS]

Each supplier is a feature, and none is on by default. They differ in what a team can lose or leave open:

| [INDEX] | [SUBJECT]       | [AWS]                    | [AZURE]                  | [GOOGLE]           | [DIGITALOCEAN]           |
| :-----: | :-------------- | :----------------------- | :----------------------- | :----------------- | :----------------------- |
|  [01]   | Account         | `aws::Account`           | `azure::Subscription`    | `google::Project`  | `digitalocean::Team`     |
|  [02]   | Service         | RDS                      | Flexible Server          | Cloud SQL          | Managed Databases        |
|  [03]   | Administrator   | Yours, or drawn by RDS   | Yours, required          | `postgres`         | Drawn by the supplier    |
|  [04]   | Nodes           | 1 or 2                   | 1 or 2                   | 1 or 2             | As the size offers       |
|  [05]   | `sources`       | Security groups          | IPv4 networks            | Networks           | Networks, Droplets, tags |
|  [06]   | None stated     | Default group of the VPC | Closed                   | Closed             | Open to every address    |
|  [07]   | Restore to time | While the source exists  | Yes                      | No                 | While the source exists  |
|  [08]   | After removal   | Final snapshot stays     | Restorable for five days | Final backup stays | Backups are deleted      |

- RDS draws a password when you state no administrator, and keeps it in Secrets Manager
- Cloud SQL leaves `postgres` without a password when you state none. Set one before you connect. It needs a stated version
- Azure refuses `sources` in the order. Send `Change::Admit` once the server is ready. A server on a private network has no firewall
- Empty `sources` close a server at Azure and Google. RDS and DigitalOcean refuse it, as they cannot close one
- DigitalOcean servers without rules read as `0.0.0.0/0`
- `Request::network` puts a server on a private network. At RDS it is a subnet group, at Azure a delegated subnet with its DNS zone
- RDS gets 20 GiB when you state no storage. Elsewhere the supplier chooses
- Every supplier runs PostgreSQL, and DigitalOcean runs Valkey too. A server of any other engine can be read and changed, and not ordered

## [03]-[CHANGES]

`Supplier::change` reads the server, compares it, and sends the change only if it differs. Pass what you recorded, the identity and the owner. The [accounts package](../../cloud/accounts/README.md#03-operations) explains how to record, adopt and list servers, which works here as for a machine.

- `Change::Resize` starts at once and not in a maintenance window. Expect sessions to end while the server restarts
- It never shrinks storage. A smaller number is left out, and a standby stays when `nodes` is `None`
- `Change::Admit` replaces the whole set of `sources`. Azure opens new rules before it closes old ones, so an interruption leaves both
- Servers busy with an earlier change refuse the next one. Read them until they are `ready`

When a reply is lost, `ProviderError::rejected` is false and the supplier may have done the work:

| [INDEX] | [LOST_REPLY_OF] | [WHAT_TO_DO]                                                                             |
| :-----: | :-------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `create`        | Ask `made` with the same request and owner. If it finds nothing, send the order again    |
|  [02]   | `change`        | Send it again. It does nothing if the server has the change, and is refused during it    |
|  [03]   | `remove`        | Send it again with the same request ID. It does nothing once the server is gone or going |

Suppliers accept a name once, so an order repeated under its name buys no second server.

## [04]-[RESTORE_AND_REMOVE]

Restoring creates another server and leaves the source as it is. Order it with `Origin::Backup` and an ID from `Access::backups`, or with `Origin::Time`. It has data, version and logins of its source, and the size you state.

- Google and RDS list the backups of a server that is gone, so its final copy can be restored
- For a server removed at Azure, pass `Origin::Time` with the time of removal, within five days
- At Azure, a restored server starts with the storage of its source and without standby. Resize it afterwards
- At DigitalOcean, the copy gets the `sources` of its source unless you state others
- Cloud SQL refuses to restore over a server that exists, as that would replace its data

`Supplier::remove` deletes the server with its data. RDS names the final snapshot `final-<request ID>`, and you pay for it until you delete it. RDS cannot copy a server that failed or is still being created, and keeps its automated backups instead. Replicas are removed without a copy. Copy what you need out of a DigitalOcean server first, as nothing of it stays.

## [05]-[POOLS_AND_OFFERS]

DigitalOcean has connection pools for PostgreSQL. `Supplier<Pool>` creates one in transaction mode for a server, database and user. Its size is the one thing you can change. Pools take no tag, and their name holds the owner instead. `pools::held` lists the pools of one server.

`offers::Catalog::offer` describes a size before you order it: versions, zones, storage, extensions and price of one node. Suppliers leave gaps, which `Offer::warnings` names. Cloud SQL lists neither price nor zones.

## [06]-[PERMISSIONS]

| [INDEX] | [SUPPLIER]     | [CREDENTIAL_NEEDS]                                                                                               |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | `aws`          | Describe, create, restore, modify, delete and tag in RDS, `secretsmanager:GetSecretValue`, `pricing:GetProducts` |
|  [02]   | `azure`        | Contributor on the resource group, and Reader on the subscription to list servers                                |
|  [03]   | `google`       | Cloud SQL Admin on the project                                                                                   |
|  [04]   | `digitalocean` | All `database` scopes with `database:view_credentials`, and `tag:create` to adopt a server                       |

When RDS draws the password, it uses the caller's right to create secrets in Secrets Manager. `pricing:GetProducts` is for offers alone.
