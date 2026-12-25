# [STATE]

`zirbana-state` keeps one value per address for programs that change an environment at the same time. Each program claims the addresses it writes. Writes that were acknowledged stay, and a program that lost its claim cannot write again. State lives in local files, an S3-compatible bucket, Google Cloud Storage, Azure Blob Storage or PostgreSQL.

```rust
#![feature(default_field_values)]

use std::path::PathBuf;
use std::sync::Arc;

use object_store::path::Path;
use serde::{Deserialize, Serialize};
use zirbana_state::{Claim, Environment, Files, Holder, Scope, StateFailure};

#[derive(Debug, Serialize, Deserialize)]
enum Database {
    Requested { size: String },
    Created { id: String },
}

async fn create_database(folder: PathBuf, holder: &Holder, create: impl AsyncFn(&str) -> String) -> Result<(), StateFailure> {
    let production = Environment { store: Arc::new(Files::new(folder)), root: Path::from("shop/production"), .. };
    let claim: Claim<String, Database> = production.claim(Scope::write(["database"]), holder).await?;
    if claim.state().get(&"database".to_owned()).is_none() {
        claim.set("database".to_owned(), Some(Database::Requested { size: "small".to_owned() })).await?;
        let id = create("small").await;
        claim.set("database".to_owned(), Some(Database::Created { id })).await?;
    }
    claim.release().await
}
```

Runs that find `Requested` follow one that stopped before it recorded a reply. Look for that database at its supplier before you ask again.

Any ordered type that prints and serializes can be an address, and any serializable type a value. An address contains those that continue its text after a `/`, so a claim on `app` covers `app/web`.

## [01]-[CLAIMS]

- `claim` refuses an address that another holder writes, or reads while this claim would write it, and names that holder
- `Scope::write(addresses).reading(others)` and `Scope::everything()` state what a claim covers. `state` shows those addresses alone
- `set` returns once the write is stored and the claim still stands. An equal value is not written again, so it needs no more than a claim to read
- `update` stores the changes of its closure together, or none of them. One that changes nothing sends nothing. Call `require_current` on the draft when you act on the answer
- `require_current` refuses once the claim ended. Call it before a change that cannot be repeated
- `take_over` ends the claims on the given addresses at once. Later writes by their holders are refused
- `release` ends the claim, or reports `Ended` after a takeover. Later writes are refused, even when it reports an error and has to run again
- `Ended` after a change can also mean that it was stored just before a takeover. Read the state again

Local claims end with their process. Remote claims renew while their process runs, and `lease` sets how long an unrenewed one holds its addresses by the store's clock. Object stores date a write to the second, so choose a lease of ten seconds or more.

After a lost reply, `set` returns the store's failure and the change may have landed. The claim sends it again before its next change, so changes stay in order.

## [02]-[PLANS_AND_RELEASES]

- `basis` fingerprints each value of a snapshot. Take it from `within(scope)` when making a plan, and pass it to `require_basis` before applying
- `require_basis` asks its closure about each value that differs, so an interrupted plan can accept its own changes
- `release` on a draft records the values under the addresses it names. `applied` reads the latest release of one address
- Releases stay until `forget` drops them, and each keeps the values it covered

## [03]-[STORES]

| [INDEX] | [STORE]                   | [VALUE]                                           |
| :-----: | :------------------------ | :------------------------------------------------ |
|  [01]   | Local files               | `Files::new(folder)`                              |
|  [02]   | S3-compatible bucket      | `object_store::aws::AmazonS3`                     |
|  [03]   | Google Cloud Storage      | `object_store::gcp::GoogleCloudStorage`           |
|  [04]   | Azure Blob Storage        | `object_store::azure::MicrosoftAzure`             |
|  [05]   | PostgreSQL                | `Postgres::open(options)` with feature `postgres` |
|  [06]   | Another conditional store | `impl Store`                                      |

Files belong to one computer. Their claims are file locks, and a folder that other machines mount as well may keep those locks to each machine.

`Postgres::open` works with PostgreSQL 13 or later and creates the table `public.state_records` with its first login, which needs `CREATE` on the schema `public`. Later logins need `SELECT`, `INSERT`, `UPDATE` and `DELETE` on that table. A pooler that shares connections between transactions has to track prepared statements, as PgBouncer does with `max_prepared_statements` above 0.

Absent records read as absent, and a missing bucket or container as an error. `StateFailure::Store` holds the error of the store.

First claims on an environment repeat a write that their store must refuse. If the store accepts it, `claim` returns `StateFailure::Unconditional`.

Changes are written as separate records beside a small head, so each costs its own size and one read of the head. `release` merges them and removes what crashed programs left, so an idle environment holds a head and one checkpoint.

`transfer` moves an environment to another store. It copies the state, closes the origin and then opens the destination, so one of them accepts claims at most. Run it again after an interruption. Until then both can refuse claims, the destination with `StateFailure::Arriving`, which names who began the move. Later claims on the origin return `StateFailure::Moved`.

Each state keeps the identity of its first record and of every move. A half-finished move accepts the state that began it alone, and a store whose state moved on accepts only that state back, never an older copy.

`stored` lists the environments under a root, so a caller can move or share all of them.

## [04]-[READERS]

Set `key` to seal values. A `StateKey` is a file of post-quantum [age](https://age-encryption.org) identities, as `age-keygen -pq` prints them. `share` replaces the readers of an environment and encrypts its state with a new key, so each reader keeps a private identity and a removed one cannot read later state. It refuses readers without the caller's own key.

New environments take the readers of one beside them that `key` can open, or those of `key` alone. `readers` returns them before and after the first claim.

Sealed values stay closed to anybody who can only read the store. Give write access to readers alone. A changed or exchanged record and a changed list of readers return `StateFailure::Altered`. Nothing reveals that somebody returned the store to an earlier state, removed changes of an open claim or put a new environment in place of the whole one.

`Readers::seal` seals a file such as a saved plan to the same readers, and `StateKey::open` opens it. `StateFailure::Key` says whether a key is missing, unusable or not among the readers. Holders, addresses in claims and readers stay readable in the head. Without a key, values are stored as plain text, so `transfer` to an environment without one also removes the seal.
