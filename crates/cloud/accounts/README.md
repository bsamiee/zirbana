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

Inspect the disk before adopting it. Save the reference with the request. It identifies the kind of object, the supplier, account when known, location, native ID and immutable identity. Later calls refuse a replacement at the same ID, and a supplier of disks refuses the reference of a server before it asks. Hostinger exposes no account ID.

## [02]-[CREDENTIALS]

Enable the features you need. The default build includes the supplier interfaces, the HTTP client and the accounts marked as default.

| [INDEX] | [FEATURE] | [ACCOUNT]                              | [CREDENTIAL]                                                          |
| :-----: | :-------- | :------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | `aws`     | `aws::connect`, `aws::Account`         | Access key, web identity, role to assume, or default chain of the SDK |
|  [02]   | `azure`   | `azure::Client`, `azure::Subscription` | Access token, secret, workload or managed identity, or `Environment`  |
|  [03]   | `google`  | `google::Client`, `google::Project`    | Service account, external account, Application Default Credentials    |
|  [04]   | Default   | `digitalocean::Client`, `Team`         | API token                                                             |
|  [05]   | Default   | `incus::Client`, `incus::Project`      | Unix socket, or client certificate with its key in PEM                |
|  [06]   | Default   | `hostinger::Client`                    | API token, which has every right of its user                          |
|  [07]   | Default   | `cloudflare::Client`, `Account`        | API token                                                             |
|  [08]   | Default   | `doppler::Client`                      | Service token of one config, or a personal token                      |
|  [09]   | Default   | `openbao::Client`                      | Token with read access to a KV v2 entry                               |
|  [10]   | Default   | `neon::Client`, `neon::Account`        | API key of an organization or a user                                  |

`Location` limits reads to a region or zone. Cloudflare and Neon can infer the account or organization when the token reaches exactly one. Google reports the account email when available. `hostinger::Subscription::amount` gives a price in the main unit of its currency by ISO 4217, and `None` for a code outside that standard. Supply new credentials when a fixed Azure access token or AWS session expires.

AWS `Environment` uses the SDK credential chain. A missing developer login reports the command that signs you in. Azure `Environment` tries client secrets, workload identity, managed identity and developer tools according to `AZURE_TOKEN_CREDENTIALS`. Only this Azure credential reads `AZURE_AUTHORITY_HOST` when you omit the host. Azure `ManagedIdentity` uses the machine identity unless you give a client ID. `GitHub` exchanges a fresh assertion for each scope.

### [02.1]-[SECRET_VALUES]

`aws::secret` (`aws-secrets`), `google::Client::secret` (`google-secrets`), `azure::Client::secret` (`azure-key-vault`) and `openbao::Client::secret` return `Option<SecretVersion<T>>`. A missing secret gives `None`. Omit the stage or version for the current value. AWS and Google return bytes, Azure text and OpenBao a map of strings. OpenBao takes a mount and a relative path and reports deleted, destroyed or mismatched versions.

`doppler::Client::download` reads the current static config and checks its project and config names. Omit `DOPPLER_PROJECT`, `DOPPLER_CONFIG` and `DOPPLER_ENVIRONMENT` when passing values on. Doppler and OpenBao return `ProviderError::Unusable` for malformed values without the decoder diagnostic.

### [02.2]-[OBJECT_STORES]

Enable `object-store`. `Bucket::s3` takes an S3 endpoint and the key for it. With `aws`, `azure` or `google`, `bucket` on their account or client gives a `Bucket` too, which at AWS finds its own region. `Bucket::object_store` opens it as an `ObjectStore` that renews its credentials, and `sign_in` tries them beforehand.

Programs that sign in by themselves, such as backup tools, read `endpoint`, `service` and `login`. `login`, which each account has as well, holds the access key, the key of a service account or `Machine`. For a credential that only this process can use, it is the refusal with its reason.

`object_store(None)` uses the defaults of that crate. For transfers, pass how long the supplier may stay silent, such as ten minutes. A request then has no other limit and is repeated until it goes through. For clients you build yourself, `aws_sdk::http_client` and `object_store::RedactingConnector` keep session tokens out of errors. `aws_sdk::http_client_with` takes the proxy and the certificate authorities to trust.

Policies of AWS and S3-compatible servers are `aws_sdk::policies::Policy`, which decodes from JSON and keeps the fields it does not know. An action stated as text comes back as a list of one. `names_everyone` of a `Statement` also counts one that leaves somebody out, such as with `NotPrincipal`, and `covers_everyone` does not.

### [02.3]-[QUOTAS]

`aws::ServiceQuotas` (`aws-quotas`) holds the limits of one AWS service from Service Quotas, those applied to the account before the defaults. Its `quota` relates the one of a name to what is used and required, in GiB where AWS counts in TiB. `google::Project::service_quotas` (`google-quotas`) lists those of a Google Cloud service from Cloud Quotas. Each client reads a service once.

`quotas::Quota` relates a limit to what is used and what an order requires. Build it with `QuotaScope::quota`, which returns an error when the supplier leaves one of them out. `Quota::is_exceeded` says whether the order goes beyond it.

## [03]-[OPERATIONS]

- `discover` streams objects and read errors. `survey` keeps both and relates each object to your records and declarations
- `read` looks up one ID or owner. `compare` reports the desired and observed values of each field that differs
- `check` refuses a request the supplier cannot order, without a call to it
- `create` places an order. `adopt` claims an unmarked object or one with the former UUID you pass as `lost`
- `release` clears your mark, and `change` applies a difference
- `remove` also succeeds when the object is already gone

`Observation::condition` says how an object stands at its supplier: `Ready`, `Pending`, `Leaving` on its way out, or `Failed` with the reason. A failed object can still cost money.

`adopt`, `release`, `change` and `remove` read the object, refuse one of somebody else and send one change at most. With an observation at hand, pass it to `submit` with an `Intent`, which does the same without the read. For an `Intent::Create`, `submit` asks `check` before it sends the order.

Save the returned `Submission`. Its `Operation` holds the receipts of what the supplier still works on, and none when the change is finished. `status` follows all receipts, and `finish` waits up to your deadline. `Awaiting` needs intervention. `Ending` means the object goes at term end. Read the object again to confirm the result, including after a receipt expires.

`settle` sends the part of a change that can go now and follows its operation. The next part goes out once the comparison differs from the one before the last request, and `settle` returns when no difference is left. After a lost reply it looks, and sends the same part again after a pause if the object still lacks it. A read that the supplier refuses is repeated when the supplier says so. A refused change ends `settle`, and so does your deadline, with the last thing it waited for. From the first part on, every failure is unconfirmed, as the object may have changed.

Writable marks use `Owner::KEY`. Another owner's mark prevents changes and removal. Objects without a writable mark need [a record of your own](#041-lost_replies) of who may act.

## [04]-[ORDERS]

`order` places an order, waits for its object and applies the changes you pass, such as settings a supplier takes only from a running server. It returns the reference and the object. Save a fresh UUID and the request before you call it. When the program runs again, pass how long ago it first sent the order. `order` then goes on with the object it finds.

```rust
use std::time::Duration;

use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Observation, ProviderError, Supplier};
use zirbana_compute::disks::{Change, Disk, Request};

pub async fn provide(
    disks: &dyn Supplier<Disk>,
    request: &Request<'_>,
    changes: &[Change<'_>],
    owner: Uuid,
    earlier: Option<Duration>,
) -> Result<(ObjectReference, Observation<Disk>), ProviderError> {
    disks.order(request, owner, earlier, changes, Duration::from_mins(10)).await
}
```

When a failure `is_rejected()`, it left nothing behind, so correct its cause before trying again. `order` looks for the object once more before it says so, as the client below it can have sent the request twice. After any other failure, the object can exist and cost money. Call `order` again with the same UUID.

### [04.1]-[LOST_REPLIES]

`guarantees()` says what a supplier can prove after a lost reply. Every supplier has to state both answers.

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

`order` follows both. To decide yourself, call `create` and `recover` with the same request and UUID:
- `Some` is the object of the request
- `None` leaves the order open. `Idempotency::repeats` says whether it can go out again after the time that passed
- Refusals can name an object that exists as ordered while nothing says who ordered it. Confirm its identity before you call `adopt`

### [04.2]-[RECORDS]

`order` and `settle` save nothing. For a program that can be killed at any time, run a `Reconciliation` with a `Journal` of your own, which saves the `Order` before each request and after each answer:

```rust
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use tokio::{fs, io, time};
use uuid::Uuid;
use zirbana_accounts::reconciliation::{Conclusion, Journal, Order, Reconciliation};
use zirbana_accounts::{Deadline, Intent, Observation, Supplier};
use zirbana_compute::disks::{Disk, Request};

struct Notes {
    file: PathBuf,
    deadline: Deadline,
}

impl Notes {
    async fn save(&self, order: &Order) -> io::Result<()> { fs::write(&self.file, serde_json::to_vec(order)?).await }
}

impl Journal<Disk> for Notes {
    type Error = io::Error;

    async fn read<O>(&self, work: impl Future<Output = O>) -> io::Result<O> { self.deadline.run(work).await.ok_or(io::ErrorKind::TimedOut.into()) }

    async fn sleep(&mut self, pause: Duration, _: &str) -> io::Result<()> { self.read(time::sleep(pause)).await }

    async fn intend(&mut self, order: &Order, _: Option<&Observation<Disk>>) -> io::Result<()> { self.save(order).await }

    async fn send<O>(&self, work: impl Future<Output = O>) -> io::Result<O> { self.read(work).await }

    async fn acknowledge(&mut self, order: &Order) -> io::Result<()> { self.save(order).await }
}

pub async fn provide(disks: &dyn Supplier<Disk>, request: &Request<'_>, file: PathBuf) -> Result<Observation<Disk>, Box<dyn Error>> {
    let intent: Intent<'_, '_, Disk> = Intent::Create(request);
    let order = match fs::read(&file).await {
        Ok(saved) => serde_json::from_slice(&saved)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => intent.order(Uuid::new_v4())?,
        Err(error) => return Err(error.into()),
    };
    let within = Duration::from_mins(10);
    let mut notes = Notes { file, deadline: Deadline::after(within) };
    match Reconciliation::new(disks, intent, order, within).run(&mut notes).await? {
        Conclusion::Settled(Some(disk)) => Ok(disk),
        ended => Err(format!("the disk was not provided: {ended:?}").into()),
    }
}
```

Killed at any line, the next run goes on with the saved order. `Intent` has the changes, adoptions, releases and removals too. An error of your journal ends the run at once, and all else is a `Conclusion`:

| [INDEX] | [CONCLUSION] | [MEANING]                                                            | [NEXT]                                        |
| :-----: | :----------- | :------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | `Settled`    | Object is as you asked, or gone after a removal                      | Record it with its owner                      |
|  [02]   | `Refused`    | Supplier turned the request down                                     | Correct the cause. A first order left nothing |
|  [03]   | `Failed`     | Supplier accepted the request and failed, or somebody gave it up     | Remove `Order::object`, as it can cost money  |
|  [04]   | `Awaiting`   | Somebody has to act at the supplier, for example pay                 | Run again with the saved order                |
|  [05]   | `Unresolved` | Reply was lost, and nothing shows the object                         | Look at the supplier, then say what you found |
|  [06]   | `Unread`     | Supplier could not be read, or shows an object that nobody can prove | Run again with the saved order                |

- `Order::stage` says how the order stands, from `Unsent` to `Acquired`, with what belongs to that stage
- Set `identified` on the `Reconciliation` to the ID of the object you found for an order without an answer
- Set `given_up` to your reason when you found none. It ends the order if this run does not see the object either
- Suppliers can show an object late, so `given_up` counts from `shows_by` on
- `acknowledge` gets each new stage. An order that `is_open` still needs an answer
- `sleep` also gets the reason for the wait, to show to whoever waits
- `read` bounds a look, and `send` a request under way. When your program is asked to stop, end the first and let the second get its answer
- `may_send` says whether another request can go out at all. Return an error there once your program winds down
- `intend` also gets the object as it stands, so you can compare it with what somebody reviewed
- Refused first orders can stand all the same, as clients of suppliers repeat by themselves
- If no look shows whether such an order stands, the refusal comes as `Unread`, and the saved order looks again before it goes out a second time
- If `may_send` says no by then, the order ends as `Refused`
- Give `Intent::Change` a `forced` change for a supplier that can be made to do it, such as cutting the power of a server that does not shut down
- Forced changes go out after a refusal, a failure or half of the limit

[`zirbana-provisioning`](../../infrastructure/provisioning/README.md) is such a program, with records for a whole graph. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists what each supplier shows.

## [05]-[ADD_A_KIND]

State the word of the field for the kind and its request on `Resource`, and how one supplier spells it on `Kind`. DigitalOcean cannot change or tag a certificate, so this kind states no `Change`, and its name holds the request UUID.

```toml
[dependencies]
async-trait = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

```rust
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Observation, Owner, Ownership, ProviderError, Resource, Submission};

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

#[async_trait]
impl Kind<Team> for Certificate {
    type Native = Native;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "certificates", listings: &[("certificates", &[])], tagged_as: None };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::None };

    fn observe(_: &Team, native: Native, (): &()) -> Result<Observation<Self>, ProviderError> {
        let Native { id, name, state, dns_names } = native;
        let found = Observation::new(id.clone(), id, Owner::named("certificate", &name), state.into(), Self { domains: dns_names });
        Ok(Observation { name: Some(name), ..found })
    }

    async fn create(team: &Team, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": Owner::name("certificate", owner), "type": "lets_encrypt", "dns_names": [domain] });
        team.post(&["certificates"], body).await
    }
}
```

`observe` is a calculation. Give each object an immutable identity and the condition its supplier's words mean. What it needs beyond the native object is read before it:

| [INDEX] | [OPERATION] | [READS]                                                       | [WHEN_IT_FAILS]                                          |
| :-----: | :---------- | :------------------------------------------------------------ | :------------------------------------------------------- |
|  [01]   | `complete`  | What a listing leaves out of one object, as with server rules | That object is a failed row of the listing               |
|  [02]   | `related`   | What listed objects share, as with machines behind disks      | Rows get the default of `Related`, and the error follows |

Lookups make the same reads for their one object and fail with either. `Kind::current` reads the native object again before a patch and refuses another identity or owner. It compares without `related`, so take both from the object itself.

- State `Idempotency::Name` only when a second order must fail on the same name
- Refuse in `check` what the supplier cannot order, so that a plan names it before anything is bought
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
futures = "0.3"
reqwest = "0.13"
```

```rust
use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::http::Client;
use zirbana_accounts::{Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Scope, Submission};

pub const HARBOR: Provider = Provider::Other("Harbor");

#[derive(Debug)]
pub struct Harbor {
    api: Client,
    account: String,
}

impl Harbor {
    pub fn connect(token: &str, account: String) -> Result<Self, ProviderError> { Ok(Self { api: Client::hosted(HARBOR, "https://api.harbor.example/v1/")?.authorized("Bearer", token)?, account }) }

    pub async fn order(&self, kind: &str, owner: Uuid, stated: &Value) -> Result<Submission, ProviderError> {
        let name = Owner::name("harbor", owner);
        self.api.submit(Method::PUT, [kind, &name], Some(stated)).await.map(|operation| Submission::new(name, operation))
    }

    pub async fn change(&self, kind: &str, id: &str, stated: &Value) -> Result<Operation, ProviderError> { self.api.submit(Method::PATCH, [kind, id], Some(stated)).await }
}

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl<N: DeserializeOwned + Clone + Send + Sync + 'static> Natives<N> for Harbor {
    type Endpoint = &'static str;

    fn rows(&self, kind: &'static str, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<N, ProviderError>> {
        stream::once(self.api.get::<Vec<N>>([kind], &[])).map_ok(|rows| stream::iter(rows).map(Ok)).try_flatten().boxed()
    }

    async fn fetch(&self, kind: &'static str, id: &str) -> Result<Option<N>, ProviderError> { self.api.find([kind, id]).await }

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
- Override `Scope::reaches` when one login reaches more than one account
- Read what stays the same for a login through `cache` of `http::Client`, which every clone of that login shares
- Give the client a [`Protocol`](#061-answers) when the supplier wraps its answers, pages its listings or starts work that goes on
- Implement `Scope::progress` for one receipt of an `Operation`, which is the JSON that `Operation::new` was given
- Answer a status you do not know with `Progress::unrecognized`, so the request stays open and names it
- Send more than one write with [`Mutations`](#062-writes)
- With the SDK of a supplier, read its cursors through `http::pages`
- Send a change of that SDK through `uncontended` when the supplier refuses it while another one runs, as Cloud SQL does

`ProviderError::kind` answers what a failure asks of you, in the words of the standard library. `ResourceBusy` and `TimedOut` can succeed later, `PermissionDenied` needs a login or right, and `NotFound`, `InvalidInput` or `Unsupported` another request. A 412 is `ResourceBusy` at Azure, where the object changed after your read, and `Unsupported` at Neon, where the plan lacks what you asked for. All others mean that the supplier did not do its work. Ask `is_rejected` as well before you repeat a change.

For your own SDK, fill `Answer` with the response `status` and retry delay `after`. Set `is_unsent` only when the request never left the client, and `remedy` to the command that signs somebody in when nobody is. Call `answer.error(provider, operation, source)`, and name with `ProviderError::about` what an operation on many objects was about. Use `present` on reads to turn 404 into absence, `gone` on deletions to finish one of an object that is gone, and `ProviderError::mutation` on writes to distinguish rejection from a lost reply.

Inside `fail_fast`, call `http::reachability(host).transpose()?` before connecting. Record any response with `http::record_reachable`. On connection failure, return the error from `http::record_unreachable`. Later requests skip a host that never answered in that scope.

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

| [INDEX] | [FIELD]                  | [STATES]                                                                                           |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | `open`                   | Content, link to the next page, size of the listing and work that goes on, or the supplier's error |
|  [02]   | `page_size`              | Parameter that each listing asks its first page with                                               |
|  [03]   | `is_contended`, `limits` | Refusals of a change while another one runs, and how long to repeat it                             |
|  [04]   | `repeats_unnamed_limits` | Whether a 429 without a time is asked again. Otherwise the caller gets it                          |

- `get`, `find` and `ask` give the content. `ask` is a POST that only reads
- `list` and `rows` give each row of every page, and one bad row is one failure. `follow` does the same from a link
- `pages` reads rows below a field. Its last argument takes them out of a page
- `write` gives the content of a change, `submit` its `Operation` and `start` both. `delete` finishes one of what is gone
- `send` takes a request you build, for headers and parameters of its own, and `query` one that only reads although it is a POST
- Methods other than GET and HEAD are changes, so a failure of theirs says whether the supplier turned them down

### [06.2]-[WRITES]

`Mutations` says which writes go out together and which after them. It sends nothing before the `await`:

```rust
use zirbana_accounts::{Mutations, Operation, ProviderError};

impl Harbor {
    pub async fn move_to(&self, id: &str, pier: u32, labels: &[&str]) -> Result<Operation, ProviderError> {
        let (undock, dock) = (json!({ "pier": null }), json!({ "pier": pier }));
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

DigitalOcean, Cloudflare, Hostinger and Neon adapters accept the configured client through `From<http::Client>`. Other built-in clients expose no such callback.
