# [PROVIDER_ACCOUNTS]

`zirbana-accounts` signs in to cloud and hosting providers. It gives every kind of object in an account the same operations: find, adopt, create, change and remove. After a crash or a lost reply, it says whether you can order again without buying twice.

Other packages supply the kinds: machines and disks from [`zirbana-compute`](../compute/README.md), database servers from [`zirbana-managed-databases`](../../databases/managed-databases/README.md). All need the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[TAKE_OVER_A_DISK]

```toml
[dependencies]
futures = "0.3"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-compute = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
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
    let held = disks.record(&disk, Some(owner)).await?;
    disks.adopt(&held, None).await?;
    Ok(Some(held))
}
```

Store the `Recorded` it returns. It preserves the provider, account when available, location, native ID and immutable identity. Later reads, changes and removals compare these with the supplier and its observation. A different account or location can reuse an ID. A failed account lookup leaves the result unread. Hostinger names no account.

## [02]-[CREDENTIALS]

Each provider is a feature, and no feature is on by default.

| [INDEX] | [FEATURE]      | [ACCOUNT]                              | [CREDENTIAL]                                                          |
| :-----: | :------------- | :------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | `aws`          | `aws::connect`, `aws::Account`         | Access key, web identity, role to assume, or default chain of the SDK |
|  [02]   | `azure`        | `azure::Client`, `azure::Subscription` | Access token, secret, workload or managed identity, or `Environment`  |
|  [03]   | `google`       | `google::Client`, `google::Project`    | Service account, external account, Application Default Credentials    |
|  [04]   | `digitalocean` | `digitalocean::Client`, `Team`         | API token                                                             |
|  [05]   | `incus`        | `incus::Client`, `incus::Project`      | Unix socket, or client certificate with its key in PEM                |
|  [06]   | `hostinger`    | `hostinger::Client`                    | API token, which has every right of its user                          |
|  [07]   | `cloudflare`   | `cloudflare::Client`, `Account`        | API token                                                             |
|  [08]   | `doppler`      | `doppler::Client`                      | Service token of one config, or a personal token                      |
|  [09]   | `openbao`      | `openbao::Client`                      | Token with read access to a KV v2 entry                               |

Each package lists the rights its kinds need. Connecting asks the provider nothing, so a wrong token shows at the first request.

- `Location` limits an account to a region and zone. Without a region, reads cover the whole account
- `cloudflare::Account` can leave its ID out while the token lists exactly one account
- `google::Client::account` names the signed-in account by its email, and is `None` for an external account that impersonates none
- Access tokens of Azure and session tokens of AWS end after a while, and are not renewed
- `azure::Client::connect` defaults to Azure Public. Only `Credential::Environment` consults `AZURE_AUTHORITY_HOST` when no host is supplied
- `ManagedIdentity` of Azure takes the client ID of a user-assigned identity, or `None` for the system-assigned one of the machine
- `GitHub` of Azure exchanges a fresh assertion from `github::Identity` for each Azure token scope it needs
- `Environment` selects client secrets, workload identity or managed identity in that order, subject to `AZURE_TOKEN_CREDENTIALS`
- `Environment` tries managed identity with `IDENTITY_ENDPOINT` or `AZURE_TOKEN_CREDENTIALS` set to `prod` or `ManagedIdentityCredential`
- Developer tools supply the fallback when `Environment` selects no other credential

### [02.1]-[SECRET_VALUES]

`doppler::Client::download` requests the static values of one Doppler config. It returns `None` when Doppler knows no such project or config.

- Service tokens select one config. `download` requires the reply to identify both the requested project and config
- Doppler adds `DOPPLER_PROJECT`, `DOPPLER_CONFIG` and `DOPPLER_ENVIRONMENT`. Leave them out when you pass the values on
- Each call reads the present values, and nothing tells you of a later change

| [INDEX] | [FEATURE]         | [CALL]                    | [RESULT]                          |
| :-----: | :---------------- | :------------------------ | :-------------------------------- |
|  [01]   | `aws-secrets`     | `aws::secret`             | Bytes of a Secrets Manager secret |
|  [02]   | `google-secrets`  | `google::Client::secret`  | Bytes of a Secret Manager version |
|  [03]   | `azure-key-vault` | `azure::Client::secret`   | Text of a Key Vault secret        |
|  [04]   | `openbao`         | `openbao::Client::secret` | String values of a KV v2 entry    |

Each call returns `None` for a missing secret. A successful read returns `SecretVersion` with the payload in `value` and the provider's revision in `version` when available. AWS returns a version ID, Google and Azure return the versioned resource name or URL, and OpenBao returns the KV version number as text. A deleted or destroyed OpenBao version returns an error with its version number.

AWS reads the current stage when the stage is omitted. Google, Azure and OpenBao use the current version when the version is omitted.

OpenBao accepts a mount as shown by `bao secrets list`, including its trailing slash. Supply the path relative to the mount. A request for a specific version fails if the response omits that version or reports a different one.

When a Doppler config or OpenBao entry contains malformed secret data, the client reports `ProviderError::Unusable` with the requested resource. It omits the JSON decoder's diagnostic because it can include the value that failed to decode.

## [03]-[OPERATIONS]

`discover` streams everything at the location. `read` finds one object by ID or UUID, and returns `None` only when the provider says that it does not exist. `survey` lists every object with its holder and what you would change.

`create` sends one order, marked with the UUID you pass. `adopt` marks an object that has no mark, or one that still has the mark you pass as `lost`. `change` sends only what differs. `remove` deletes the object you recorded, and is done when that one is already gone. `release` marks an object of yours as nobody's, so that any owner can adopt it.

None of these calls waits for the provider. They return a `Submission`, which you can store as JSON. When it holds an operation, ask `status` until that is `Finished`. Then `read` until the object is `ready`, or until `failure` says why it never will be.

- While the provider works on the object, `change` and `remove` can return without sending anything. Repeat them until `read` shows the result
- Compute Engine refuses a change while the object is not ready or a peering is under way. The call then sends it again, for up to 4 minutes
- `Progress::Awaiting` needs a person, as for an unpaid order
- `Progress::Ending` needs nobody. The object goes by itself when its paid term ends
- Failed objects stay, and can cost money until you remove them
- Regions that fail are errors within the stream of `discover`, after what was read before them
- `try_next` ends at the first such error, and `survey` keeps the rest
- `adopt` does not compare the object with what you want, so look at it first

Marks are tags or labels with the key `owning-request`. `adopt`, `change` and `remove` refuse an object with another mark. After you lost the record of an object, pass the UUID in its mark to `adopt` as `lost`, and yours takes its place. `change` and `remove` also refuse one without a mark. Some kinds take none, and `Supplier::marks` is false for them. Only your record then names the owner, and a second program can take the same object.

## [04]-[LOST_REPLIES]

`http::Client::fenced` runs an async callback before each write the client sends, including retries and attempts with a refreshed token. If the callback fails, the client skips that attempt and returns `ProviderError::NotSent` with the cause. GET and HEAD requests without a body and calls through `query` skip the callback.

`Client::hosted` disables automatic redirects. When supplying a client to `Client::new`, set `redirect(reqwest::redirect::Policy::none())` on its builder. Redirects that reqwest follows internally bypass the callback.

Providers can carry out an order and lose the reply. Take a new UUID for each order, and save it with the request before you call `create`. When `create` fails, ask the error:
- `is_rejected()` is true -> nothing was made. Remove the cause and order again
- `is_rejected()` is false -> nobody knows yet. Call `made` with the same request and UUID

When `made` finds the object, continue with it. When it finds nothing, `Supplier::replay` decides:

| [INDEX] | [REPLAY] | [SECOND_ORDER]                                                 | [NEXT]                                    |
| :-----: | :------- | :------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | `Token`  | Returns the first object, for as long as `valid` says          | Send the unchanged request again          |
|  [02]   | `Name`   | Is refused, as the name is taken                               | Send it again. If refused, call `made`    |
|  [03]   | `Mark`   | Buys a second object. `made` finds the first once it is listed | Call `made` later, or look at the console |
|  [04]   | `Never`  | Buys a second object, and nothing finds the first              | Look at the console                       |

`adopt`, `release`, `change` and `remove` can always be repeated. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists what applies to each object.

## [05]-[ADD_A_KIND]

Implement `Resource` for what the object is, and `Kind<Account>` for how one provider lists and orders it. This adds the certificates of DigitalOcean with every operation above:

```toml
[dependencies]
async-trait = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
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

Certificates take no tag at DigitalOcean, so the name holds the owner and `MARKS` is false. A mistake in these points buys twice or changes the wrong object:
- `REPLAY` is `Name` unless you state another. Keep it only if the provider refuses a second object of the same name
- `Observation::identity` needs an `immutable` value that no later object gets, such as a UUID or the creation time
- `ready` must be false while the provider still works. For Azure, `Resource::observe` reads that from `provisioningState`
- `observe` runs for up to 16 objects at once. Do a read that they share in `discover`, and pass the rest to `observed`
- Send orders with `Team::post` or the like, or end the call with `map_err(ProviderError::mutation)`. Otherwise a lost reply counts as rejected

## [06]-[ADD_A_SUPPLIER]

Bring a company that this package does not name with an account type of your own. State the company as a `Provider`, the login in `Scope`, and in `Natives` how its API lists, marks and deletes. This also needs `futures` and `reqwest`, and no feature of this package:

```rust
#![feature(default_field_values)]

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::http::Client;
use zirbana_accounts::{Company, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Scope, Submission};

pub const HARBOR: Provider = Provider::Other(&Company { name: "Harbor", .. });

#[derive(Debug)]
pub struct Harbor {
    api: Client,
    account: String,
}

impl Harbor {
    pub fn connect(token: &str, account: String) -> Result<Self, ProviderError> { Ok(Self { api: Client::hosted(HARBOR, "https://api.harbor.example/v1/")?.authorized("Bearer", token)?, account }) }

    pub async fn order(&self, kind: &str, owner: Uuid, stated: &Value) -> Result<Submission, ProviderError> {
        let name = Owner::name("harbor", owner);
        self.api.submit(Method::PUT, [kind, &name], Some(stated)).await.map(|()| Submission::new(name, None))
    }

    pub async fn change(&self, kind: &str, id: &str, stated: &Value) -> Result<Option<Operation>, ProviderError> {
        self.api.submit(Method::PATCH, [kind, id], Some(stated)).await.map(|()| None)
    }
}

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Natives<Value> for Harbor {
    type Endpoint = &'static str;

    fn rows(&self, kind: &'static str, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Value, ProviderError>> {
        stream::once(self.api.get::<Vec<Value>>([kind], &[])).map_ok(|rows| stream::iter(rows).map(Ok)).try_flatten().boxed()
    }

    async fn fetch(&self, kind: &'static str, id: &str) -> Result<Option<Value>, ProviderError> { self.api.find([kind, id]).await }

    async fn tag<T: Sync>(&self, kind: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(kind, &found.identity.id, &json!({ "owner": owner })).await
    }

    async fn erase<T: Sync>(&self, kind: &'static str, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.api.delete([kind, &found.identity.id]).await.map(|()| None)
    }
}
```

Each `Kind<Harbor>` you write then has every operation above. The [compute package](../compute/README.md#07-machines_of_another_company) shows its machines. An account that shares nothing between its kinds can implement `Supplier` for each instead.

`Company` states what holds for every account of the company:
- `ignores_case` -> IDs and sizes that differ in case alone are the same. Otherwise each is an object of its own
- `moves_addresses` -> an address goes from one machine to the next in one request. Otherwise unassign it first

What differs by account is in `Scope`:
- `location` limits it to a region and zone. Name both on each `Observation` too, as nothing derives one from the other
- `status` follows an `Operation`. Write it when an order or change returns one
- `reaches` is needed when one login opens more than one account

Keep a `Cache` in the account for what holds as long as the login, such as a client or an account ID. Its clones share what one of them read, and a failed read is tried again.

## [07]-[LIMITS]

- This package keeps no records and waits for nothing. [`zirbana-provisioning`](../../infrastructure/provisioning/README.md) does both
- No order to a real account has tested this package. What `replay` promises comes from the documentation of the providers
- Stored operations of your own company can be read back. A `Provider` in other JSON is read only when this package names it
- Run work that looks once in `look_once`. A host that never answered then fails each later request at once
- To keep session tokens out of errors, build AWS clients on `aws_sdk::http_client`, and `object_store` clients on `object_store::RedactingConnector`
- For a request that no kind covers, `http::Client` sends JSON to any endpoint of these providers
