# [PROVIDER_ACCOUNTS]

`zirbana-accounts` opens authenticated clients of cloud and hosting providers, and states one contract for every resource they hold. A capability package supplies the native calls of a machine, a disk or a database server. A caller then discovers, reads, adopts, changes and removes each of them in the same way.

Each provider is a feature: `aws`, `azure`, `cloudflare`, `digitalocean`, `google`, `hostinger` and `incus`. `aws-pricing` reads the AWS price list, `aws-compute` supplies EC2 resources in every enabled region of an AWS account, `aws-dns` and `google-dns` follow DNS changes, `google-compute` supplies Compute Engine resources and follows their operations, and `google-sql` follows Cloud SQL operations. No feature is on by default.

## [01]-[USE]

```toml
[dependencies]
futures = "0.3"
uuid = { version = "1", features = ["v4"] }
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
```

List the disks of a team and take over one of them.

```rust
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{ProviderError, Recorded, Submission, Supplier};
use zirbana_compute::disks::Disk;

pub async fn adopt(token: &str, name: &str, owner: Uuid) -> Result<Option<Submission>, ProviderError> {
    let team = Team::new(Client::connect(token)?, None);
    let disks: &dyn Supplier<Disk> = &team;
    let found = disks.discover().try_filter(|disk| std::future::ready(disk.name.as_deref() == Some(name))).try_next().await?;
    match found {
        Some(disk) => disks.adopt(&Recorded { identity: disk.identity, owner: Some(owner) }).await.map(Some),
        None => Ok(None),
    }
}
```

## [02]-[ACCOUNTS]

Each scope joins an account to the region and zone a caller selected. Without a region it covers the whole account.

| [INDEX] | [SCOPE]               | [CREDENTIAL]                                                                               |
| :-----: | :-------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `aws::Account`        | `aws::Credential`: access key, web identity, assumed role or the SDK's own chain           |
|  [02]   | `azure::Subscription` | `azure::Credential`: access token, client secret, workload identity or an ambient one      |
|  [03]   | `google::Project`     | `google::Credential`: service account, external account or application default credentials |
|  [04]   | `digitalocean::Team`  | API token                                                                                  |
|  [05]   | `incus::Project`      | Unix socket or client certificate                                                          |

- `azure::Client::connect` takes an authority host or reads `AZURE_AUTHORITY_HOST` and uses its Resource Manager endpoint and token scope
- `azure::Credential::Environment` takes the first of a client secret, a workload identity, a managed identity and a developer's login
- `AZURE_CLIENT_ID` alone names a user-assigned identity
- Set `AZURE_TOKEN_CREDENTIALS` to `prod` on a virtual machine that has a managed identity, or to `dev` to use the login alone
- `google::Client::open` builds a Google Cloud SDK client once and shares it, and `cached` shares any other value
- `cloudflare::Client` and `hostinger::Client` take an API token
- `http::Client` sends JSON requests to any other API with the same retries and errors. `ask` posts a query and repeats it like a read
- `http::Client::request` starts a request. Pass it to `send`, `query` or `ask`, which add the credential
- `http::Client::issued` takes an `Issuer` for a credential that ends. It is renewed in time, and once more when the provider answers 401
- `http::pages` follows the pages of a listing and refuses a repeated one
- `look_once` runs work that looks once at each host it needs. A host that never answered fails every later request with the same `Unreachable`
- Hosts that answered once are asked again after a failure. All Google Cloud APIs count as one host. Tasks the work spawns look for themselves

## [03]-[RESOURCES]

`Supplier<T>` is what a provider implements for one kind of resource. The operations below are methods of `dyn Supplier<T>`, so their rules hold for every provider.

| [INDEX] | [OPERATION] | [RESULT]                                                                                                      |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | `discover`  | Every resource in the scope, foreign ones included. A region that cannot be read is a failure beside the rest |
|  [02]   | `read`      | One resource by native ID, or by the request that owns it                                                     |
|  [03]   | `made`      | Resource an earlier `create` made for its owner, also after a lost answer                                     |
|  [04]   | `adopt`     | Writes the owner mark. Another owner's mark is refused                                                        |
|  [05]   | `create`    | Submits one request under its owner. `replay` states how it can be sent again                                 |
|  [06]   | `change`    | Compares the live resource with the change and submits it only when they differ                               |
|  [07]   | `remove`    | Deletes the recorded resource, and does nothing when it is gone                                               |
|  [08]   | `status`    | Reports an operation as pending, awaiting a person, failed, finished or expired                               |
|  [09]   | `survey`    | Every resource with its holder and, for each one a team declares, what the declaration changes or conflicts with |

- `Recorded` holds the native identity and owner a caller stored. A change is refused when either no longer matches
- `Observation::owner` is empty on an unmarked resource. It is `Owner::Request` for a UUID and `Owner::Other` for other text under the same key
- `Resource::compare` states how a resource you read stands against one change. Compare each field you intend to manage before adopting it
- `Supplier::marks` is false where the provider records no owner. An empty `Observation::revision` means that it reports no version
- `survey` tells your project from another one, someone else and nobody by its `Records`, the objects it recorded and the requests it sent
- `Resource::MANAGED` names the observed fields a change can write. `Surveyed::declared` pairs each declared field with what the declaration meets
- `Survey::absent` lists declared IDs the account does not hold. `Survey::failures` lists failed reads beside the resources that were read
- `Supplier::list` is the one method a resource needs. Creation, marks, changes and removal are refused until a provider supplies them
- Implement `Kind<Account>` for a type to supply it from every account of a provider. It states the calls and fields that differ
- `Kind::Native` is the provider's own object. `Natives<Native>` states how an account lists, reads, marks and deletes it
- `Kind::check_removal` refuses a deletion that would take more than the resource. Implement `Supplier` directly for a part of another object
- `aws::Account::regional` reads any rows from every region the account covers, each with its region
- `aws::Account::writer` builds an EC2 client that repeats a write only when it was throttled or never connected. Send every change through it
- `Subscription` accepts a name in place of an ID within its resource group
- `Project` accepts the path of a Compute Engine resource, and its zone selects the region it names
- Marks are stored as the tag, label or key `owning-request`. A team's own `owner` tag stays as it is

## [04]-[OUTCOMES]

- `ProviderError::rejected` is true when the provider refused a change or never received it. Otherwise read the resource before sending it again
- Refusals are a 4xx answer, a conflict included, and a lack of capacity. Without a connection or a credential nothing was sent
- `Unreachable` holds the failure of the first look at a provider, so nothing was sent
- After a 408, any other 5xx or a lost answer the outcome is open
- `present` turns the answer that a resource does not exist into `None`, for reads and for a deletion that somebody else finished
- `ProviderError::retry_after` holds the pause a provider asked for. `Looks` spaces the reads of an operation, by that pause or its own
- `ProviderError::refusal` separates an absent resource, a replaced one, another owner, a state to change first and an unsupported request
- `Submission` holds the resource ID and the operation to follow. Without an operation, read the resource until it has the requested state
- Store an operation as JSON and follow it from any process with `Scope::status`. The account that made it knows every kind it can hold
