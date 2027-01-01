# [MANAGED_DATABASES]

`zirbana-managed-databases` orders, resizes, copies, restores and removes database servers at AWS, Azure, Google Cloud, DigitalOcean and Neon through one interface. It runs PostgreSQL at each of them, and Valkey at DigitalOcean.

No operation was ever sent to a real account. Try an order, a restore and a removal in an account of your own before you depend on them.

## [01]-[ORDER]

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-managed-databases = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Order a PostgreSQL server that one Droplet can reach, and wait until it accepts connections:

```rust
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Team;
use zirbana_managed_databases::servers::{Capacity, Engine, Origin, Request, Route, Source};
use zirbana_managed_databases::{Access, ServerClient};

pub async fn order(token: &str, droplet: &str, owner: Uuid, earlier: Option<Duration>) -> Result<Access, ProviderError> {
    let team = Arc::new(Team::connect(token, Some("fra1"))?);
    let capacity = Capacity { size: "db-s-2vcpu-4gb".to_owned(), nodes: None, storage_bytes: None, suspend_timeout: None };
    let sources = BTreeSet::from([Source::Machine(droplet.to_owned())]);
    let request = Request {
        name: "orders",
        origin: Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: None },
        capacity: &capacity,
        network: None,
        sources: Some(&sources),
        expires_at: None,
    };
    let server = ServerClient::order(team, &request, owner, earlier, Duration::from_mins(30)).await?;
    server.administrator(Route::Private).await
}
```

Draw `owner` once for each order, and store it with the time before you call. After an interruption, call with the same `owner` and the time that passed as `earlier`. The server is tagged with it, so `order` [finds the server](../../cloud/accounts/README.md#04-orders) and buys no second one. Billing begins when the supplier accepts the order.

`Access` has what a client of the server needs: endpoint, transport, login and database. Create databases and roles with [`zirbana-postgres`](../postgres/README.md).

## [02]-[SUPPLIERS]

Each supplier is a feature, and none is on by default.

| [INDEX] | [SUBJECT]           | [AWS]                | [AZURE]                 | [GOOGLE]             | [DIGITALOCEAN]       | [NEON]              |
| :-----: | :------------------ | :------------------- | :---------------------- | :------------------- | :------------------- | :------------------ |
|  [01]   | Service             | RDS                  | Flexible Server         | Cloud SQL            | Managed Databases    | Branch of a project |
|  [02]   | Account             | `aws::Account`       | `azure::Subscription`   | `google::Project`    | `digitalocean::Team` | `neon::Account`     |
|  [03]   | Administrator       | Yours, or from RDS   | Yours, required         | `postgres`           | Drawn by supplier    | Drawn by supplier   |
|  [04]   | `sources`           | Security groups      | IPv4 networks           | Public IPv4 networks | IPv4, Droplets, tags | Networks and ranges |
|  [05]   | `sources` is `None` | VPC's default group  | Closed                  | Closed               | Refused              | Open to everyone    |
|  [06]   | Restore to a time   | Source must exist    | To 5 days after removal | Source must exist    | Source must exist    | Source must exist   |
|  [07]   | After removal       | Final snapshot stays | Restorable for 5 days   | Final backup stays   | Backups are deleted  | Project for 7 days  |

- Cloud SQL leaves `postgres` without a password when you state none. Set one before you connect
- Orders leave out what their supplier takes only from a running server, such as `sources` at Azure
- `ServerClient::order` adds what an order left out once the server is ready. `Request::change` holds it for a caller that orders through `Supplier`
- Every supplier runs PostgreSQL, and DigitalOcean runs Valkey too. A server of any other engine can be read and changed, and not ordered
- `Request::network` puts a server on a private network. At Azure, such a server has no firewall
- Azure reads `0.0.0.0/32` among the `sources` as every service inside Azure, as its own firewall rules do
- Neon orders a server with a project of its own, and a copy as a branch in the project of its source. Server IDs name project and branch
- Names at Neon end with the UUID of their owner, which nothing else there records. Keep it when you rename a project or branch by hand
- Neon takes a range of compute units as `size`, such as `0.25-2`. `suspend_timeout` says how long they run without use. Other suppliers refuse it
- `Capacity::nodes` counts the computes of a Neon server: one that writes, and read replicas of its size. `Request::change` adds those after an order
- `sources` belong to a whole project at Neon, and only its Scale plan can restrict them. With `Terms::admits`, an offer says so for the other plans
- With an empty set of `sources`, Neon blocks public connections
- Neon copies with an end are refused other `sources`, as these would shut out whoever uses the source of the copy
- Neon branches without an end change `sources` for their whole project, as they serve in place of their source after a restore
- In a Neon project that restricts its protected branches alone, a copy is open to every address
- DigitalOcean clusters without sources are open to every address. State their sources, or `Source::EVERYONE` alone to leave them open

`dyn DatabaseService` has every operation of `dyn Supplier<Server>`. `review` says whether a supplier can take an order, without a call to it. Ask it for a plan. `order` asks it too, so an order it refuses for that reason was never sent. `compare` answers the same for a change.

What the suppliers differ in is stated once, in `Capabilities`: the engines they run, who keeps the password of the administrator, whether `sources` can name networks, nobody at all or everybody beside others, on how many nodes a server runs, whether you size the storage, and whether compute stops without use.

`DatabaseService::offer` returns price, versions and storage of a size before you order it. `notes` records missing information and `restrictions` gives reasons an order can fail. State in `Terms::oldest_major` the first version your program works with, and an older one is a restriction.

`Offer::estimate` holds the public prices of one node, with a `Gap::Omitted` for each part the supplier's list leaves out:
- DigitalOcean lists the storage of a PostgreSQL plan beside it, by the GiB
- DigitalOcean's price list does not name the size, so a plan is found by processor, memory and vCPUs
- Cloud SQL adds up vCPUs and memory of a custom, Enterprise Plus N, C4 or C4D size. Other sizes have no price
- Cloud SQL bills storage and a standby beside them, and does not say which tiers can have a standby
- Azure lists some sizes whole and others by the vCore of their series
- Neon publishes its plans' prices and limits in a [document](https://neon.com/pricing.md) for people. Offers have those of the organization's plan
- Compute at Neon has the price of the largest size it scales to, and costs less while it runs smaller or is suspended

`Offer::default_major` is the version that an order without one gets. Neon states its versions in its [API document](https://neon.com/api_spec/release/v2.json) and has PostgreSQL 19 in some regions only. The API does not say in which.

## [03]-[CHANGES]

`Change` holds everything that should be true of the server. `change` of a `Supplier` or a `ServerClient` sends part after part until the server has all of it, such as the firewall before the size at Azure. It sends nothing to a server that already has it. `Change::lacking` answers with the part of a change that a server still lacks, and with every source it will admit in place of a `SourceChange`. The [accounts package](../../cloud/accounts/README.md#03-operations) explains how to record, adopt and list servers, and what to do after a lost reply.

- `sources` takes `SourceChange::Replace` with the whole set, or `Adjust` with the sources to admit and to withdraw
- `Adjust` keeps the sources that others add meanwhile, also when a lost request goes out again
- `capacity` changes at once and not in a maintenance window. Expect sessions to end while the server restarts
- Storage only grows. A smaller number is left out without an error
- At DigitalOcean, `Source::EVERYONE` stands alone in `sources`. An open cluster has no other rule
- `Replace` closes the server to each source you leave out
- `administrator` says who holds the password of the administrator, which RDS can take over from you
- `expires_at` records when a server ends. Nothing removes it at that time, and its [removal](#04-restore_and_remove) then leaves no backup

## [04]-[RESTORE_AND_REMOVE]

Restoring creates another server and leaves the source as it is. Order it with `Origin::Restored`, at a `Point::Backup` with an ID from `DatabaseService::backups`, at a `Point::Time`, or at `Point::Latest` for its present data. The new server has the data, version and logins of its source, and the size you state.

- Azure restores with the storage of the source and without a standby. `Request::change` adds both afterwards
- RDS can restore a retained snapshot after source removal
- Use [`issue_administrator`](#051-one_server) of a `ServerClient` for a login of the restored server
- RDS restores with the parameter group, storage type and IAM setting of the source while that one exists
- Snapshots of a removed RDS instance get the defaults
- Azure restores with default server parameters, so preloaded libraries and allowed extensions are missing
- [`CopyOrder`](#041-copies) sets these parameters again and restarts the server if they need it
- DigitalOcean restores in the selected region with the source engine
- Omit `sources` to copy DigitalOcean firewall rules. Supply replacement rules when DigitalOcean cannot report the originals
- Cloud SQL returns to a time by cloning, and refuses a time its log does not reach before anything is ordered
- Cloud SQL clones keep the engine, region and network of their source, and start with its size and `sources`
- Whoever reaches the source of a clone reaches the clone too, until `Request::change` is sent
- Cloud SQL names a clone `<name>-<owner UUID>`, as it starts with the labels of its source. `Submission::id` holds that name
- Cost reports of Google read `owning-request`, which names the owner of the source on a clone until a change of `expires_at` or an adoption labels it
- For a server you removed at Azure, pass the time of removal as `Point::Time`
- Neon returns to a time within the history its project keeps, which is `Server::retention`, and lists no backups
- Neon keeps a server while branches share its data. Remove those first. With the first server of a project, the project goes

`Supplier::remove` deletes the server with its data. Copy what you need out of a DigitalOcean server first, as nothing of it stays. RDS bills the snapshot `final-<request ID>` until you delete it. Replicas are removed without a copy. RDS can take no snapshot of some failed servers, and keeps their automated backups instead. A server with an `expires_at` is removed with its backups and without a final one, at every supplier.

### [04.1]-[COPIES]

`CopyOrder::prepare` states a server with the data, size, settings and access rules of another one, which stays until you remove it. A copy with an end has a single node and no backups, and its removal leaves none. An order never changes its source.

```rust
let sources = Some([Source::Network(public_address().await?)].into());
let order = CopyOrder { sources, ..CopyOrder::prepare(&source, Point::Latest, Some(expires_at)).await? };
println!("{}", order.copying);
let copy = ServerClient::order(Arc::clone(&source.service), &order.request("preview"), owner, None, Duration::from_hours(1)).await?;
let copied = order.complete(ServerClient { password: source.password.clone(), ..copy }, request, Duration::from_hours(1)).await?;
connect(&copied.administrator).await?;
order.discard(&*source.service, &copied.client.reference, request, Duration::from_mins(30)).await?;
```

- Store the order before you send it. After an interruption, order with the same `owner` to get the copy it bought
- `complete` and `discard` can be repeated
- `prepare` refuses a time the source has no log for, and a backup that the source does not have or that is not ready yet
- `source` is the [`ServerClient`](#051-one_server) of the server you copy
- `prepare` refuses a replica at Azure and Cloud SQL
- `prepare` refuses a server that names no administrator, or whose `password` only you hold and do not state. Nobody could sign in to its copy
- `prepare` refuses a copy that has an end at RDS and Neon, which cannot copy it again
- `prepare` refuses an end in the past. Where a supplier keeps no copy that long, `expires_at` of the order says when it ends earlier
- Change `capacity` and `sources` by struct update before you store the order
- `complete` waits for the server, sets size, `sources`, parameters and expiry, and returns an administrator login of the copy alone
- Nobody else should use the copy before `complete` returns. Azure and Cloud SQL give its administrator the `password` of the client you pass
- `Copied::cutoff` reaches from the earliest to the latest time the data can be from

`CopyOrder::copying` says before the order how the supplier copies, from `DatabaseService::copying`:
- `method` is a branch that shares storage with its source, a clone with its own disk or a restore that writes all data again
- `billing` says for how long you pay: in which steps, for how long at least and whether its creation counts
- `lifetime` is the longest a copy with an end may live, and `recoverable` how long the supplier can bring a removed one back
- Neon ends a branch with an end after its `lifetime` at the latest, also when its `Request` states a later one

| [INDEX] | [SUPPLIER]   | [METHOD]                                                   | [BILLED]                                                   |
| :-----: | :----------- | :--------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | AWS          | Restore                                                    | By the second, 10 minutes at least                         |
|  [02]   | Azure        | Restore                                                    | By the second. Removed copies can come back for 5 days     |
|  [03]   | Google       | Clone of present data in the source's zone, else a restore | By the second                                              |
|  [04]   | DigitalOcean | Restore                                                    | Each started hour                                          |
|  [05]   | Neon         | Branch, within a second at any size                        | Started hours of branches beyond the plan, running compute |

RDS bills a restore to a time also while it makes the copy.

| [INDEX] | [SUPPLIER]   | [DATA_AS_OF]                            | [REACHES_IT_BEFORE_COMPLETE]                 |
| :-----: | :----------- | :-------------------------------------- | :------------------------------------------- |
|  [01]   | AWS          | Second before the last log RDS uploaded | Security groups you give, else of the source |
|  [02]   | Azure        | Up to five minutes before `prepare`     | Nobody                                       |
|  [03]   | Google       | Between `prepare` and its creation      | Whoever reaches the source                   |
|  [04]   | DigitalOcean | Between newest backup and its creation  | `sources`                                    |
|  [05]   | Neon         | Between `prepare` and its creation      | Whoever reaches its project                  |

Keys for Neon reach a whole project. To hand copies to people who may not read the source, order an empty server for them, branch it once for each archive you load, and branch that archive for each copy:

```rust
let empty = Origin::Empty { engine: Engine::Postgres, version: None, administrator: None };
servers.create(Request { name: "copies", origin: empty, ..request.clone() }, copies).await?;
let archive = Origin::Restored { server: &copies_id, point: &Point::Latest };
servers.create(Request { name: "archive", origin: archive, ..request }, loaded).await?;
```

`Server::parent` names the server a branch shares its data with, so an archive that no server names as its parent has no copy left. Neon would also make an archive a root of its own, which holds 3 GB at most on the Launch plan. A branch of an empty server has no such limit.

Logins of the source other than the administrator work on the copy. Replace them over SQL before you publish it. A Cloud SQL clone of a logical replication subscriber connects to the publisher of its source at once.

## [05]-[CONNECTIONS]

`Server::endpoint` selects the public or private endpoint, or the one with a host you name. `DatabaseService::trust` says how to trust it. `Trust::Authority` signs more than one server, so check the name in the certificate too, as with `verify-full`. RDS and DigitalOcean have one, and Cloud SQL with a shared or customer-managed authority. `Trust::Server` signs this server alone, as Cloud SQL does by default, and proves by itself which server answers. Azure, Neon and DigitalOcean's Advanced Edition use public authorities.

`Server::administrator` names user and database of the administrator, and who has the password. `administrator` of a `ServerClient` returns the login with all it takes to connect. Azure and Cloud SQL never return a password, so state yours with `ServerClient { password, ..client }`. `order` takes it from the request. `identity` does the same for a role of the database and the identity of your account, without a password you hold.

| [INDEX] | [SUPPLIER]   | [ADMINISTRATOR]                         | [IDENTITY]                                |
| :-----: | :----------- | :-------------------------------------- | :---------------------------------------- |
|  [01]   | AWS          | From Secrets Manager, if RDS manages it | IAM token of 15 minutes                   |
|  [02]   | Azure        | You hold the password                   | Token of Microsoft Entra ID               |
|  [03]   | Google       | You hold the password                   | Access token of the account you use       |
|  [04]   | DigitalOcean | Reported by the supplier                | Refused, as clusters take passwords alone |
|  [05]   | Neon         | Reported by the supplier                | Refused, as roles take passwords alone    |

Projects that this library orders at Neon keep the passwords of their roles. In one that keeps none, each administrator login resets the password, which ends every session of the server. A login to a server without a recorded owner is refused there and changes nothing.

Create the role of an `identity` in the database and give it its rights first, as no supplier does that for you.

### [05.1]-[ONE_SERVER]

`ServerClient` holds a server with the account that has it, the reference you record and what was last observed. `order` buys the server, and `open` reads it by its reference and answers `None` once it is gone. `administer` does your work while this computer can reach the server as its administrator:

```rust
let tasks = TaskTracker::new();
let Some(client) = ServerClient::open(Arc::new(team), &reference).await? else { return Ok(()) };
let within = Duration::from_mins(5);
let (worked, withdrawn) = client.administer(&tasks, Route::Public, within, async |administrator| migrate(administrator).await).await;
tasks.close();
tasks.wait().await;
withdrawn?;
worked
```

- It adds the public IPv4 address of this computer to `sources`. A server that admits the address already stays as it is
- `reach` does the same for an endpoint and an address of your choice, without a login
- Work begins once the server is open to this computer and answers, both within the time you give
- Both return when the address is out again, with the outcome of the work and that of the withdrawal, which keeps what others admitted meanwhile
- Work begins at once where the supplier does not say who reaches the server, as with a private one at Azure
- Dropping the call withdraws the address in a task of your tracker
- Wait for the tracker before the runtime ends, and a cancelled command leaves nothing open
- Withdrawals that fail are logged with server and address. After a crash, the address stays until the next change of `sources`
- `firewall` names another server whose sources admit this computer. `CopyOrder::complete` sets it at Neon, where copies share their project's
- RDS admits security groups alone, and a server without a recorded owner is never changed. Work then begins at once
- `issue_administrator` gives the administrator a new login. Azure and Cloud SQL take the `password` of the client for it
- `divide_pools` leads to its [connection pools](#06-connection_pools)

### [05.2]-[ENDPOINTS]

`ServerClient::find` leads from a host or a Cloud SQL connection name to the server in an account, with the reference to record. A name of your own leads to the server whose address it has. `None` means that no server of the account has that name, among those of its region if you open an AWS account with one. `ServerName::parse` reads supplier, region and account from the name alone, before you sign in anywhere:
- RDS hosts name the region, and Cloud SQL connection names the project and region
- Neon hosts name the region, with or without their pooler
- Azure and DigitalOcean hosts, and DNS names of Cloud SQL, name the supplier without its account

## [06]-[CONNECTION_POOLS]

Divide the connections a server has for pools among the logins of all apps, then ask for the pool of each login:

```rust
const SHOP: NonZero<u32> = NonZero::new(20).unwrap();
const BLOG: NonZero<u32> = NonZero::new(10).unwrap();
let allotments = [Allotment { user: "shop_next", others: vec!["shop"], size: SHOP }, Allotment { user: "blog", others: vec![], size: BLOG }];
let pools = client.divide_pools(Route::Public, &allotments, &["former_app"], 30).await?;
let Some(PooledDatabase { endpoint, database }) = pools.serve("shop_next", "orders").await? else { return Ok(()) };
```

`serve` returns host, port and database name that pool one login, and `None` where the supplier has no pooler, so the program pools its connections itself. Neon has another host that pools every login, and `divide_pools` changes nothing there. At DigitalOcean, each login gets a pool of its own, which `serve` creates or leads to another database. `Server::endpoint` never leads to a pooler, and `Server::pooler` always does.

Pools of a DigitalOcean cluster share a fixed number of connections, which you state last, and it refuses a pool that asks for more than the others leave:
- `Allotment::size` is what the logins of one app get together. `divide_pools` scales the sizes to what the pools of logins you do not name leave
- It sets every pool that exists to its part and shrinks before it widens, so `serve` finds the connections for a new pool
- While a password is replaced, the earlier and the next login work at once. Name the one you serve as `user`, and the earlier one among `others`
- `others` share the allotment while they have a pool
- Logins whose app is about to go stand in the third argument. Their pools give way to the others and never grow
- `serve` refuses a login for which nothing is left
- `close_pools` removes the pools of logins. Divide again afterwards to give their connections to the others

`DatabaseService::pools` answers with a `Supplier<Pool>` for one cluster, which lists, creates and removes single pools. A pool is found by a name that follows from cluster and login. When somebody gave that pool to another login or mode, `serve` and `close_pools` refuse it with `Refusal::Replaced`. Another database or size is set back.

## [07]-[PERMISSIONS]

| [INDEX] | [SUPPLIER]     | [CREDENTIAL_NEEDS]                                                                             |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `aws`          | Describe, create, restore, modify, delete and tag in RDS. For offers `pricing:GetProducts`     |
|  [02]   | `aws`          | For a password that RDS draws, `secretsmanager:GetSecretValue` and the right to create secrets |
|  [03]   | `azure`        | Contributor on the resource group, and Reader on the subscription to list servers              |
|  [04]   | `google`       | Cloud SQL Admin on the project                                                                 |
|  [05]   | `digitalocean` | All `database` scopes with `database:view_credentials`, and `tag:create` to adopt a server     |
|  [06]   | `neon`         | API key of an organization, or of one of its admins                                            |
