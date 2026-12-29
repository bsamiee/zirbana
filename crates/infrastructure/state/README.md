# [STATE]

`zirbana-state` keeps one value per address, for programs that change the same environment and must not disturb each other. A program claims the addresses it writes, and a confirmed write survives a crash. The values are in local files, a bucket or PostgreSQL.

## [01]-[ONE_PROGRAM]

```toml
[dependencies]
jiff = "1"
object_store = "0.14"
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "process", "rt-multi-thread"] }
zirbana-state = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This program deploys a version of `web` with a script. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use zirbana_state::{Claim, Environment, Files, Holder, Scope};

#[derive(Debug, Serialize, Deserialize)]
enum Version {
    Deploying(String),
    Deployed(String),
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let version = std::env::args().nth(1).ok_or("state a version")?;
    let production = Environment { store: Arc::new(Files::new(PathBuf::from("state"))), root: Path::from("shop/production"), .. };
    let holder = Holder { user: "ann".to_owned(), host: "laptop".to_owned(), program: "deploy 1.0".to_owned(), command: format!("deploy {version}"), started: Timestamp::now() };

    let claim: Claim<String, Version> = production.claim(Scope::write(["web"]), &holder).await?;
    let web = "web".to_owned();
    let deployed: Result<(), Box<dyn Error>> = async {
        match claim.state().get(&web) {
            Some(Version::Deployed(held)) if *held == version => return Ok(()),
            Some(Version::Deploying(held)) => return Err(format!("inspect the unfinished deployment of {held}").into()),
            Some(Version::Deployed(_)) | None => (),
        }
        claim.set(web.clone(), Some(Version::Deploying(version.clone()))).await?;
        claim.require_current().await?;
        let status = Command::new("./deploy.sh").arg(&version).status().await?;
        status.success().ok_or_else(|| format!("deploy.sh returned {status}"))?;
        claim.set(web, Some(Version::Deployed(version))).await?;
        Ok(())
    }.await;
    deployed.and(claim.release().await.map_err(Into::into))
}
```

While it runs, a second copy stops at `claim` with `StateFailure::Held`, which names the holder and the address. `address` is `None` when both claim the whole environment. If it is killed inside the script, `Deploying` stays, and the next run knows that the script may have run. Write what you are about to do before you do it.

Use types that implement [`Address` and `Value`](records.rs) for the keys and values. A claim on `web` covers `web/port`. The address `website` stays independent. Every claim reads the whole environment, so give large contents and growing histories a [blob or a log](#03-blobs_and_logs). A stored value that no longer fits your type stops every claim, so give new fields `#[serde(default)]`.

## [02]-[CLAIMS]

Calling `claim` asks once. In contrast, `claim_until(scope, &holder, stop)` waits for the claims in its way until the future `stop` completes, then returns the last `StateFailure::Held`. Pass `sleep_until(deadline)`, or a future that also ends when your program is told to stop. Waiting programs get no order among themselves.

Claims conflict when they write the same address, or when one reads what another writes. `Scope::write(["web"]).reading(["db"])` keeps `db` as it is while you work. `inspect` reads everything without a claim.

| [INDEX] | [EVENT]                       | [LOCAL_FILES] | [SHARED_STORE]                         |
| :-----: | :---------------------------- | :------------ | :------------------------------------- |
|  [01]   | `release`                     | Ends at once  | Ends at once                           |
|  [02]   | Killed, or dropped unreleased | Ends at once  | Blocks others until `lease` has passed |
|  [03]   | Computer asleep or offline    | Stays         | Next program can take it after `lease` |

`lease` is 60 seconds by default, and a Tokio task renews it. Do not block the thread of a single-threaded runtime for that long, or another program takes the addresses while yours works.

`take_over` ends conflicting claims that it saw when it first read the environment. It leaves later claims alone, even when the same program acquired them. Use it when you know the holder has stopped. A displaced holder gets `StateFailure::Ended` at its next write.

Call `require_current` right before an effect you cannot repeat. `fence` serves clients that ask before each request, such as `Docker::fenced`. Keep the claim alive while the client works. Releasing or dropping the claim closes its fences immediately, even during a store read. If release stops partway through, retry `release` or drop the claim to stop renewing its lease.

`require_current` reports shared store read errors. A `fence` lets requests pass during a timeout or store error while the lease remains live. After expiry the holder must acquire a new claim. Requests already sent can finish after the lease ends.

Calls of `update` that change nothing write nothing and fail once the claim ends. Object field order does not affect equality. Array order does. Repeated calls to `reading` add dependencies to the scope.

After `StateFailure::Store`, the write may have reached the store. Repeating `set` with the same value is safe. Give an `update` that increments a counter or appends an item an operation ID and record it with the change so a retry can recognize it.

Call `environment.partition(name)` for another dataset below an environment with its own claims and values. A new partition inherits readers from its nearest sealed ancestor. `stored()` lists direct datasets. Transfer or share each partition using the types of its values.

When one dataset lists others, claim its entire scope. Pass an async closure to `claim.transfer(&destination, &holder, async |snapshot| ...)` or `claim.share(&readers, async |snapshot| ...)` to move or share the children listed in its snapshot. Both operations consume the claim. Writers that also claim the list cannot add a dataset midway through the operation.

Moving state reserves the destination before calling the closure and closes the source after the closure completes. After an interruption, repeat the move with the same destination.

`claim.reset()` consumes a claim on a whole dataset, gives it a new location identity and removes its values, release history and readers. The next writer can initialize the empty dataset with a different key. Child partitions have independent lifetimes.

## [03]-[BLOBS_AND_LOGS]

Blobs and logs are stored beside the values of a claim, each encrypted with a key of its own. Your value holds the handle with that key, so whoever can read the value can open them. Sharing the state with other readers rewrites neither, and a move copies both.

```toml
[dependencies]
futures = "0.3"
```

```rust
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use zirbana_state::{Blob, Claim, Environment, Log, StateFailure};

#[derive(Debug, Serialize, Deserialize)]
pub struct Build {
    source: Blob,
    output: Log<String>,
}

pub async fn build(claim: &Claim<String, Build>, id: String, archive: Vec<u8>) -> Result<(), StateFailure> {
    let earlier = claim.state().get(&id).map(|build| build.output.clone()).unwrap_or_default();
    let (output, mut appender) = claim.extend(earlier).await?;
    let source = claim.save(archive).await?;
    claim.set(id, Some(Build { source, output })).await?;
    appender.append(&["compiling".to_owned(), "linking".to_owned()]).await?;
    Ok(())
}

pub async fn output(environment: &Environment, build: &Build, after: u64) -> Result<Vec<(u64, String)>, StateFailure> {
    environment.events(&build.output, after).try_collect().await
}
```

`save` returns the same `Blob` for equal contents under one claim, and `open` returns the contents. Nothing removes a blob by itself. `retain` keeps the blobs you pass and removes the others. It needs a claim on the whole environment, as another writer could be about to record one.

Events of a log are numbered from 1. `extend` ends the previous writer, even a running one, and continues its numbers. Its next `append` returns `StateFailure::Ended`. Record the log that `extend` returns before you append, or the next writer starts without those events. Readers see events of the writers their copy of the log names.

- `append` stores its events together and returns the last number, once its claim is confirmed to stand
- After `StateFailure::Ended` the next writer may have those events or not
- After `StateFailure::Store` the next `append`, also of `&[]`, first completes the failed one. Do not pass its events again
- `close` ends the writer for good. `end()` of the log it returns is the final number
- `last` reads the number of the last stored event, also after a writer died
- `events` reports a missing entry as `StateFailure::Altered`

## [04]-[STORES]

| [INDEX] | [STORE]              | [VALUE]                                                       |
| :-----: | :------------------- | :------------------------------------------------------------ |
|  [01]   | Local files          | `Files::new(folder)`, for programs on one computer            |
|  [02]   | S3, R2, compatible   | `AmazonS3`, feature `aws` of `object_store`                   |
|  [03]   | Google Cloud Storage | `GoogleCloudStorage`, feature `gcp` of `object_store`         |
|  [04]   | Azure Blob Storage   | `MicrosoftAzure`, feature `azure` of `object_store`           |
|  [05]   | PostgreSQL 13        | `Postgres::open(options)`, feature `postgres` of this package |

Create the bucket or database yourself. Its credential must read, write, list and delete objects under `root`. PostgreSQL needs `CREATE` on the schema `public` for the table `state_records`. Each environment is a prefix, so one bucket or database can hold many. Stores without conditional writes, such as Backblaze B2, are refused at the first claim.

No earlier version of a value is kept, so a wrong value or a deleted object is final. Turn on versioning in the bucket with a lifecycle rule for old versions, or back up the database or folder. To go back, stop every program and restore one version of `head` with the objects it names. Compare restored state with the real servers before a program acts on it.

`origin.transfer(&destination, &holder)` moves an environment into another store and closes the origin. Repeat it after an interruption. Without a key for the destination, it holds plain text there. `location()` returns an identity that changes with each move, `None` before initialization and an error while arriving or after departure.

## [05]-[REVIEWED_PLANS]

While a person reviews a plan, nobody should hold a claim. Save `inspect().state.within(&scope).basis()` with the plan, a fingerprint of each value. Later claim the same scope and pass it to `require_basis`, which names the first address that changed. Its closure can accept what an interrupted run of the same plan wrote.

To return to earlier values, keep a copy with `draft.release(revision, addresses)` inside `update`, and read it with `applied`. Copies stay until `draft.forget`.

## [06]-[ENCRYPTION]

Without `key`, everything is plain text, and local files have mode `0600`. With one, values, addresses and copies are encrypted.

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::sync::Arc;

use object_store::aws::AmazonS3Builder;
use object_store::path::Path;
use zirbana_state::{Environment, StateKey};

pub fn production() -> Result<Environment, Box<dyn Error>> {
    let bucket = AmazonS3Builder::from_env().with_bucket_name("shop-state").build()?;
    let key: StateKey = std::fs::read_to_string("key.txt")?.parse()?;
    Ok(Environment { store: Arc::new(bucket), root: Path::from("shop/production"), key: Some(Arc::new(key)), .. })
}
```

`age-keygen -pq` of [age](https://age-encryption.org) 1.3 or later prints such a key, and `StateKey::generate` returns one.

- `share` replaces the list of public keys that open the state. Removed readers open nothing written from then on
- State that began without a key is encrypted by the first `claim` with one. Backups and old versions keep the plain text
- After either, change the passwords in the state, as former readers and copies still know them
- If every key is lost, nothing opens the state. Keep a second one elsewhere
- `Sealed::new(&value, Some(&ours | &theirs))` encrypts one value for readers of its own, in state others can read. `share` leaves it alone
- Readers of the store still see `root`, sizes and times of records, and user, host, command and addresses of each claim
- Writers to the store can delete records or put an older version back
