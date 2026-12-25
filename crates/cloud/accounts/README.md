# [PROVIDER_ACCOUNTS]

`zirbana-accounts` signs in to cloud and hosting providers, and gives everything they hold one set of operations: find, take over, create, change, remove. Each operation can be repeated after a crash or a lost reply without buying twice.

Other packages supply the kinds: machines and disks come from [`zirbana-compute`](../compute/README.md), database servers from [`zirbana-managed-databases`](../../databases/managed-databases/README.md). All need the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[TAKE_OVER_A_DISK]

```toml
[dependencies]
futures = "0.3"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
```

This function finds a disk by its name and marks it as yours.

```rust
use std::future::ready;

use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{ProviderError, Recorded, Supplier};
use zirbana_compute::disks::Disk;

pub async fn adopt(token: &str, name: &str, owner: Uuid) -> Result<Option<Recorded>, ProviderError> {
    let team = Team::new(Client::connect(token)?, None);
    let disks: &dyn Supplier<Disk> = &team;
    let named = disks.discover().try_filter(|disk| ready(disk.name.as_deref() == Some(name))).try_next().await?;
    let Some(disk) = named else { return Ok(None) };
    let held = disks.record(disk.identity, Some(owner)).await?;
    disks.adopt(&held).await?;
    Ok(Some(held))
}
```

Store the `Recorded` it returns. Every later change or removal takes it, and is refused when the disk is no longer the one you recorded. It also names the account. Finding nothing counts as gone only with a login of that account, and is a failure with any other. Hostinger names no account, so nothing found counts as gone there.

## [02]-[CREDENTIALS]

Each provider is a feature, and no feature is on by default. Features with a longer name, such as `aws-compute`, are turned on by the package that needs them.

| [INDEX] | [FEATURE]      | [ACCOUNT]                              | [CREDENTIAL]                                                          |
| :-----: | :------------- | :------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | `aws`          | `aws::connect`, `aws::Account`         | Access key, web identity, role to assume, or default chain of the SDK |
|  [02]   | `azure`        | `azure::Client`, `azure::Subscription` | Access token, client secret, workload identity, or `Environment`      |
|  [03]   | `google`       | `google::Client`, `google::Project`    | Service account, external account, Application Default Credentials    |
|  [04]   | `digitalocean` | `digitalocean::Client`, `Team`         | API token                                                             |
|  [05]   | `incus`        | `incus::Client`, `incus::Project`      | Unix socket, or client certificate with its key in PEM                |
|  [06]   | `hostinger`    | `hostinger::Client`                    | API token, which has every right of its user                          |
|  [07]   | `cloudflare`   | `cloudflare::Client`, `Account`        | API token                                                             |

Rights depend on what you do with the account, and each package lists them for its kinds. Connecting asks the provider nothing, so a wrong token shows at the first request. To try one on AWS or DigitalOcean, call `Scope::account`, which asks whose it is.

- `Location` limits an account to a region and zone. Without a region, reads cover the whole account, and orders that need one are refused
- On AWS, reading every region needs `ec2:DescribeRegions`
- `azure::Credential::AccessToken` and session tokens of AWS are never renewed. Others are, before they end
- `cloudflare::Account` can leave its ID out. A request that needs one asks which accounts the token lists, and is refused unless there is exactly one
- `aws::Credential::AssumeRole` assumes the role with the credential of the SDK's default chain

`azure::Credential::Environment` takes the first of these: client secret, workload identity, managed identity, login of the developer tools. On a virtual machine with a managed identity, set `AZURE_TOKEN_CREDENTIALS=prod`, or the identity is passed over. `AZURE_CLIENT_ID` alone selects a user-assigned identity. `AZURE_AUTHORITY_HOST` selects the cloud, unless you pass one to `Client::connect`.

## [03]-[OPERATIONS]

Every kind has these operations at every provider.

| [INDEX] | [OPERATION] | [GUARANTEE]                                                                                  |
| :-----: | :---------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `discover`  | Streams everything at the location, objects of others included                               |
|  [02]   | `read`      | `None` only when the provider says that the object does not exist. Failed reads are errors   |
|  [03]   | `create`    | Sends one order, marked with the UUID you pass, and returns without waiting                  |
|  [04]   | `made`      | Finds what an earlier `create` made for that UUID                                            |
|  [05]   | `adopt`     | Writes your mark on an object that has none. Refuses an object with another mark             |
|  [06]   | `release`   | Marks the object as nobody's, so that any owner can adopt it. Does nothing without your mark |
|  [07]   | `change`    | Compares the object with the change, and sends it only when they differ                      |
|  [08]   | `remove`    | Deletes the object you recorded. Does nothing when it is gone                                |
|  [09]   | `survey`    | Lists every object with its holder, and what your declarations would change. Sends no change |
|  [10]   | `status`    | Says how far an operation is. Any process with the same account can ask                      |

`create`, `adopt`, `release`, `change` and `remove` return a `Submission`. Store it as JSON. When it holds an operation, ask `status` until that is `Finished`, and wait between questions as long as `Looks::after` says. Then `read` until the object is `ready`.

- `ready` means that the provider has finished working on the object. A machine that is off is ready too
- `change` and `remove` send nothing while the provider still works on it, and return no error. Repeat them until `read` shows the result
- `failure` states why an object will never be ready. Remove it yourself
- `Progress::Awaiting` needs a person, as for an unpaid order. `Expired` means that you have to read the object
- Failed regions are errors within the stream of `discover`. `try_next` ends at the first one, `survey` keeps the rest
- `Resource::compare` tells what a change would do to an object you read. `adopt` compares nothing, so look before you adopt

Marks are a tag or label with the key `owning-request`. `change`, `remove` and `adopt` read the object first. They refuse with `Refusal::Replaced` when its ID now belongs to another object, and with `Refusal::Foreign` when the mark is another. `change` and `remove` also refuse a missing mark.

Some objects take no mark, and `Supplier::marks` is false for them. `adopt` then changes nothing at the provider, and nothing there stops a second program from taking the same object. Only your record names the owner.

## [04]-[LOST_REPLIES]

Providers can carry out an order and lose the reply. Take a new UUID for each order, and save it with the request before you call `create`. When `create` fails, ask the error:
- `rejected()` is true -> nothing was made. Remove the cause and order again
- `rejected()` is false -> nobody knows yet. Call `made` with the same request and UUID

When `made` finds the object, continue with it. When it finds nothing, `Supplier::replay` decides:

| [INDEX] | [REPLAY] | [PROMISE]                                                           | [NEXT]                                    |
| :-----: | :------- | :------------------------------------------------------------------ | :---------------------------------------- |
|  [01]   | `Token`  | Provider answers the same UUID with the first object, while `valid` | Send the unchanged request again          |
|  [02]   | `Name`   | Provider refuses a second object of that name                       | Send it again. If refused, call `made`    |
|  [03]   | `Mark`   | Nothing prevents a second object, and `made` finds the first        | Call `made` later, or look at the console |
|  [04]   | `Never`  | Nothing prevents a second object, and nothing finds the first       | Look at the console                       |

`Replay::repeats` answers the same question for the time since your first attempt. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists what each provider offers. These promises come from the documentation of the providers, and no order to a real account has tested them.

Repeat `adopt`, `release`, `change` and `remove` without asking. They read first and send what is missing. [`zirbana-provisioning`](../../infrastructure/provisioning/README.md) does all of this for you and keeps the records.

## [05]-[ADD_A_KIND]

Implement `Resource` for what the object is, and `Kind<Account>` for how one provider lists and orders it. The account then has every operation above for it. This example adds the certificates of DigitalOcean.

```toml
[dependencies]
async-trait = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Fixed, Kind, Observation, Owner, Provider, ProviderError, Replay, Resource, Standing, Submission, Supplier};

#[derive(Debug)]
pub struct Certificate {
    pub domains: Vec<String>,
}

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    state: String,
    dns_names: Vec<String>,
}

impl Resource for Certificate {
    type Request<'input> = &'input str;
    type Change<'input> = Fixed;

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider) -> Standing { Standing::Settled }
}

#[async_trait]
impl Kind<Team> for Certificate {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "certificates", listings: &[("certificates", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Mark;
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Native { id, name, state, dns_names } = Provider::Digitalocean.decode(native)?;
        let owner = Owner::named("certificate", &name);
        let failure = (state == "error").then(|| "the certificate was not issued".to_owned());
        let found = Observation::new(id.clone(), id, owner, state == "verified", Self { domains: dns_names });
        Ok(Observation { name: Some(name), failure, ..found })
    }

    async fn create(team: &Team, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": Owner::name("certificate", owner), "type": "lets_encrypt", "dns_names": [domain] });
        team.post(&["certificates"], body).await
    }
}

pub fn certificates(team: &Team) -> &dyn Supplier<Certificate> { team }
```

Certificates take no tag at DigitalOcean, so the name holds the owner and `MARKS` is false. The operations are as reliable as what you state here:
- `REPLAY` is `Name` unless you state another. Keep that only if the provider refuses a second object of the same name
- `Observation::identity` needs an `immutable` value that no later object gets, such as a UUID or the creation time
- `ready` must be false while the provider still works, or a caller builds on a half made object
- `Kind::id` returns the ID of an order before it is sent, where you choose the name. `made` then reads that ID
- Send orders with `Team::post` or the like. End any other call that writes with `map_err(ProviderError::mutation)`

`mutation` is what makes `rejected` true or false. An error without it counts as rejected, also after a lost reply.

`Kind` works with the accounts of this package. For a part of another object, implement `Supplier` itself, and for an account type of your own also `Scope`. Where one login reaches more than one account, write `Scope::reaches` too. `Provider` is a closed list, so a company it does not name needs a new variant here.

## [06]-[OTHER_REQUESTS]

`http::Client` sends JSON requests to any endpoint of these providers, and the clients of Cloudflare, DigitalOcean and Hostinger are built on it. `Client::hosted` opens one for an HTTPS address, `authorized` adds a fixed token, and `issued` one that is renewed as it ends.

- `get`, `find` and `ask` are repeated up to 3 times after a broken connection, a 408, a 429 or a 5xx
- `write`, `submit` and `delete` are repeated only after a 429, or when no connection was opened
- `send` and `query` return an answer with any status. Call `accepted` or `decode` on it, and `mutation` on the error of a write
- `look_once` runs work that looks once at each host and each issuer of credentials. One that never answered fails each later request with the same `Unreachable`
- Hosts that answered are asked again after a failure. All APIs of Google Cloud count as one host
- Tasks that the work of `look_once` spawns look for themselves

AWS and S3 services can repeat your session token when they refuse a request. Build a client of the AWS SDK on `aws_sdk::http_client`, and one of `object_store` on `object_store::RedactingConnector`. Both remove the token before an error or the log shows it.
