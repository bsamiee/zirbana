# [STATE]

`zirbana-state` lets programs change one environment at the same time. Each program claims the addresses it writes, records a request before sending it, and reads back what an interrupted run left open. State is kept in local files, an S3-compatible bucket, Google Cloud Storage, Azure Blob Storage or PostgreSQL.

```rust
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;
use object_store::path::Path;
use serde_json::{Value, json};
use zirbana_state::records::Intent;
use zirbana_state::{Environments, Files, Holder, Model, Scope, StateFailure};

#[derive(Debug, Clone, PartialEq)]
struct Services;

impl Model for Services {
    type Account = String;
    type Action = String;
    type Address = String;
    type Basis = ();
    type Inputs = Value;
    type Outputs = Value;
    type Receipt = String;

    fn contains(parent: &String, child: &String) -> bool { child.strip_prefix(parent.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) }
}

async fn create_database(folder: PathBuf, holder: &Holder, create: impl AsyncFn(uuid::Uuid) -> String) -> Result<(), StateFailure> {
    let environments = Environments { store: Arc::new(Files::new(folder)), prefix: Path::from("shop"), key: None, lease: core::time::Duration::from_mins(1) };
    let claim = environments.claim::<Services>("production", Scope::write(["database".to_owned()]), holder).await?;
    let intent = Intent::new(json!({ "size": "small" }));
    let request = claim.intend("database".to_owned(), "create".to_owned(), intent, (), Timestamp::now()).await?;
    claim.dispatch(request, Timestamp::now()).await?;
    let native = create(request).await;
    claim.complete(request, Some(native), Some(json!({ "port": 5432 })), Timestamp::now()).await?;
    claim.release().await
}
```

`Model` names the types a program records and the rules between them. `contains` makes addresses a hierarchy, so a claim on `app` covers `app/web`.

## [01]-[CLAIMS]

- `claim` refuses an address that another holder writes, or reads while this claim would write it, and names that holder
- `state` shows the claimed addresses alone. `update` stores every change of its closure together and refuses an address outside the claim
- Each change is a separate record beside a small head, so its cost follows its own size. `release` and `checkpoint` merge them
- `require_current` refuses once the claim ended. Call it before a change that cannot be repeated
- Local claims end with their process. Remote claims renew while their process runs
- `lease` sets how long an unrenewed remote claim holds its addresses, by the store's clock
- `take_over` ends the claims on the named addresses at once. A later write by their holders is refused

## [02]-[REQUESTS]

- `intend` returns the open request of an address when its action and intent are equal, and refuses while a different one is open
- Settled requests give way, so the next `intend` starts a new one
- `receive` keeps a native receipt. `Model::follows` and `Model::completes` decide which receipts a request accepts and which one completes it
- `complete` settles a request as applied and writes the address's record. Without outputs, it removes the record
- `finish` settles a request as rejected, or as an operator found it: `Absent`, or `Found` with the receipt of the existing object
- `record` holds the last applied intent, receipt and outputs of an address. A record with `protected` set stays until an applied change clears it
- `rename` moves a record, its requests and the dependencies on it to another address

## [03]-[PLANS_AND_RELEASES]

- `basis` describes every address a snapshot holds. Take it from `within(scope)` when making a plan, and pass it to `require_basis` before applying
- `require_basis` accepts an address that changed through requests of the same plan, so an interrupted plan can resume
- `begin_release` and `commit_release` name the addresses a release covers. `applied` and `pending` read the release of one address
- Checkpoints keep open requests, those made since the last applied release and those a retained release names
- `forget_release` drops a release that nothing uses

## [04]-[STORES]

| [INDEX] | [STORE]                   | [VALUE]                                            |
| :-----: | :------------------------ | :------------------------------------------------- |
|  [01]   | Local files               | `Files::new(folder)`                               |
|  [02]   | S3-compatible bucket      | `object_store::aws::AmazonS3`                      |
|  [03]   | Google Cloud Storage      | `object_store::gcp::GoogleCloudStorage`            |
|  [04]   | Azure Blob Storage        | `object_store::azure::MicrosoftAzure`              |
|  [05]   | PostgreSQL 18 or later    | `Postgres::open(pool)` with the `postgres` feature |
|  [06]   | Another conditional store | `impl Store`                                       |

Opening an environment for the first time repeats a write that its store must refuse. If the store accepts it, `claim` returns `StateFailure::Unconditional`.

`transfer` moves an environment to another store. It copies the state, closes the origin and then opens the destination, so one of them accepts claims at most. Run it again after an interruption. Later claims on the origin return `StateFailure::Moved`.

## [05]-[READERS]

Set `key` to seal records. A `StateKey` is a file of post-quantum [age](https://age-encryption.org) identities, as `age-keygen -pq` prints them. `share` replaces the readers of an environment and encrypts its state with a new key, so each reader keeps a private identity and a removed one cannot read later state.

`Readers::seal` seals a file such as a saved plan to the same readers, and `StateKey::open` opens it. Holders, addresses and readers stay readable in the head.
