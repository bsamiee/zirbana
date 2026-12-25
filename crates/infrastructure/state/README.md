# [STATE]

`zirbana-state` keeps one value per address, for programs that change the same environment and must not disturb each other. A program claims the addresses it writes, and a write that was confirmed survives a crash. The values lie in local files, a bucket or PostgreSQL.

## [01]-[ONE_PROGRAM]

```toml
[dependencies]
jiff = "1"
object_store = "0.14"
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "process", "rt-multi-thread"] }
zirbana-state = "0.0.0"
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
    let is_deployed = matches!(claim.state().get(&web), Some(Version::Deployed(held)) if *held == version);
    if !is_deployed {
        claim.set(web.clone(), Some(Version::Deploying(version.clone()))).await?;
        if Command::new("./deploy.sh").arg(&version).status().await?.success() {
            claim.set(web, Some(Version::Deployed(version))).await?;
        } else {
            eprintln!("deploy.sh failed. Correct it and run this command again");
        }
    }
    Ok(claim.release().await?)
}
```

While it runs, a second copy stops at `claim` with `StateFailure::Held`, which names the holder and the address. `address` is `None` when both claim the whole environment. If it is killed inside the script, `Deploying` stays. The next run finds it there and runs the script again, so the script must bear a second run. That is why you write what you are about to do before you do it.

Addresses can be any ordered type that prints and serializes, and values any type that serializes. An address contains those that continue it after a `/`, so a claim on `web` covers `web/port` and not `website`.

## [02]-[CLAIMS]

`claim` does not wait. It is refused when another program writes one of your addresses, or when one of you reads what the other writes. Programs that read the same address go on side by side.

- `Scope::write(["web"]).reading(["db"])` keeps `db` as it is while you work, without the right to change it
- `state` shows the claimed addresses, as they were at the claim, with your own writes. `found` shows the whole environment at that moment
- `inspect` reads everything without a claim. It also lists claims of crashed programs, until another claim needs their addresses

Claims protect the values, and nothing outside the store. A request that you already sent to a server takes effect, whoever holds the claim by then. Call `require_current` right before an effect that you cannot repeat. It refuses once the claim ended, but a takeover can still come between that answer and the effect. `fence` returns the same question as a closure for clients that ask before each request, such as `Docker::fenced` of [zirbana-docker](../../containers/docker/README.md#01-plans). It lets the request pass when the store does not answer.

### [02.1]-[END]

| [INDEX] | [EVENT]                         | [LOCAL_FILES] | [SHARED_STORE]                         |
| :-----: | :------------------------------ | :------------ | :------------------------------------- |
|  [01]   | `release`                       | Ends at once  | Ends at once                           |
|  [02]   | `Claim` dropped without release | Ends at once  | Blocks others until `lease` has passed |
|  [03]   | Process killed                  | Ends at once  | Blocks others until `lease` has passed |
|  [04]   | Computer asleep or offline      | Stays         | Next program can take it after `lease` |
|  [05]   | `take_over` by somebody         | Ends at once  | Ends at once                           |

`lease` is 60 seconds by default and is counted by the clock of the store from the last renewal. Object stores date a write to the second, so choose ten seconds or more. A task of the Tokio runtime renews the claim every third of it. Blocking work on a single-threaded runtime holds that task up, so another program can take the addresses while yours still works.

`take_over(&scope)` ends each claim that conflicts with the scope, also of programs that only read there, and returns the holders. It ends the whole claim, with its other addresses, and gives you none: call `claim` afterwards. Use it when you know that the holder has stopped.

Nothing tells a holder that it lost its claim. It learns so from `StateFailure::Ended` at its next `set`, `update`, `require_current`, `require_basis` or `release`. What it wrote before stays, and the next holder reads it. A write that met the takeover can be stored although it answered `Ended`, so claim and read again before you decide anything.

### [02.2]-[WRITES]

`set` returns once the value is stored and the claim still stands. `update` stores all changes of its closure or none of them. Equal values are not written again.

An `update` that changes nothing asks the store nothing, so it succeeds even after the claim ended. When you act on what you read inside it, call `require_current` on the draft.

If `set` returns `StateFailure::Store`, the store did not answer or refused, and the value may be stored or not. The claim keeps it and sends it again before anything else, at your next write or at `release`. Repeat the call until it succeeds. If you want another value there by now, set that one: it is written after the first.

## [03]-[STORES]

| [INDEX] | [STORE]              | [VALUE]                                                       | [NEEDS]                                    |
| :-----: | :------------------- | :------------------------------------------------------------ | :----------------------------------------- |
|  [01]   | Local files          | `Files::new(folder)`                                          | Programs on one computer                   |
|  [02]   | S3, R2, compatible   | `AmazonS3`, feature `aws` of `object_store`                   | Writes with `If-Match` and `If-None-Match` |
|  [03]   | Google Cloud Storage | `GoogleCloudStorage`, feature `gcp` of `object_store`         | Bucket                                     |
|  [04]   | Azure Blob Storage   | `MicrosoftAzure`, feature `azure` of `object_store`           | Container                                  |
|  [05]   | PostgreSQL           | `Postgres::open(options)`, feature `postgres` of this package | PostgreSQL 13 or later                     |
|  [06]   | Your own             | `impl Store`                                                  | Writes that depend on the version replaced |

Create the bucket or database yourself. Its credential must read, write, list and delete objects under `root`. `Postgres::open` creates the table `public.state_records` when it is missing, which needs `CREATE` on that schema. A pooler that shares connections between transactions has to track prepared statements, as PgBouncer does with `max_prepared_statements` above 0. Each environment is a prefix, so one bucket or database can hold many, and `stored` lists those under a root.

During the first claim on an environment, the package repeats a write that the store must refuse. Stores without conditional writes, such as Backblaze B2, could give one address to two programs, so `claim` returns `StateFailure::Unconditional` there.

This package keeps no earlier version of a value. `release` merges the writes into one checkpoint and deletes the former one. In a store without versions, a wrong value or a deleted object is therefore final.

- Buckets: turn on versioning. Every write and every renewal leaves an old version, so let a lifecycle rule delete those after some weeks
- To go back, stop every program and restore one version of `head` with the objects it names: `checkpoints/<id>` and all of `claims/<id>/`
- Files: copy the folder while no program holds a claim

Older state does not know what was made since. Compare it with the real servers before a program acts on it.

## [04]-[ENCRYPTION]

Without `key`, everything is plain text, and local files have mode `0600`. With one, the records are encrypted.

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

`age-keygen -pq`, from [age](https://age-encryption.org) 1.3 or later, prints such a key, and `StateKey::generate` returns one. Other age and SSH keys are refused.

Values, their addresses and releases are encrypted. Everybody who can read the store still sees:
- `root`, and number, size and time of the records
- Holder of each claim, with user, host, program, command and the claimed addresses
- Public keys of the readers, and the store that the state moved to

Rules for keys:
- State that began without a key is encrypted by the first `claim` that brings one. That claim is refused with `Held` while another one stands, and from then on every program needs a key. `readers` names those who will read it. Backups and old versions in the bucket keep the plain text, so change the passwords in it
- `share(&readers, &holder)` replaces the list of public keys and writes the state again under a new data key. No other claim can stand meanwhile
- Lists without your own key are refused, so that you cannot lock yourself out
- Removed readers can open nothing written from then on. Old versions in the bucket stay open to them, so change the passwords in it
- New environments take the readers of one beside them that your key opens, or your key alone
- `Readers::seal` and `StateKey::open` protect a file, such as a saved plan, for the same readers

One key of the list is enough to open everything. Keep a second one elsewhere: if every key is lost, nothing opens the state, and you have to start at another `root` and record again what exists. `take_over` works without a key, as it reads no value.

Encryption hides the values from those who can read the store. Whoever can write to it can still delete records or put an older version back. A record or list of readers that somebody changed is refused as `Altered`.

## [05]-[MOVES]

`origin.transfer(&destination, &holder)` moves one environment into another store. It needs an origin that nobody else has claimed and a destination without state. It copies the state, closes the origin and then opens the destination, so at most one of them accepts writes. Of the origin, only a note of where the state went is left.

After an interruption, call it again with the same stores. Until then the origin answers as before, or both refuse claims: the origin with `Moved`, the destination with `Arriving`, which names who began the move.

Encryption depends on the destination. With a key, it takes the readers of the origin, or those of a new environment if the origin was plain. Without a key, it holds plain text.

## [06]-[PLANS_AND_RELEASES]

When a person reviews a plan before it runs, nobody should hold a claim meanwhile. Take `inspect().state.within(&scope).basis()` with the plan. It holds a fingerprint of each value. Later claim the same scope and pass the basis to `require_basis`, which returns `Changed` with the first address that differs. Its closure can accept a value that an interrupted run of the same plan wrote.

`draft.release(revision, addresses)` inside `update` keeps a copy of all values under these addresses, and `applied` returns the latest copy that covers an address. Copies stay until `draft.forget` drops them. As each checkpoint holds all of them, forget those you no longer return to.

## [07]-[LIMITS]

- Every claim and every `inspect` reads the whole environment. Keep files and logs elsewhere
- If one stored value no longer fits your type, they all fail with `Unread` and change nothing. Give a new field `#[serde(default)]`

[Releases](../../../docs/design/releases.md#04-claims_and_state) describes what a Zirbana deployment does with claims, and [`zirbana-provisioning`](../provisioning/README.md) runs changes that survive an interruption on top of them.
