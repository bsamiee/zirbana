# [STATE]

`zirbana-state` keeps one value per address, for programs that change the same partition and must not disturb each other. A program claims the addresses it writes, and a confirmed write survives a crash. The values are in local files, a bucket or PostgreSQL.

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
use zirbana_state::{Files, Holder, Partition, Scope};

#[derive(Debug, Serialize, Deserialize)]
enum Version {
    Deploying(String),
    Deployed(String),
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let version = std::env::args().nth(1).ok_or("state a version")?;
    let production = Partition { store: Arc::new(Files::new(PathBuf::from("state"))), root: Path::from("shop/production"), .. };
    let holder = Holder { user: "ann".to_owned(), host: "laptop".to_owned(), program: "deploy 1.0".to_owned(), command: format!("deploy {version}"), started: Timestamp::now() };

    let web = "web".to_owned();
    let deploying = production.claim::<String, Version>(Scope::write([&web]), &holder).await?.during(async |claim| {
        match claim.state().get(&web) {
            Some(Version::Deployed(current)) if *current == version => return Ok(()),
            Some(Version::Deploying(started)) => return Err(format!("inspect the unfinished deployment of {started}").into()),
            Some(Version::Deployed(_)) | None => (),
        }
        claim.set(web.clone(), Some(Version::Deploying(version.clone()))).await?;
        claim.require_current().await?;
        let status = Command::new("./deploy.sh").arg(&version).status().await?;
        status.success().ok_or_else(|| format!("deploy.sh returned {status}"))?;
        claim.set(web.clone(), Some(Version::Deployed(version))).await?;
        Ok(())
    });
    deploying.await
}
```

While it runs, a second copy stops at `claim` with `StateFailure::Held`, which names the holder and the address. `address` is `None` when the conflict is about the whole partition. If it is killed inside the script, `Deploying` stays, and the next run knows that the script may have run. Write what you are about to do before you do it.

Use types that implement [`Address` and `Value`](records.rs) for the keys and values. A claim on `web` covers `web/port`. The address `website` stays independent. Every claim reads the whole partition, so give large contents a [blob](#03-blobs). A stored value that no longer fits your type stops every claim, so give new fields `#[serde(default)]`.

## [02]-[CLAIMS]

`partition.claim(scope, &holder)` answers a claim, and `claim.during(work)` works and then releases it, whatever the work answers. When work and release both fail, you get an `Unreleased` with both failures, which your error type takes through `From`, as `Box<dyn Error>` does. A failed release after work that succeeded is logged, as the values are written and the addresses are free once the lease ends. When you drop the future, the claim is dropped with it. For a claim that outlives one function, keep it and call `release` yourself.

`claim` asks once. `partition.claim_until(scope, &holder, stop)` waits for the claims in its way until the future `stop` completes, then returns the last `StateFailure::Held`. `unless_held` turns that failure into `None`, for work that somebody else already does. Pass `sleep_until(deadline)`, or a future that also ends when your program is told to stop. Waiting programs get no order among themselves.

Change values together in one step with `claim.update(|state| ..)`. The closure edits a snapshot of the partition with `set` and `retain`, or replaces it as a whole, and what differs afterwards is written at once. A difference outside the claim refuses the whole change with `StateFailure::Conflict`. A closure that can fail goes to `try_update`, which then writes nothing.

Claims conflict when they write the same address, or when one reads what another writes. `Scope::write(["web"]).reading(["db"])` keeps `db` as it is while you work. `inspect` reads everything without a claim, and `partition.read(&scope)` some addresses alone.

`state()` shows the whole partition: what you claimed as it is, and the rest as this claim last read it. `refresh(&scope)` reads the addresses beside your claim again, and `state().within(&claim.scope())` leaves them out. `found()` is the partition as it was when the claim began.

`Scope::everything()` conflicts with every other claim, also with one on no address (`Scope::default()`). Hold such a claim to keep the partition from being moved, shared or reset while you work beside its values.

`Scope::everything().except(["copies"])` leaves `copies` and all addresses below it to others. Use it when a claim lasts for hours and some values have to change meanwhile. The claim does not write them, and cannot `reset` the partition.

| [INDEX] | [EVENT]                       | [LOCAL_FILES] | [SHARED_STORE]                         |
| :-----: | :---------------------------- | :------------ | :------------------------------------- |
|  [01]   | `release`                     | Ends at once  | Ends at once                           |
|  [02]   | Killed, or dropped unreleased | Ends at once  | Blocks others until `lease` has passed |
|  [03]   | Computer asleep or offline    | Stays         | Next program can take it after `lease` |

`lease` is 60 seconds by default, and a Tokio task renews it. Time counts while a computer sleeps, so a claim has ended when its computer wakes after more than that. Do not block the thread of a single-threaded runtime for that long, or another program takes the addresses while yours works. PostgreSQL gets leases too, although a session can hold an advisory lock. Such a lock ends with the connection, and a failover or a pooler would free every address while its holders go on working.

Give addresses up while your work goes on with `claim.narrow(scope)`. It keeps the addresses of a scope inside its present one and leaves the rest to others. What the claim wrote there before stays. After an error, others may already have the addresses you gave up, or still see the old scope. Your claim then keeps to what both allow, and repeating the call settles it.

`partition.changes(&scope, interval)` yields at once, so read after its first item, and then whenever the values in `scope` or the claims on them change. Your own claim beside that scope does not wake you.

`claim.while_held(work)` drops long work when the claim is lost, at the latest after a third of `lease`, and then answers `StateFailure::Ended`. `claim.ended().await` only waits for that moment.

Without a claim, `partition.abandoned(&scope).await` returns once no live program writes into `scope`. Local files answer at once. Elsewhere, a killed program is recognized once its lease has passed. `claim.expiring(margin).await` tells a holder that cannot reach the store how much of its lease is left, and `partition.time()` reads the clock of the store.

`take_over` ends conflicting claims that it saw when it first read the partition. It leaves later claims alone, even when the same program acquired them. Use it when you know the holder has stopped. A displaced holder gets `StateFailure::Ended` at its next write.

Call `require_current` right before an effect you cannot repeat. `fence()` serves clients that ask before each request, as in `docker.fenced(claim.fence())`, and `admit` asks once in the same way. Keep the claim alive while the client works. Releasing or dropping the claim closes its fences immediately, even during a store read. If release stops partway through, retry `release` or drop the claim to stop renewing its lease.

`require_current` reports shared store read errors. `admit` and a fence let requests pass during a timeout or store error while the lease remains live. After expiry the holder must acquire a new claim. Requests already sent can finish after the lease ends.

Updates that change nothing write nothing and fail once the claim ends. Object field order does not affect equality. Array order does. Repeated calls to `reading` add dependencies to the scope.

Requests to PostgreSQL that lose their connection, as while a server restarts, are repeated for ten seconds. Each write carries the ID of the version it makes, so one that arrived without an answer is recognized and not taken for that of a rival.

After `StateFailure::Store`, the write may have reached the store. Repeating `set` with the same value is safe. Give an `update` that increments a counter or appends an item an operation ID and record it with the change so a retry can recognize it.

`StateFailure::kind` says in the words of `std::io::ErrorKind` what a failure asks of you. `ResourceBusy` can succeed later, `Interrupted` needs a new claim, and `PermissionDenied` another key or login. `io::Error::from(failure)` keeps that kind for a client that takes a fence, such as `Docker::fenced`.

Call `partition.child(name)` for another partition below this one, with claims and values of its own. A new child inherits readers from its nearest sealed ancestor. `children()` names the direct children, and `location()` answers `None` for a partition nobody has used yet.

`partition.transfer(&destination, &holder, &[])` moves a partition with everything below it: children, documents and blobs. `partition.share(&readers, &holder, &[])` seals the same tree under new keys for the readers you pass. Neither asks for the types of the values.

- Both first claim the whole tree. Any live claim in it refuses them with `StateFailure::Held` before anything changes
- Name partitions whose claims end instead in the last argument, such as the one in which your controllers elect a leader
- Name the partition itself there when you hold a claim on it. That claim ends even if the call is then refused
- Until they finish, nobody can claim a partition of the tree or write a first document into it, so nothing stays behind
- State at the destination refuses the move

During a move, the whole tree is copied first. Then the partition leaves its old place in one write, and its children and documents follow. Programs can revise a document until its own turn comes, and what they wrote last arrives.

| [INDEX] | [INTERRUPTED]             | [OLD_PLACE]                                      | [DESTINATION]                    |
| :-----: | :------------------------ | :----------------------------------------------- | :------------------------------- |
|  [01]   | Before the partition left | Goes on as before, once the lease has passed     | Answers `StateFailure::Arriving` |
|  [02]   | After it left             | `StateFailure::Moved`, which names the new place | Answers `StateFailure::Arriving` |
|  [03]   | Never, the call returned  | `StateFailure::Moved`, which names the new place | Holds everything                 |

Repeat an interrupted call with the same destination or readers. In row 01, it carries what was written in between.

- What you wrote without a key into a sealed tree stays plain text
- `share`, or a key at the destination, seals all of a plain tree
- Trees can return to a place they left. `transfer` then waits until `lease` has passed since they left, and logs how long
- `transfer` waits because a program that fell asleep may still clear the place that the tree left
- Everything below a partition is read as a record of this package. Keep objects of your own out of it

`claim.reset()` consumes a claim on a whole partition, gives it a new location identity and removes its values and readers. The next writer can initialize the empty partition with a different key. Children have independent lifetimes.

## [03]-[BLOBS]

Blobs are stored beside the values, each under an address of the claim and encrypted with a key of its own. Your value holds the handle with that key, so whoever can read the value can open the blob. Sharing the state with other readers does not rewrite blobs, and a move copies them.

```rust
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use zirbana_state::{Blob, Claim, Partition, StateFailure};

#[derive(Debug, Serialize, Deserialize)]
pub struct Build {
    source: Blob,
}

pub async fn submit(claim: &Claim<String, Build>, id: String, archive: Vec<u8>) -> Result<(), StateFailure> {
    let source = claim.attach(&id, archive).await?;
    claim.set(id.clone(), Some(Build { source: source.clone() })).await?;
    claim.retain_attached(&id, &BTreeSet::from([source])).await
}

pub async fn source(partition: &Partition, build: &Build) -> Result<Vec<u8>, StateFailure> { partition.open(&build.source).await }
```

Both calls take an address the claim writes, and nobody else can store or remove anything there meanwhile. `attach` returns the same `Blob` for equal contents under one claim, and `open` returns the contents. PostgreSQL keeps up to 1 GB in one attachment, and a larger one is refused.

Nothing leaves by itself. `retain_attached` keeps the blobs you pass and removes the others at this address, so call it once the value names the new one. An empty set removes them all. Handles name the address they were saved under, so they go on opening after you rename the value.

## [04]-[DOCUMENTS]

Use a document for one value that programs change together without holding it. It is a partition that keeps its value in its head, at `<partition>/documents/<name>/head`, so it needs no claim and keeps no log. `write` replaces the value. `revise` reads it, derives the next one and writes that, unless another program wrote first. It then derives again from the newer value.

```rust
use std::collections::BTreeMap;
use std::time::Duration;

use futures::TryStreamExt;
use zirbana_state::{Partition, StateFailure};

pub async fn announce(partition: &Partition, machine: &str, address: &str) -> Result<usize, StateFailure> {
    let machines = partition.document::<BTreeMap<String, String>>("machines");
    let announcing = machines.revise(|known| {
        let known = known.unwrap_or_default().into_iter().chain([(machine.to_owned(), address.to_owned())]).collect::<BTreeMap<_, _>>();
        let count = known.len();
        (known, count)
    });
    announcing.await
}

pub async fn follow(partition: &Partition, react: impl AsyncFn(Option<BTreeMap<String, String>>) -> Result<(), StateFailure>) -> Result<(), StateFailure> {
    partition.document("machines").changes(Duration::from_secs(10)).try_for_each(async |machines| react(machines).await).await
}
```

- Let the closure decide and start nothing, as it can run again. Its second value is the result of `revise`. One that can fail goes to `try_revise`
- Nothing is written when the value stays the same
- After a lost reply, a revision counts once, also when another program wrote right behind it. After more than one such write, it can run again
- Record an operation ID with a change that counts or appends, so that the closure recognizes it
- `remove` takes the document out of the store. A program that writes at the same moment waits until it is gone and begins anew
- If the removing program dies halfway, the value is gone. The next write or removal goes on once `lease` has passed
- `read_dated` adds the time at which the store received the value, by its own clock
- With a key, the first write seals the document for the readers of the partition around it. `share` replaces them for this document alone
- `changes` yields the value at once, `None` where nobody has given one, and then each new value it sees. Versions between questions count as one
- After an error, `changes` goes on with the next question
- `partition.documents()` lists the documents of a partition and reads none of them. `children()` leaves documents out
- `documents()` can name one that nobody has given a value yet, or whose removal was interrupted, so remove that one again
- Give large values, or values that few programs read, documents of their own. Neither a first revision nor a claim reads the documents beside it
- PostgreSQL and local files tell of a write at once. All stores are asked again after the interval you state

## [05]-[EXCHANGE]

Teams can lend each other databases, buckets or addresses while none reads the state of another. Each environment publishes what it offers and what it uses in a partition that all of them can read. Producers keep a `Ledger` in their own state, and seal each login for the readers of its consumer.

Implement `Exchange` for the kind of object you lend. Environments, objects, machines and servers are strings unless you state another type, and demands count connections.

```rust
#![feature(default_field_values)]

use core::num::Saturating;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_state::exchange::{Connection, ContractId, Declaration, Exchange, Home, Ledger, Offer, Participant, Task, Use};
use zirbana_state::{Scope, StateFailure};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Databases;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Access {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Login {
    user: String,
    password: String,
}

impl Exchange for Databases {
    type Terms = Access;
    type Supply = String;
    type Credential = Login;

    fn draw(_server: &String, _terms: &Access, generation: Uuid) -> Login { Login { user: format!("login_{}", generation.simple()), password: Uuid::new_v4().to_string() } }
}

pub async fn lend(
    studio: &Participant<Databases>,
    ledger: Ledger<Databases>,
    save: impl AsyncFn(&Ledger<Databases>) -> Result<(), StateFailure>,
    perform: impl AsyncFnOnce(Vec<Task<Databases>>) -> Vec<Result<Task<Databases>, StateFailure>>,
) -> Result<(Ledger<Databases>, Vec<StateFailure>), StateFailure> {
    let orders = "orders".to_owned();
    let lent = Declaration {
        scope: Scope::write([&orders]),
        offers: vec![Offer { object: orders.clone(), terms: Access::Read, consumers: BTreeSet::from(["shop".to_owned()]) }],
        homes: BTreeMap::from([(orders, Home { server: "db-1".to_owned(), supply: Some("postgres://10.0.0.5/orders".to_owned()) })]),
        ..
    };
    studio.reconcile(ledger, &lent, save, perform).await
}

pub async fn deploy(shop: &Participant<Databases>, orders: ContractId<String>, start: impl AsyncFn(Connection<Databases>)) -> Result<(), Box<dyn Error>> {
    let api = "api".to_owned();
    let borrowed = |taken| Declaration {
        scope: Scope::write([&api]),
        uses: BTreeMap::from([((api.clone(), orders.clone()), Use { on: BTreeSet::from(["web".to_owned()]), demand: Saturating(5), taken, yields: false })]),
        ..
    };
    let deployment = shop.begin(&borrowed(None)).await?;
    let connection = deployment.supply(&api, &orders).await?;
    let taken = BTreeSet::from([connection.receipt.generation]);
    start(connection).await;
    shop.publish(&borrowed(Some(taken))).await?;
    Ok(())
}
```

`Participant` describes one environment: its name, the readers of its state and the `Partition` that all environments share. The `key` of that partition opens the logins issued to this environment.

`Declaration` states what the environment offers and uses at the addresses in `scope`. What you leave out there ends, and the rest stays as published. Name every machine the environment declares in `hosts`, with `None` for one you could not observe.

### [05.1]-[BORROWING]

Before the producer knows of a use, `deploy` announces it and ends with `Absence::Unissued`. After the next `lend`, `deploy` starts the program. Take the revision of the `ContractId` from `Participant::read` and `Reading::contracts`, which has the object, terms and permit of each contract for this environment. It changes with the terms.

- `begin` adds the uses of the programs you are about to start, and ends none
- `Use::yields` marks a program that runs on only because others use it. The ledger keeps its login like any other
- Producers decide whether a use with `yields` holds a program of their own
- Logins it announced stay until the next `publish`, also when your deployment is killed after a program started
- `supply` asks the producer again right before the start. When the store does not answer, it returns the login that was announced
- `Reading::import` gives the same `Connection` without an announcement, for a plan or a report
- `publish` states every use of the programs in `scope`, and an omitted one ends. Call it once all of them run
- `begin` announces again when a producer replaced a login in between. Drop its future to give up
- `Use::taken` names the logins a program started with, and is `None` until it has one
- Keep a use with its login and no machines for each release a rollback can return to
- Store the `Receipt` of a connection with the program. When `Reading::import` returns another one, release the program again
- `Exchange::fingerprint` decides which changes of a supply count. Leave out what a running program follows by itself

### [05.2]-[LENDING]

`reconcile` records the ledger with `save`, publishes it with the uses of the declaration and only then hands the tasks to `perform`. An environment that lends and borrows needs no `publish` beside it. `Effect::Issue` creates the login of a task on `server`, or changes it to the stated demand. `Effect::End` removes the login and its sessions. Return each task you completed, or its error. Errors come back beside the ledger, and their tasks return with the next call. Both effects can repeat after an interruption.

| [INDEX] | [EVENT]                                       | [RESULT]                                                                   |
| :-----: | :-------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `Ledger::rotate`, or `Home` on another server | Next login beside the present one, which ends once no program uses it      |
|  [02]   | Reader of the consumer left                   | Next login too. Readers who joined open the present one                    |
|  [03]   | Offer left the declaration                    | Programs that use the object keep it, and no other can start to            |
|  [04]   | `Ledger::revoke`                              | Logins end at once, for as long as the declaration offers the object to it |
|  [05]   | `Ledger::restore`                             | Undoes `revoke` for the terms you still offer. The next use gets a login   |
|  [06]   | Last use left the publication                 | Login ends, and `Lease::unused` holds since when                           |
|  [07]   | Publication of the consumer cannot be read    | Nothing changes for it, except by `revoke`                                 |

- `observe` returns the ledger as `reconcile` would record it. Read demands and firewall sources there before you change a server
- `Lease::sources` names the hosts on which programs use a login, and `Lease::hosts` all of the consumer, as a gateway can stand between them
- `Lease::holders` names those that use one login or may be starting with it. Keep what the server does for that login alone until nobody is left
- `Ledger::observe` takes a `Reading` you already have, and `Ledger::offers` gives what the ledger offers now. Both serve a list for people
- `is_reconciled` tells a program that watches `changes` whether a call of `reconcile` has something to lend or to end
- `Home::supply` can be `None` when you did not observe the server
- Without a `Home::supply`, a published login keeps its supply, and a newer one waits until you observe the server
- `Reading::supplies` has what you published last, with the login it belongs to
- `resupply` publishes another address or member without the ledger
- After the readers of your state changed, `publish` a declaration with `Scope::default()`. It publishes the readers and nothing else
- `Ledger::vacate` drops the logins of a server that is gone, as nobody can end them there

### [05.3]-[TRUST]

Give each environment a credential for the store that reads all publications and writes its own, the object `<root>/documents/<environment>/head`. The first publication also tries on that object whether the store refuses stale writes, so it needs no other. Whoever can write a publication speaks for that environment. In the name of a consumer, that decides who opens the next login and which hosts the producer lets in. In the name of a producer, it decides to which server the consumers send their logins.

Publications are plain text but for the logins. A consumer can use an object longer than its producer likes, or state more demand than it needs. Bound the demand in `perform`, and end such a use with `revoke`.

After you rename an object or a program, let `Participant::renames` answer the current address for the former one. Until then, it is `Arc::new(Clone::clone)`. Reading and publishing then follow it, and a renamed program keeps what it used.

## [06]-[STORES]

| [INDEX] | [STORE]              | [VALUE]                                                       |
| :-----: | :------------------- | :------------------------------------------------------------ |
|  [01]   | Local files          | `Files::new(folder)`, for programs on one computer            |
|  [02]   | S3, R2, compatible   | `AmazonS3`, feature `aws` of `object_store`                   |
|  [03]   | Google Cloud Storage | `GoogleCloudStorage`, feature `gcp` of `object_store`         |
|  [04]   | Azure Blob Storage   | `MicrosoftAzure`, feature `azure` of `object_store`           |
|  [05]   | PostgreSQL 13        | `Postgres::open(options)`, feature `postgres` of this package |

`Replaceable::new(store)` stands before another store, for a program that outlives its credentials. Partitions, claims and watches made over it go on after `replace(next)`, while requests under way end at the former one. It has no file locks, so its claims rest on leases also over local files. A stream from `watch` belongs to the store that made it. `changes` still notices everything through its interval.

Create the bucket or database yourself. Its credential must read, write, list and delete objects under `root`. PostgreSQL needs `CREATE` on the schema `public` for the table `state_records`. Each partition is a prefix, so one bucket or database can hold many. Stores without conditional writes, such as Backblaze B2, are refused at the first claim or document.

No earlier version of a value is kept, so a wrong value or a deleted object is final. Turn on versioning in the bucket with a lifecycle rule for old versions, or back up the database or folder. To go back, stop every program and restore one version of `head` with the objects it names. Compare restored state with the real servers before a program acts on it.

To change the store, use [`transfer`](#02-claims). Without a key for the destination, the state is plain text there. `location()` returns an identity that changes with each move, `None` before initialization and an error while arriving or after departure.

## [07]-[REVIEWED_PLANS]

While a person reviews a plan, nobody should hold a claim. Save `Fingerprint::of` each value of `inspect().state.within(&scope)` with the plan. Later claim the same scope and compare them with `claim.found()` before you begin. An address that differs was changed since, unless an interrupted run of the same plan wrote it.

To return to earlier values, keep a copy at an address of its own, such as `web/before/<id>`, in the same `update` that replaces them. A copy is a value like any other. It needs a claim that writes its address, and stays until you set that address to `None`.

## [08]-[ENCRYPTION]

Without `key`, everything is plain text, and local files have mode `0600`. With one, values, addresses and copies are encrypted.

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::sync::Arc;

use object_store::aws::AmazonS3Builder;
use object_store::path::Path;
use zirbana_state::{Partition, StateKey};

pub fn production() -> Result<Partition, Box<dyn Error>> {
    let bucket = AmazonS3Builder::from_env().with_bucket_name("shop-state").build()?;
    let key: StateKey = std::fs::read_to_string("key.txt")?.parse()?;
    Ok(Partition { store: Arc::new(bucket), root: Path::from("shop/production"), key: Some(Arc::new(key)), .. })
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
