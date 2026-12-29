# [MANAGED_DATABASES]

`zirbana-managed-databases` orders, resizes, copies, restores and removes database servers at AWS, Azure, Google Cloud and DigitalOcean through one interface. It runs PostgreSQL at all four, and Valkey at DigitalOcean.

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
use zirbana_managed_databases::servers::{Access, Capacity, Connection, Engine, Origin, Principal, Request, Route, Server, Source};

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
        expires_at: None,
    };
    if servers.recover(&request, owner).await?.is_none() {
        servers.create(request, owner).await?;
    }
    loop {
        match servers.read(Lookup::Owner(owner)).await? {
            Some(server) if server.ready => break Ok(team.connection(&server, Route::Private, Some(Principal::Administrator)).await?),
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

| [INDEX] | [SUBJECT]           | [AWS]                    | [AZURE]                    | [GOOGLE]                | [DIGITALOCEAN]          |
| :-----: | :------------------ | :----------------------- | :------------------------- | :---------------------- | :---------------------- |
|  [01]   | Service             | RDS                      | Flexible Server            | Cloud SQL               | Managed Databases       |
|  [02]   | Account             | `aws::Account`           | `azure::Subscription`      | `google::Project`       | `digitalocean::Team`    |
|  [03]   | Administrator       | Yours, or drawn by RDS   | Yours, required            | `postgres`              | Drawn by the supplier   |
|  [04]   | `sources`           | Security groups          | IPv4 networks              | Public IPv4 networks    | IPv4, Droplets, tags    |
|  [05]   | `sources` is `None` | Default group of the VPC | Closed                     | Closed                  | Open to every address   |
|  [06]   | Restore to a time   | While the source exists  | Until 5 days after removal | While the source exists | While the source exists |
|  [07]   | After removal       | Final snapshot stays     | Restorable for 5 days      | Final backup stays      | Backups are deleted     |

- Cloud SQL leaves `postgres` without a password when you state none. Set one before you connect
- An order leaves out what its supplier takes only from a running server, such as `sources` at Azure. Send `Request::change` once the server is ready. It leaves out what already holds
- Every supplier runs PostgreSQL, and DigitalOcean runs Valkey too. A server of any other engine can be read and changed, and not ordered
- `Request::network` puts a server on a private network. At Azure, such a server has no firewall

`offers::Catalog::offer` returns price, versions and storage of a size before you order it. `notes` records missing information and `restrictions` gives reasons an order can fail.

`Offer::estimate` holds the public prices of one node, with a warning for each part the supplier's list leaves out:
- DigitalOcean lists the storage of a PostgreSQL plan beside it, by the GiB. Its price list does not name the size, so a plan is found by processor, memory and vCPUs
- Cloud SQL adds up vCPUs and memory of a custom, Enterprise Plus N, C4 or C4D size. Other sizes have no price. It bills storage and a standby beside them and does not say which tiers can have one
- Azure lists some sizes whole and others by the vCore of their series

## [03]-[CHANGES]

`Supplier::change` sends a change only if the server differs from it. The [accounts package](../../cloud/accounts/README.md#03-operations) explains how to record, adopt and list servers, and what to do after a lost reply.

`Change` holds everything that should be true of the server, and the supplier gets it in as few requests as it allows.

- `capacity` changes at once and not in a maintenance window. Expect sessions to end while the server restarts
- Storage only grows. A smaller number is left out without an error
- At DigitalOcean, `Source::EVERYONE` stands alone in `sources`. An open cluster has no other rule
- `sources` replaces the whole set, so a source you leave out loses its access
- `expires_at` records when a server ends. Nothing removes it at that time, and its [removal](#04-restore_and_remove) then leaves no backup

## [04]-[RESTORE_AND_REMOVE]

Restoring creates another server and leaves the source as it is. Order it with `Origin::Restored`, at a `Point::Backup` with an ID from `Access::backups`, at a `Point::Time`, or at `Point::Latest` for its present data. The new server has the data, version and logins of its source, and the size you state.

- Azure restores with the storage of the source and without a standby. `Request::change` adds both afterwards
- RDS can restore a retained snapshot after source removal
- Use `issue_administrator` of `dyn Access` for a login of the restored server. RDS and DigitalOcean draw its password, Azure and Cloud SQL take yours
- DigitalOcean restores in the selected region with the source engine
- Omit `sources` to copy DigitalOcean firewall rules. Supply replacement rules when DigitalOcean cannot report the originals
- Cloud SQL returns to a time by cloning, and refuses a time its log does not reach before anything is ordered
- A Cloud SQL clone keeps the engine, region and network of its source. It starts with the size and `sources` of the source too, so whoever reaches the source reaches the clone until `Request::change` is sent
- Cloud SQL names a clone `<name>-<owner UUID>`, as it starts with the labels of its source. `Submission::id` holds that name
- Cost reports of Google read `owning-request`, which names the owner of the source on a clone until a change of `expires_at` or an adoption labels it
- For a server you removed at Azure, pass the time of removal as `Point::Time`

`Supplier::remove` deletes the server with its data. Copy what you need out of a DigitalOcean server first, as nothing of it stays. RDS bills the snapshot `final-<request ID>` until you delete it. Replicas are removed without a copy. RDS can take no snapshot of some failed servers, and keeps their automated backups instead. A server with an `expires_at` is removed with its backups and without a final one, at every supplier.

### [04.1]-[COPIES]

`CopyOrder` gives a preview or a test a server with the data of another one, and removes it again. It never changes the source.

```rust
let sources = Some([Source::Network(public_address().await?)].into());
let order = CopyOrder::prepare(&team, &source, Point::Latest, sources, expires_at).await?;
servers.create(order.request("preview"), owner).await?;
// Record the reference of the server you now find
let copy = order.complete(&team, &reference, &password, request, Duration::from_hours(2)).await?;
connect(&copy.connection).await?;
order.discard(&team, "preview", owner, request, Duration::from_mins(30)).await?;
```

- Store the order before you send it. `complete` can be repeated after an interruption, and `discard` finds the copy by its order and owner
- `complete` waits for the server, sets size, `sources` and expiry, and returns an administrator login of the copy alone. Nobody else should use the copy before that
- `Cutoff` holds the earliest and latest time the data can be from
- The copy has one node, the size and storage of its source and no automated backups. Change `capacity` before you store the order to choose another size
- No supplier shares storage between a server and its copy. You pay for a whole server until you remove it

| [INDEX] | [SUPPLIER]   | [DATA_AS_OF]                            | [REACHES_IT_BEFORE_COMPLETE]                 |
| :-----: | :----------- | :-------------------------------------- | :------------------------------------------- |
|  [01]   | AWS          | Second before the last log RDS uploaded | Security groups you give, else of the source |
|  [02]   | Azure        | Up to five minutes before `prepare`     | Nobody                                       |
|  [03]   | Google       | Between `prepare` and its creation      | Whoever reaches the source                   |
|  [04]   | DigitalOcean | Between newest backup and its creation  | `sources`                                    |

Logins of the source other than the administrator work on the copy. Replace them over SQL before you publish it. A Cloud SQL clone of a logical replication subscriber connects to the publisher of its source at once.

A Cloud SQL clone takes minutes while account and source have the same zone, or the account names none. Any other zone copies through a backup.

## [05]-[CONNECTIONS]

`Access::connection` returns an endpoint and how to trust it: by a certificate authority, or by the public ones at Azure and in DigitalOcean's Advanced Edition. `Route` selects the public or private endpoint, or the one with a host you name. `Principal` adds a login, and `None` leaves it out.

| [INDEX] | [SUPPLIER]   | [ADMINISTRATOR]                         | [IDENTITY]                                |
| :-----: | :----------- | :-------------------------------------- | :---------------------------------------- |
|  [01]   | AWS          | From Secrets Manager, if RDS manages it | IAM token of 15 minutes                   |
|  [02]   | Azure        | You hold the password                   | Token of Microsoft Entra ID               |
|  [03]   | Google       | You hold the password                   | Access token of the account you use       |
|  [04]   | DigitalOcean | Reported by the supplier                | Refused, as clusters take passwords alone |

`Principal::Identity` names a role of the database. Create it there and give it its rights first, as no supplier does that for you.

### [05.1]-[THIS_COMPUTER]

`admission::Opening` lets the computer it runs on reach a server, and withdraws that again:

```rust
let mut opening = Opening::start(Arc::new(team), &reference, &server, &connection.endpoint, None);
let worked = async {
    opening.ready(Duration::from_mins(5)).await?;
    administer(&connection).await
}
.await;
opening.close().await?;
worked
```

- It adds the public IPv4 address of this computer to `sources`, or the one you pass. A server that admits the address already stays as it is
- `ready` waits until the server answers. `close` returns once the address is out again, and keeps what others admitted meanwhile. It fails and changes nothing when the supplier does not say who reaches the server
- Dropping it withdraws the address in the background, so a cancelled task leaves nothing open while the runtime lives. After a crash the address stays until the next change of `sources`
- RDS admits security groups alone, and a server without a recorded owner is never changed. `ready` then returns at once

### [05.2]-[ENDPOINTS]

`endpoints::Located::find` leads from a host or a Cloud SQL connection name to the server in an account, with its owner. `None` means that no server of the account reports that name. `ServerName::parse` reads supplier, region and account from the name alone, before you sign in anywhere:
- RDS hosts name the region, and Cloud SQL connection names the project and region
- Azure and DigitalOcean hosts, and DNS names of Cloud SQL, name the supplier without its account

## [06]-[CONNECTION_POOLS]

`Supplier<Pool>` creates a transaction pool on an online DigitalOcean PostgreSQL cluster. `Access::pools` returns the pools of an account, or `None` where the supplier has none. `pools::reconcile` brings the pool of one login to its database and size, whether it exists or not, and returns it once both hold.

The pools of a cluster share a fixed number of connections, and DigitalOcean refuses a pool that asks for more than the others leave. Call `pools::allot` before you create or enlarge any. It takes the size each login should get and the `total` they may use together, subtracts the pools of all other logins, scales the sizes to what is left and shrinks the pools that hold more. It returns the sizes, or `None` if nothing is left. Then create or enlarge the pools in any order.

After a lost reply, `Supplier::recover` looks up the order on that cluster and refuses a different database, login or mode.

`Pool::record` identifies the pool by cluster, order, mode and login. A change or removal refuses a pool that has switched mode or login. `Supplier::change` resizes the pool or moves it from `previous_database` to the requested database. A retry accepts the requested database if the move already took effect.

## [07]-[PERMISSIONS]

| [INDEX] | [SUPPLIER]     | [CREDENTIAL_NEEDS]                                                                             |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `aws`          | Describe, create, restore, modify, delete and tag in RDS. For offers `pricing:GetProducts`     |
|  [02]   | `aws`          | For a password that RDS draws, `secretsmanager:GetSecretValue` and the right to create secrets |
|  [03]   | `azure`        | Contributor on the resource group, and Reader on the subscription to list servers              |
|  [04]   | `google`       | Cloud SQL Admin on the project                                                                 |
|  [05]   | `digitalocean` | All `database` scopes with `database:view_credentials`, and `tag:create` to adopt a server     |
