# [PROVIDER_ACCOUNTS]

Use `Kind<Account>` when an account hands out native objects through `Natives`. Implement `Supplier<T>` directly when a foreign SDK supplies the objects or you combine API replies to describe one object, as in [RDS](../../databases/managed-databases/servers/aws.rs) and [Route 53](../../networking/dns/zones/route53.rs). Both give callers the same operations.

## [01]-[TAKE_OVER_A_DISK]

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-compute = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Use the [workspace nightly](../../../rust-toolchain.toml). The type of the supplier chooses the kind, here a disk of [`zirbana-compute`](../compute/README.md).

```rust
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Lookup, ObjectReference, ProviderError, Supplier};
use zirbana_compute::disks::Disk;

pub async fn adopt(token: &str, id: &str, owner: Uuid) -> Result<Option<ObjectReference>, ProviderError> {
    let team = Team::new(Client::connect(token)?, None);
    let disks: &dyn Supplier<Disk> = &team;
    let Some(disk) = disks.read(Lookup::Id(id)).await? else { return Ok(None) };
    let reference = disks.record(&disk, Some(owner)).await?;
    disks.adopt(&reference, None).await?;
    Ok(Some(reference))
}
```

Inspect the disk before adopting it. Save the reference with the request. It identifies the supplier, account when known, location, native ID and immutable identity. Later calls refuse a replacement at the same ID. Hostinger exposes no account ID.

## [02]-[CREDENTIALS]

Enable the features you need. The default build includes the supplier interfaces and HTTP client.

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

`Location` limits reads to a region or zone. Cloudflare can infer its account when the token lists exactly one. Google reports the account email when available. Supply new credentials when a fixed Azure access token or AWS session expires.

AWS `Environment` uses the SDK credential chain. A missing developer login reports the command that signs you in. Azure `Environment` tries client secrets, workload identity, managed identity and developer tools according to `AZURE_TOKEN_CREDENTIALS`. Only this Azure credential reads `AZURE_AUTHORITY_HOST` when you omit the host. Azure `ManagedIdentity` uses the machine identity unless you give a client ID. `GitHub` exchanges a fresh assertion for each scope.

### [02.1]-[SECRET_VALUES]

`aws::secret` (`aws-secrets`), `google::Client::secret` (`google-secrets`), `azure::Client::secret` (`azure-key-vault`) and `openbao::Client::secret` return `Option<SecretVersion<T>>`. A missing secret gives `None`. Omit the stage or version for the current value. AWS and Google return bytes, Azure text and OpenBao a map of strings. OpenBao takes a mount and a relative path and reports deleted, destroyed or mismatched versions.

`doppler::Client::download` reads the current static config and checks its project and config names. Omit `DOPPLER_PROJECT`, `DOPPLER_CONFIG` and `DOPPLER_ENVIRONMENT` when passing values on. Doppler and OpenBao return `ProviderError::Unusable` for malformed values without the decoder diagnostic.

### [02.2]-[OBJECT_STORES]

Enable `object-store` with `azure`, `google` or both `aws` and `aws-s3`. Call `object_store` on the Azure or Google client or the AWS account. For S3, use `bucket_region` to select the account region first. These stores acquire credentials when opened and renew them. With `aws-sdk`, `AccessKey::object_store` opens an S3 endpoint with the key you supply.

`Profile::Interactive` uses the defaults of `object_store`. `Profile::Transfer` removes the overall timeout and allows ten minutes per read. For clients you build yourself, `aws_sdk::http_client` and `object_store::RedactingConnector` keep session tokens out of errors.

## [03]-[OPERATIONS]

- `discover` streams objects and read errors. `survey` keeps both and relates each object to your records and declarations
- `read` looks up one ID or owner. `compare` reports the desired and observed values of each field that differs
- `create` places an order. `adopt` claims an unmarked object or one with the former UUID you pass as `lost`
- `release` clears your mark. `change` applies a difference. `remove` also succeeds when the object is already gone

Save the returned `Submission`. For an operation, `status` follows all receipts and `finish` waits up to your deadline. `Awaiting` needs intervention. `Ending` means the object goes at term end. Read the object again to confirm the result, including after a receipt expires. A failed object can still cost money.

`settle` waits for a change to become possible, sends it once if needed and reads until it sees the result or reaches your deadline. The supplier handles all steps of that change. After a lost reply, `settle` keeps reading. It returns a supplier's refusal immediately, even if the change took effect.

Writable marks use `Owner::KEY`. Another owner's mark prevents changes and removal. Where `marks()` is false, keep your own record of who may act.

## [04]-[LOST_REPLIES]

Save a fresh UUID and the request before each order. When `is_rejected()` is true, correct the cause before trying again. Otherwise call `recover` with the same request and UUID. A matching name alone cannot prove ownership. If recovery names an unmarked candidate, confirm its identity before calling `adopt`.

When recovery finds nothing, consult `replay()`.

| [INDEX] | [REPLAY] | [NEXT]                                                   |
| :-----: | :------- | :------------------------------------------------------- |
|  [01]   | `Token`  | Repeat the same request within the token lifetime        |
|  [02]   | `Name`   | Repeat it. If the name is taken, recover again           |
|  [03]   | `Mark`   | Wait for the mark to appear. Another order can buy twice |
|  [04]   | `Never`  | Inspect the account before ordering again                |

[`zirbana-provisioning`](../../infrastructure/provisioning/README.md) keeps records and applies these [replay rules](../../../docs/design/providers.md#04-lost_replies).

## [05]-[ADD_A_KIND]

Define the request, change and comparison on `Resource`. Here a DigitalOcean certificate has no editable fields, so its change type is `Fixed`. Its name carries the request UUID. DigitalOcean cannot tag it.

```toml
[dependencies]
async-trait = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

```rust
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Comparison, Fixed, Kind, Observation, Owner, Provider, ProviderError, Replay, Resource, Submission};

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

    fn compare(_: &Observation<Self>, _: &Fixed, _: Provider, (): ()) -> Comparison { Comparison::default() }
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
```

Give each object an immutable identity, a readiness state and any terminal failure. Use `Replay::Name` only when a second order must fail on the same name. For editable objects, state the supplier’s capabilities in `Kind::capabilities`, compare each requested field and implement `apply`.

## [06]-[ADD_A_SUPPLIER]

Harbor names objects by request UUID and accepts JSON. The [machine example](../compute/README.md#07-machines_of_another_company) supplies its first kind.

```toml
[dependencies]
futures = "0.3"
reqwest = "0.13"
```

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

- Set `Company::is_same` for custom ID comparison and `Company::region` to derive a region from a zone
- Override `Scope::reaches` when one login reaches more than one account. Keep a `Cache` per login for reusable reads
- Return an `Operation` for asynchronous work and implement `Scope::progress` for one `OperationReceipt`
- Group writes with `MutationBatch`. A failure after the first accepted write leaves the result unconfirmed
- Use `http::pages` for cursors. Use `observed_with` for shared reads. Failure passes `None` to each observation and adds the error to the stream

For your own SDK, fill `Answer` with the response `status` and retry delay `after`. Set `is_unsent` only when the request never left the client. Call `answer.error(provider, operation, source)`. Use `present` on reads to turn 404 into absence and `ProviderError::mutation` on writes to distinguish rejection from a lost reply.

Inside `fail_fast`, call `http::reachability(host).transpose()?` before connecting. Record any response with `http::record_reachable`. On connection failure, return the error from `http::record_unreachable`. Later requests skip a host that never answered in that scope.

## [07]-[LIMITS]

Stored operations and object references carry the supplier name. You can reload them without its implementation. Deserializing a `Provider` itself requires a built-in supplier.

`http::Client::fenced` runs a callback before each write attempt, including after a login refresh. A callback failure returns `ProviderError::NotSent`. Queries and bodyless GET and HEAD requests skip it. Use `Client::hosted` or disable redirects in the client you give `Client::new`.

DigitalOcean, Cloudflare and Hostinger adapters accept the configured client through `From<http::Client>`. Other built-in clients expose no such callback.
