# [PROVIDER_ACCOUNTS]

Use `Kind<Account>` when an account hands out native objects through `Natives`. Implement `Supplier<T>` directly when a foreign SDK supplies the objects or you combine API replies to describe one object, as in [RDS](../../databases/managed-databases/service/aws.rs) and [Route 53](../../networking/dns/zones/route53.rs). Both give callers the same operations.

## [01]-[TAKE_OVER_A_DISK]

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-compute = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

Use the [workspace nightly](../../../rust-toolchain.toml). The type of the supplier chooses the kind, here a disk of [`zirbana-compute`](../compute/README.md).

```rust
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Lookup, ObjectReference, ProviderError, Supplier};
use zirbana_compute::disks::Disk;

pub async fn adopt(token: &str, id: &str, owner: Uuid) -> Result<Option<ObjectReference>, ProviderError> {
    let team = Team::connect(token, None)?;
    let disks: &dyn Supplier<Disk> = &team;
    let Some(disk) = disks.read(Lookup::Id(id)).await? else { return Ok(None) };
    let (reference, _) = disks.adopt(&disk, owner, None, disks.limits().step).await?;
    Ok(Some(reference))
}
```

Inspect the disk before adopting it. `adopt` refuses another one that took its ID since you read it. Save the UUID before the call and the reference after it. The reference identifies the kind of object, the supplier, account when known, location, native ID and immutable identity. Later calls refuse a replacement at the same ID, and a supplier of disks refuses the reference of a server before it asks. Hostinger exposes no account ID.

## [02]-[CREDENTIALS]

Enable the features you need. The default build includes the supplier interfaces, the HTTP client and the accounts marked as default.

| [INDEX] | [FEATURE] | [ACCOUNT]                              | [CREDENTIAL]                                                          |
| :-----: | :-------- | :------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | `aws`     | `aws::Account`                         | Access key, web identity, role to assume, or default chain of the SDK |
|  [02]   | `azure`   | `azure::Client`, `azure::Subscription` | Access token, secret, workload or managed identity, or `Environment`  |
|  [03]   | `google`  | `google::Client`, `google::Project`    | Service account, external account, Application Default Credentials    |
|  [04]   | Default   | `digitalocean::Team`                   | API token                                                             |
|  [05]   | Default   | `incus::Project`                       | Unix socket, or client certificate with its key in PEM                |
|  [06]   | Default   | `hostinger::Client`                    | API token, which has every right of its user                          |
|  [07]   | Default   | `cloudflare::Account`                  | API token                                                             |
|  [08]   | Default   | `doppler::Client`                      | Service token of one config, or a personal token                      |
|  [09]   | Default   | `openbao::Client`                      | Token with read access to a KV v2 entry                               |
|  [10]   | Default   | `neon::Account`                        | API key of an organization or a user                                  |

`Location` limits reads to a region or zone. AWS takes a zone by its name or its ID. Orders send the name. The account looks it up once for an ID, and refuses an ID the region does not have before the order. Cloudflare and Neon can infer the account or organization when the token reaches exactly one. Google reports the account email when available. `hostinger::Subscription::amount` gives a price in the main unit of its currency by ISO 4217, and `None` for a code outside that standard. Supply new credentials when a fixed Azure access token or AWS session expires.

AWS `Environment` uses the SDK credential chain. A missing developer login reports the command that signs you in. Azure `Environment` tries client secrets, workload identity, managed identity and developer tools according to `AZURE_TOKEN_CREDENTIALS`. Only this Azure credential reads `AZURE_AUTHORITY_HOST` when you omit the host. Azure `ManagedIdentity` uses the machine identity unless you give a client ID. `GitHub` exchanges a fresh assertion for each scope.

### [02.1]-[SECRET_VALUES]

`aws::secret` (`aws-secrets`), `google::Client::secret` (`google-secrets`), `azure::Client::secret` (`azure-key-vault`) and `openbao::Client::secret` return a `SecretVersion<T>`. A missing secret is a failure with `Status::Absent`, which `present` turns into `None`. Omit the stage or version for the current value. AWS and Google return bytes, Azure text and OpenBao a map of strings. OpenBao takes a mount and a relative path and reports deleted, destroyed or mismatched versions.

`doppler::Client::download` reads the current static config and checks its project and config names. Omit `DOPPLER_PROJECT`, `DOPPLER_CONFIG` and `DOPPLER_ENVIRONMENT` when passing values on. Doppler and OpenBao return `ProviderError::Unusable` for malformed values without the decoder diagnostic.

### [02.2]-[OBJECT_STORES]

Enable `object-store`. `Bucket::s3` takes an S3 endpoint and the key for it. With `aws`, `azure` or `google`, `bucket` on their account or client gives a `Bucket` too, which at AWS finds its own region. `Bucket::object_store` opens it as an `ObjectStore` that renews its credentials, and `sign_in` tries them beforehand.

Programs that sign in by themselves, such as backup tools, read `endpoint`, `service` and `login`. `login`, which each account has as well, holds the access key, the key of a service account or `Machine`. For a credential that only this process can use, it is the refusal with its reason.

For clients of the AWS SDK that you build yourself, `aws_sdk::http_client` keeps session tokens out of errors, as `Bucket` does for its own. `aws_sdk::http_client_with` takes the proxy and the certificate authorities to trust.

Policies of AWS and S3-compatible servers are `aws_sdk::policies::Policy`, which decodes from JSON and keeps the fields it does not know. An action stated as text comes back as a list of one. `names_everyone` of a `Statement` also counts one that leaves somebody out, such as with `NotPrincipal`, and `covers_everyone` does not.

### [02.3]-[QUOTAS]

`quotas::ServiceLimits` holds the limits a supplier lists for one service, by name and in one scope. `find` and `quota` relate a limit to the use listed with it, and `count` to a use you counted yourself. `aws::Account::service_limits` (`aws-quotas`) reads them from Service Quotas, those applied to the account before the defaults, in GiB where AWS counts in TiB. `google::Project::service_quotas` (`google-quotas`) lists those of a Google Cloud service from Cloud Quotas. Each client reads a service once.

`quotas::Quota` relates a limit to what is used and what an order requires. Build it with `QuotaScope::quota`, which returns an error when the supplier leaves one of them out. `Quota::slots` counts the free places in matching reservations. `headroom` includes those places in the number of orders that fit. `is_exceeded` is true when no order fits.

## [03]-[OPERATIONS]

- `discover` streams objects and read errors
- `survey` keeps both and says who holds each object by your records, as a `Holder`
- Name objects by ID and `survey` reads them even where a listing leaves them out. `is_named` finds them in the answer
- `read` looks up one ID or owner. `compare` reports the desired and observed values of each field that differs
- `review` refuses a request the supplier cannot order, without a call to it
- State a part you order first, such as a subnet, under any name. It has no ID yet, and `review` asks whether it is there and not which one it is
- `read` finds nothing by owner at a supplier that records none, such as the DNS of Cloudflare. Look objects up by ID there
- `order` places [an order](#04-orders). `adopt` claims an unmarked object or one with the former UUID you pass as `lost`
- `change` applies a difference, and `release` clears your mark
- `remove` deletes the object, and succeeds when it is already gone
- After `remove`, `Some` is what the supplier still shows, such as a server paid to the end of its term

`Observation::condition` says how an object stands at its supplier: `Ready`, `Pending`, `Leaving` on its way out, or `Failed` with the reason. A failed object can still cost money.

`order`, `adopt`, `change`, `release` and `remove` take a time limit, leave an object of somebody else as it is and return once the supplier shows the result. They send nothing for an object that already is as you ask.

Each sends the part that can go now and follows its operation. The next part goes out once the comparison differs from the one before the last request. After a lost reply the call pauses and looks, and sends the same part again if the object still lacks it. An accepted part goes out again too, once the supplier had the time to show it and does not. A read that the supplier refuses is repeated when the supplier says so. A refusal ends the call unless the object shows the change all the same, and your limit ends it with the last thing it waited for. From the first part on, every failure is unconfirmed, as the object may have changed. When a finished change replaced [what another program wrote](../../networking/edge/README.md#031-other_writers), the call ends with an unconfirmed `Refusal::State` that says so.

Suppliers implement `create`, `mark`, `apply` and `delete`, which send a request without these checks and return at once. The `Operation` they answer with holds the receipts of what the supplier still works on, and none when the change is finished. `status` follows all receipts, and `finish` waits up to your limit. `Awaiting` needs intervention. Read the object again to confirm the result, including after a receipt expires.

Writable marks use `Owner::KEY`. Another owner's mark prevents changes and removal. Objects without a writable mark need [a record of your own](#041-lost_replies) of who may act.

## [04]-[ORDERS]

`order` places an order, waits for its object and sends what the supplier takes only from a finished one, such as the settings of a bucket. It returns the reference and the object. Send further changes with `change`. Save a fresh UUID and the request before you call it. When the program runs again, pass how long ago it first sent the order. `order` then goes on with the object it finds.

```rust
use std::time::Duration;

use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Observation, ProviderError, Supplier};
use zirbana_compute::disks::{Disk, Request};

pub async fn provide(disks: &dyn Supplier<Disk>, request: &Request<'_>, owner: Uuid, earlier: Option<Duration>) -> Result<(ObjectReference, Observation<Disk>), ProviderError> {
    disks.order(request, owner, earlier, Duration::from_mins(10)).await
}
```

When a failure `is_rejected()`, it left nothing behind, so correct its cause before trying again. `order` looks for the object once more before it says so, as the client below it can have sent the request twice. After any other failure, the object can exist and cost money. Call `order` again with the same UUID.

### [04.1]-[LOST_REPLIES]

`guarantees()` says what a supplier can prove after a lost reply. A kind that states neither counts as marked, and its orders are never sent twice.

| [INDEX] | [OWNERSHIP]  | [WHERE_THE_OWNING_REQUEST_STANDS]                                                |
| :-----: | :----------- | :------------------------------------------------------------------------------- |
|  [01]   | `Writable`   | In a mark, such as a tag or label. `adopt` and `release` change it               |
|  [02]   | `ReadOnly`   | In a name or part the object got when it was ordered                             |
|  [03]   | `Unrecorded` | Nowhere. Keep the reference that the order returned, and a record of who may act |

| [INDEX] | [IDEMPOTENCY] | [SAME_ORDER_SENT_AGAIN]                                                    |
| :-----: | :------------ | :------------------------------------------------------------------------- |
|  [01]   | `Token`       | Returns the first object while the token is `valid`                        |
|  [02]   | `Name`        | Is refused, as the name is taken                                           |
|  [03]   | `None`        | Buys a second object. Wait for the first, then look for it at the supplier |

`order` follows both. It can refuse an object that exists as ordered while nothing says who ordered it. Confirm its identity before you call `adopt`.

### [04.2]-[RECORDS]

These operations save nothing. For a program that can be killed at any time, call `reconcile` with a `Journal` of your own. It saves the `Order` before each request and after each answer:

```rust
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use tokio::{fs, io, time::timeout};
use uuid::Uuid;
use zirbana_accounts::{Conclusion, Intent, Journal, Observation, Order, Supplier};
use zirbana_compute::disks::{Disk, Request};

struct Notes(PathBuf);

impl Journal<Disk> for Notes {
    type Error = io::Error;

    async fn save(&mut self, order: &Order) -> io::Result<()> { fs::write(&self.0, serde_json::to_vec(order)?).await }
}

pub async fn provide(disks: &dyn Supplier<Disk>, request: &Request<'_>, file: PathBuf) -> Result<Observation<Disk>, Box<dyn Error>> {
    let intent = Intent::<Disk>::Create(request);
    let mut order = match fs::read(&file).await {
        Ok(saved) => serde_json::from_slice(&saved)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => intent.order(Uuid::new_v4())?,
        Err(error) => return Err(error.into()),
    };
    match timeout(Duration::from_mins(10), disks.reconcile(intent, &mut order, None, &mut Notes(file))).await?? {
        Conclusion::Settled(Some(disk)) => Ok(disk),
        ended => Err(format!("the disk was not provided: {ended:?}").into()),
    }
}
```

Killed at any line or cut off by the timeout, the next run goes on with the saved order. `Intent` has the changes, adoptions, releases and removals too. An error of your journal ends the run at once, and all else is a `Conclusion`:

| [INDEX] | [CONCLUSION] | [MEANING]                                                            | [NEXT]                                        |
| :-----: | :----------- | :------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | `Settled`    | Object is as you asked, or gone after a removal                      | Record it with its owner                      |
|  [02]   | `Refused`    | Supplier turned the request down                                     | Correct the cause. A first order left nothing |
|  [03]   | `Failed`     | Supplier accepted the request and failed, or somebody gave it up     | Remove `Order::object`, as it can cost money  |
|  [04]   | `Awaiting`   | Somebody has to act at the supplier, for example pay                 | Run again with the saved order                |
|  [05]   | `Unresolved` | Reply was lost, and nothing shows the object                         | Look at the supplier, then say what you found |
|  [06]   | `Unread`     | Supplier could not be read, or shows an object that nobody can prove | Run again with the saved order                |

Each turn looks at the object first. While it lacks what you asked for, a request goes out:

| [INDEX] | [LAST_REQUEST] | [GOES_OUT_AGAIN]                                                                                     |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Unanswered     | Where a repeat does no harm: a change, or an order whose supplier recognizes it by `Idempotency`     |
|  [02]   | Refused        | In a later run, as in row 01 or once the object had the time to show. In the same run, it is refused |
|  [03]   | Accepted       | Changes alone, once the object had the time to show them                                             |

`Limits::propagation` is that time. Within it, the run waits for the object.

- Orders with `is_open` still need an answer. `awaiting` says for which step and since when, and `failure` why the supplier gave the object up
- Pass `Evidence::Object` with the ID of the object you found for an order without an answer
- Pass `Evidence::Nothing` with your reason when you found none. It ends the order if this run does not see the object either
- Suppliers can show an object late, so `Evidence::Nothing` counts from `Order::shows_by` on
- Pass `Evidence::Unknown` to settle an order without knowing more. An order that was refused then ends in place of going out again
- Orders can stand although they were refused, as clients of suppliers repeat by themselves. If no look shows it, the refusal comes as `Unread`
- State `immutable` in `Intent::Adopt` to refuse another object that has taken the ID since you read it
- Give `Intent::Change` a `forced` change for a supplier that can be made to do it, such as cutting the power of a server that does not shut down
- Forced changes go out after a refusal, a failure or half of the time

`Journal` has a default for everything but `save`:

| [INDEX] | [METHOD]    | [OVERRIDE_IT]                                                                                          |
| :-----: | :---------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | `intend`    | To refuse a request before it goes out, as it also gets the object that somebody may have reviewed     |
|  [02]   | `read`      | To end a look when your program is asked to stop                                                       |
|  [03]   | `send`      | To let a request under way get its answer although `read` would end it                                 |
|  [04]   | `sleep`     | To show the reason for a wait, which it gets                                                           |
|  [05]   | `time_left` | To give a limit of your own. Pauses get shorter towards it, and a forced change goes out at half of it |

[`zirbana-provisioning`](../../infrastructure/provisioning/README.md) is such a program, with records for a whole graph. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists what each supplier shows.

## [05]-[ADD_A_KIND]

State the word of the field for the kind and its request on `Resource`, and how one supplier spells it on `Kind`. DigitalOcean cannot change or tag a certificate, so this kind states no `Change`, and its name holds the request UUID.

```toml
[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

```rust
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Condition, Kind, Observation, Owner, ProviderError, Resource};

#[derive(Debug, Serialize)]
pub struct Certificate {
    pub domains: Vec<String>,
}

impl Resource for Certificate {
    type Request<'input> = &'input str;

    const KIND: &'static str = "certificate";
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Verified,
    Error,
}

impl From<State> for Condition {
    fn from(state: State) -> Self {
        match state {
            State::Pending => Self::Pending,
            State::Verified => Self::Ready,
            State::Error => Self::Failed("the certificate was not issued".to_owned()),
        }
    }
}

#[derive(Clone, Deserialize)]
pub struct Native {
    id: String,
    name: String,
    state: State,
    dns_names: Vec<String>,
}

impl Kind<Team> for Certificate {
    type Native = Native;

    const ENDPOINT: Endpoint = Endpoint { collections: &["certificates"], .. };

    fn observe(_: &Team, native: Native, (): &()) -> Result<Observation<Self>, ProviderError> {
        let Native { id, name, state, dns_names } = native;
        let found = Observation::new(id.clone(), id, Owner::named("certificate", &name), state.into(), Self { domains: dns_names });
        Ok(Observation { name: Some(name), ..found })
    }

    fn order(_: &Team, domain: &Self::Request<'_>, owner: Uuid) -> Result<Option<Value>, ProviderError> {
        Ok(Some(json!({ "name": Owner::name("certificate", owner), "type": "lets_encrypt", "dns_names": [domain] })))
    }
}
```

`order` states the whole request for a new object and sends nothing. `check` asks for that order and then for its ID, so a plan hears a refusal before a purchase, and hears what the supplier cannot make before what the account lacks. `create` hands the order and its ID to the account, which sends them. When an order takes more than the request, such as the root device of an image, write `create` yourself and state in `check` what you can tell without a read.

`observe` is a calculation too. Give each object an immutable identity and the condition its supplier's words mean. What it needs beyond the native object is read before it:

| [INDEX] | [OPERATION] | [READS]                                                       | [WHEN_IT_FAILS]                                          |
| :-----: | :---------- | :------------------------------------------------------------ | :------------------------------------------------------- |
|  [01]   | `complete`  | What a listing leaves out of one object, as with server rules | That object is a failed row of the listing               |
|  [02]   | `related`   | What listed objects share, as with machines behind disks      | Rows get the default of `Related`, and the error follows |

Lookups make the same reads for their one object and fail with either. `Kind::current` reads the native object again before a patch and refuses another identity or owner. It compares without `related`, so take both from the object itself.

- Guarantees come from the account. DigitalOcean marks what has a tag, and orders nothing twice. State `Kind::guarantees` where a kind differs
- State `Idempotency::Name` only when a second order must fail on the same name
- Return the name an order asks for from `Resource::name`. An order without an answer is looked up by it, and otherwise by its owner
- Write `Self::Request<'_>` and `&Self::Change<'_>` in the methods of a kind. The compiler refuses your own type there for its lifetimes (E0195)
- Refuse in `Resource::review` what its capabilities rule out at every supplier, and in `order` what this one cannot make
- Look in both at whether a part is stated, and not at the form of its ID. A plan asks before it buys, with a name in place of each missing ID
- Return from `Resource::completion` the change that states what a supplier takes only from a finished object
- `order` applies that change, and `reconcile` leaves it to you
- For editable objects, state the change on `Resource`, compare each requested field in `compare` and send it in `apply`
- State in `Kind::capabilities` what the supplier can do where suppliers differ
- Refuse in `compare` what stands in the way of a request, as a condition says how the object stands without one
- Let one call send what the supplier accepts now and return its operation without waiting
- When a change takes more than one request, let each alter a field that `compare` reads, as the next one goes out once the comparison differs
- For a removal in more than one request, return what is left of the object from `Resource::remainder`

`aws::ec2` (`aws-compute`) and `google::compute_engine` (`google-compute`) have a `Native` for each object of these services, with its listing, marks and deletion. Send a change that carries a fingerprint through `google::Project::revise`, which reads the object again and repeats it when somebody else wrote first. The UUID that `apply` gets stays the same for all parts of a change. An `Order` recognizes its change by the JSON of it, so kinds and their changes have `Serialize`. Of an object that a change refers to, encode the ID alone, as the rest can move before the run goes on.

## [06]-[ADD_A_SUPPLIER]

Harbor names objects by request UUID and accepts JSON. Its `Natives` hands out every type that decodes, so each kind names its own. The [machine example](../compute/README.md#08-machines_of_another_company) supplies its first kind.

```toml
[dependencies]
async-trait = "0.1"
futures = "0.3"
reqwest = "0.13"
```

```rust
use async_trait::async_trait;
use futures::stream::BoxStream;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::http::Client;
use zirbana_accounts::{Guarantees, Idempotency, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Scope, Submission};

pub const HARBOR: Provider = Provider::Other("Harbor");

#[derive(Debug)]
pub struct Harbor {
    api: Client,
    account: String,
}

impl Harbor {
    pub fn connect(token: &str, account: String) -> Result<Self, ProviderError> { Ok(Self { api: Client::hosted(HARBOR, "https://api.harbor.example/v1/")?.authorized("Bearer", token)?, account }) }

    pub async fn change(&self, kind: &str, id: &str, stated: &Value) -> Result<Operation, ProviderError> { self.api.submit(Method::PATCH, [kind, id], Some(stated)).await }
}

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

impl<N: DeserializeOwned + Clone + Send + Sync + 'static> Natives<N> for Harbor {
    type Endpoint = &'static str;
    type Order = Value;

    fn guarantees(_: &'static str) -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }

    fn rows(&self, kind: &'static str, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<N, ProviderError>> { self.api.rows([kind], []) }

    async fn fetch(&self, kind: &'static str, id: &str) -> Result<Option<N>, ProviderError> { self.api.find([kind, id]).await }

    async fn submit(&self, kind: &'static str, _: Option<String>, owner: Uuid, stated: Value) -> Result<Submission, ProviderError> {
        let name = Owner::name("harbor", owner);
        self.api.submit(Method::PUT, [kind, &name], Some(&stated)).await.map(|operation| Submission::new(name, operation))
    }

    async fn tag<T: Sync>(&self, kind: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        self.change(kind, &found.identity.id, &json!({ "owner": owner })).await
    }

    async fn erase<T: Sync>(&self, kind: &'static str, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        self.api.delete([kind, &found.identity.id]).await
    }
}
```

- Write a region and a zone in one form, in `Scope::location` and in each observation, as they compare exactly. IDs compare without regard to case
- Unless `Limits::default()` fits, as for most suppliers, state in `Scope::limits`:
  - How many reads it takes at once
  - How long an accepted object can be missing from them
  - How long to repeat a change while another one runs
  - Pauses between tries
- State in `Natives::guarantees` what holds for all kinds of the account. With `Guarantees { .. }`, it marks its objects and may do an order twice
- State in `Natives::Order` what an order consists of, and send one in `submit`. The ID it gets is `None` where the supplier gives one
- Leave `Endpoint` out when the native type alone says where its objects are, as those of EC2 and Compute Engine do
- Otherwise each kind states its `ENDPOINT`, a text or a type of yours with `impl zirbana_accounts::Endpoint for Collection {}`
- Override `Scope::reaches` when one login reaches more than one account
- Read what stays the same for a login through `cache` of `http::Client`, which every clone of that login shares
- Give `http::Client::issued` a closure that signs in when a login ends. It is called again before the credential ends, and once after a refusal
- Give the client a [`Protocol`](#061-answers) when the supplier wraps its answers, pages its listings or starts work that goes on
- Implement `Scope::progress` for one receipt of an `Operation`, which is the JSON that `Operation::new` was given
- For a receipt that is a path below the endpoint, such as `tasks/7`, call `http::Client::progress` with a type of yours that becomes a `Progress`
- Answer a status you do not know with `Progress::unrecognized`, so the request stays open and names it
- Send more than one write with [`Mutations`](#062-writes)
- With the SDK of a supplier, read its cursors through `http::pages`
- Send a change of that SDK through `uncontended` with `Status::Locked` when the supplier refuses it while another one runs, as Cloud SQL does
- Read and change an object that has a revision through `uncontended` with `Status::Changed`. It repeats both when somebody else wrote first

`ProviderError::status` says what the answer of a supplier means, whichever code it has. Retries and the next step of an order follow from it, as does `ProviderError::kind` in the words of the standard library:

| [INDEX] | [STATUS]                       | [MEANING]                                              | [KIND]                          |
| :-----: | :----------------------------- | :----------------------------------------------------- | :------------------------------ |
|  [01]   | `Unsent`                       | No connection or no credential, so nothing went out    | `HostUnreachable`               |
|  [02]   | `Unauthenticated`, `Forbidden` | Login is refused, or lacks a right                     | `PermissionDenied`              |
|  [03]   | `Absent`                       | Object does not exist                                  | `NotFound`                      |
|  [04]   | `Conflict`                     | Its state or another object stands in the way          | `ResourceBusy`                  |
|  [05]   | `Changed`                      | Somebody changed the object since it was read          | `ResourceBusy`                  |
|  [06]   | `Locked`                       | Another change of it runs                              | `ResourceBusy`                  |
|  [07]   | `Throttled`                    | Too many requests, with the pause in `retry_after`     | `ResourceBusy`                  |
|  [08]   | `Exhausted`                    | Supplier has no capacity for it                        | `Other`                         |
|  [09]   | `Unsupported`, `Invalid`       | Another request is needed                              | `Unsupported` or `InvalidInput` |
|  [10]   | `TimedOut`                     | No answer in time                                      | `TimedOut`                      |
|  [11]   | `Unreadable`                   | Request was answered, with content that cannot be read | `Other`                         |
|  [12]   | `Unknown`                      | Supplier failed, or the connection ended               | `Other`                         |

- After rows 10, 11 and 12 a change can have taken place, which `Status::is_open` answers
- `ProviderError::mutation` marks the failure of a write by it
- Ask `is_rejected` before you repeat a change. It also counts the writes before the one that failed, unless the call took them back
- `Status::is_final` tells answers that stay the same when you ask again, as rows 02, 03 and 09 do
- `ProviderError::is_final` tells a change that is no use to repeat

With an SDK of your own, turn each code of the supplier into a `Status` where the answer arrives. Give it to `Answer` with the pause in `after`, and with the command that signs somebody in as `remedy` when nobody is. Call `answer.error(provider, operation, source)`, and name with `ProviderError::about` what an operation on many objects was about. Use `present` on reads to turn `Absent` into `None`, and `gone` on deletions to finish one of an object that is gone.

Send a request of that SDK through `http::reach(provider, host, request)`. Inside `fail_fast`, it asks a host no more once it could not connect there, unless an earlier request in that scope went through.

### [06.1]-[ANSWERS]

`Protocol` says once how a supplier answers, and every request of the client follows it:

```rust
use serde::Deserialize;
use serde_json::value::RawValue;
use zirbana_accounts::http::{Client, Protocol, Response};
use zirbana_accounts::{Operation, ProviderError};

#[derive(Deserialize)]
struct Envelope<'body> {
    #[serde(borrow)]
    data: &'body RawValue,
    next: Option<String>,
    task: Option<u64>,
}

fn open(answer: Response) -> Result<Response, ProviderError> {
    let answer = answer.accepted()?;
    let Envelope { data, next, task } = answer.decode()?;
    let operation = task.into_iter().map(Operation::new).collect();
    Ok(Response { body: answer.body.slice_ref(data.get().as_bytes()), next, operation, ..answer })
}

pub fn opened(api: Client) -> Client { api.with_protocol(Protocol { open, page_size: Some(("limit", "100")), .. }) }
```

| [INDEX] | [FIELD]       | [STATES]                                                                                           |
| :-----: | :------------ | :------------------------------------------------------------------------------------------------- |
|  [01]   | `open`        | Content, link to the next page, size of the listing and work that goes on, or the supplier's error |
|  [02]   | `page_size`   | Parameter that each listing asks its first page with                                               |
|  [03]   | `limits`      | How often to repeat a request, and how long to wait for a pause or a lock the supplier asks for    |
|  [04]   | `sends_nulls` | That a `null` in a body means something. Otherwise bodies go out without them                      |

- Where a supplier sends no link to the next page, `Response::call` forms it: `next_page` from the number of the last one, `with` from a cursor
- Pass `Response::accepted_or` what a refusal means where its body says more than its status code. Neon answers 412 when its plan lacks the request
- `get`, `find` and `ask` give the content. `ask` is a POST that only reads
- `list` and `rows` give each row of every page, and one bad row is one failure. `follow` does the same from a link
- `pages` reads rows below a field. Its last argument takes them out of a page
- `write` gives the content of a change, `submit` its `Operation` and `start` both. `delete` finishes one of what is gone
- `send` takes a request you build, for headers and parameters of its own, and `query` one that only reads although it is a POST
- `change` sends a body with a request you build, such as one with `If-Match`
- Methods other than GET and HEAD are changes, so a failure of theirs says whether the supplier turned them down

### [06.2]-[WRITES]

`Mutations` says which writes go out together and which after them. It sends nothing before the `await`:

```rust
use zirbana_accounts::{Mutations, Operation, ProviderError};

impl Harbor {
    pub async fn move_to(&self, id: &str, pier: u32, labels: &[&str]) -> Result<Operation, ProviderError> {
        let (undock, dock) = (json!({ "docked": false }), json!({ "pier": pier }));
        let labels = labels.iter().map(async |label| self.change("labels", label, &json!({ "berth": id })).await);
        Mutations::new().then([self.change("berths", id, &undock)]).then([self.change("berths", id, &dock)]).then_each(labels).await
    }
}
```

- `then` takes futures or an `Option` of one, and sends them once all writes before it were accepted
- `then_each` sends one after another
- Failures after the first accepted write leave the result unconfirmed. When writes sent together fail, one whose outcome is unknown decides
- When something went out before the expression, add `.map_err(ProviderError::unconfirmed)`
- Answers join the receipts of all writes

## [07]-[LIMITS]

Stored operations and object references carry `Provider::name`, which a new wording of messages leaves as it is. You can reload them without its implementation. Deserializing a `Provider` itself requires a built-in supplier.

`http::Client::fenced` runs a callback before each write attempt, including after a login refresh. When the callback fails, the call returns `ProviderError::NotSent` with its `io::Error`. Queries and GET and HEAD requests skip it. Use `Client::hosted` or disable redirects in the client you give `Client::new`.

`digitalocean::Team`, `cloudflare::Account`, `neon::Account`, `incus::Project` and `hostinger::Client` hold such a client. Once connected, one takes the callback as `Team { client: team.client.fenced(check), ..team }`, and a proxy or certificate authority of yours through `with_transport`. Other built-in accounts expose neither.
