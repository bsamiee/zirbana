# [PROVISIONING]

`zirbana-provisioning` runs changes to servers, disks and other things in the order they need, and remembers how far it came. When your program is cut off, you run it again: finished work stays, and an order whose reply was lost is looked up at the supplier before anything is bought twice.

## [01]-[ONE_PROGRAM]

```toml
[dependencies]
jiff = "1"
object_store = "0.14"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "signal"] }
tokio-util = "0.7"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
zirbana-provisioning = { version = "0.0.0", features = ["state", "suppliers"] }
zirbana-state = "0.0.0"
```

This program orders a disk at DigitalOcean and writes its ID to a file. It prints the plan, and `apply` as its argument runs it. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::num::NonZero;
use std::path::PathBuf;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use object_store::path::Path;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{ProviderError, Recorded, Supplier};
use zirbana_compute::disks::{self, Disk};
use zirbana_provisioning::execution::{ChangeError, Failure, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Output, Reason};
use zirbana_provisioning::record::Record;
use zirbana_state::{Claim, Environment, Files, Holder, Scope};

#[derive(Serialize)]
enum Work {
    Disk { bytes: NonZero<u64> },
    Inventory { file: PathBuf },
}

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Change(#[from] ChangeError<String>),
    #[error(transparent)]
    Supplier(#[from] Failure<String, ProviderError>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    File(#[from] std::io::Error),
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let team = Team::new(Client::connect(&std::env::var("DIGITALOCEAN_TOKEN")?)?, Some("fra1".to_owned()));
    let disks: &dyn Supplier<Disk> = &team;
    let bytes = NonZero::new(10_u64 << 30).ok_or("a disk has a size")?;

    let environment = Environment { store: Arc::new(Files::new(PathBuf::from("state"))), root: Path::from("shop/production"), .. };
    let holder = Holder { user: "ann".to_owned(), host: "laptop".to_owned(), program: "provision 1.0".to_owned(), command: "provision".to_owned(), started: Timestamp::now() };
    let claim: Claim<String, Record<String>> = environment.claim(Scope::everything(), &holder).await?;

    let state = claim.state();
    let planned = |address: &str, work: Work| {
        let basis = state.get(&address.to_owned()).and_then(Record::basis);
        let (action, reason) = if basis.is_some() { (Action::Keep, Reason::Standing) } else { (Action::Create, Reason::Missing) };
        Change { address: address.to_owned(), action, reason, work, basis, .. }
    };
    let disk = Change {
        outputs: [("disk".to_owned(), Output::of::<Recorded>())].into(),
        scope: Some("digitalocean".to_owned()),
        within: Some(SignedDuration::from_mins(10)),
        ..planned("disk/data", Work::Disk { bytes })
    };
    let inventory = Change { inputs: [("disk".to_owned(), Input::of::<Recorded>("disk/data".to_owned(), "disk"))].into(), ..planned("inventory", Work::Inventory { file: PathBuf::from("disk.txt") }) };
    let graph = Graph::new([disk, inventory], state.iter())?;
    print!("{graph}");
    if std::env::args().nth(1).as_deref() != Some("apply") {
        return Ok(claim.release().await?);
    }

    let stop = CancellationToken::new();
    let interrupted = stop.clone();
    tokio::spawn(async move { tokio::signal::ctrl_c().await.map(|()| interrupted.cancel()) });
    let run: Run<'_, String, Failed> = Run { limit: NonZero::<usize>::MIN, stop, records: (&claim).into(), .. };
    let execution = graph.execute(&run, async |step, work| match work {
        Work::Disk { bytes } => {
            let made = step.create(disks, disks::Request { bytes, kind: None, snapshot: None }).await?;
            Ok(Outputs::default().with("disk", &Recorded { identity: made.identity, owner: Some(step.request.id) })?)
        }
        Work::Inventory { file } => {
            let disk: Recorded = step.input("disk")?;
            std::fs::write(file, disk.identity.id)?;
            Ok(Outputs::default())
        }
    });
    let execution = execution.await;

    execution.failed.iter().for_each(|(address, failure)| eprintln!("{address} failed: {failure}"));
    execution.withheld.iter().for_each(|(address, needs)| eprintln!("{address} did not start, it needs {needs:?}"));
    claim.release().await?;
    if execution.failed.is_empty() && execution.withheld.is_empty() { Ok(()) } else { Err("not finished. Run it again to continue".into()) }
}
```

First run:

```text
create disk/data in digitalocean, as it does not exist
  Disk: {"bytes":10737418240}
  interruption: unknown, data: unknown, cost: unknown
create inventory, as it does not exist
  Inventory: {"file":"disk.txt"}
  disk: `disk` of disk/data
  interruption: unknown, data: unknown, cost: unknown
  after: disk/data
total cost: unknown
```

What the next run does depends on where the first one ended:

| [INDEX] | [CUT_OFF]                      | [RECORDED]                  | [NEXT_RUN]                                        |
| :-----: | :----------------------------- | :-------------------------- | :------------------------------------------------ |
|  [01]   | Before the order               | Nothing                     | Orders the disk                                   |
|  [02]   | Order sent, no reply           | Open request, with its ID   | Finds the disk by that ID and continues           |
|  [03]   | No reply, and no disk to find  | Open request, with its ID   | Sends it again, as DigitalOcean takes a name once |
|  [04]   | Reply received, disk not ready | Open request, with the disk | Waits for that disk                               |
|  [05]   | Disk ready, file not written   | Disk and its output         | Keeps the disk and writes the file                |
|  [06]   | After the end                  | Both                        | Prints `nothing to change`                        |

While an order is open, a plan with another size fails with `Open` and buys nothing.

## [02]-[PLANS]

Your program decides what changes. It reads the [record](../state/README.md) of each address, compares it with what you want, and states one `Change` per address. `Graph::new` then puts the changes in order.

- Nothing stands: `Create`, with the basis of the record. An open order for the same work is continued by this
- It stands as wanted: `Keep`. Its recorded outputs go to the changes that need them
- It stands and differs: `Update`, `Replace` or `Remove`, with the ID from its outputs, which `Step::standing` returns
- Failed request left an object there: `Record::left` returns the request. Remove the object or take it over, as it can cost money

`Create` for something that stands orders a second one. The library cannot tell this from a wish for another object, because `basis` says that you saw the first.

`Change::work` is printed in the plan and kept in the record, so put no secret there. Pass one on with `Outputs::with_secret`, and read it with `Step::secret`. Plans, events and debug output leave it out, but the record contains it: give the state a key, and use `Record::redacted` for a record that people read.

Interruption, data and cost show as `unknown` until you state them, and one unknown price makes the total unknown.

`Graph::new` refuses a graph that cannot run as it stands: a missing producer, an output of another type, a circle, or removal and replacement of something recorded as `protected`. Records name who uses an object. A removal waits for the changes that let go of the object, and is refused as `Stranded` when somebody keeps using it.

To run part of a graph, call `select`. It adds what the chosen changes need and names the others they can affect.

### [02.1]-[SAVED_PLANS]

If a person reviews the plan, release the claim meanwhile. Graphs serialize when `Work` does. Save the graph together with [the basis of the state](../state/README.md#06-plans_and_releases). Before the run, claim again and call `claim.require_basis(&basis, |address, record| graph.carries(address, record))`. It refuses when somebody else changed one of the addresses, before the first change starts. What an interrupted run of this same graph did is accepted, so one saved plan can be run until it is complete.

State does not show what somebody changed at the supplier. When you make the plan, set `Change::observed` to the JSON of `Observation::observed`. The plan prints it, and before the change sends its first call, it compares this value with the live object and returns `Stale` when they differ.

## [03]-[RUNS]

Changes start once those they need are complete. When one fails, only the changes that need it are withheld. All others go on, and nothing is undone. `Execution` returns the completed changes with their outputs, the failed ones with their errors, and the withheld ones with what they waited for. An empty list there means that the run stopped before their turn.

A change can also follow another one through `after` without needing it. `Step::earlier` returns an output of that one, or nothing if it did not complete. The record does not keep the value, so a resumed change reads it again.

### [03.1]-[RECORDS]

Supplier calls record the request before it is sent, and the reply after it. If the claim ended, the first of these writes fails and nothing is sent.

Your own work is recorded once it ended, with its outputs or its error. If the program is killed in between, the next run does it again from the start. Where that does harm, call `step.submit(&receipt)` before the effect. After an interruption, `step.receipt()` returns that value, and you can look at what was done. Do not mix it with supplier calls in one change.

Without `records` in `Run`, nothing is kept, and a second run orders everything again.

Each address has at most one request under way. The next run continues it when your change asks for the same: equal action, basis, scope, work and inputs.

| [INDEX] | [LATEST_REQUEST]   | [SAME]                  | [ANOTHER]                                  |
| :-----: | :----------------- | :---------------------- | :----------------------------------------- |
|  [01]   | Completed          | Its outputs, no new run | Runs if planned from it, otherwise `Stale` |
|  [02]   | Open, already sent | Continues it            | `Open`                                     |
|  [03]   | Failed             | Runs as a new request   | Runs if nothing else changed the address   |

### [03.2]-[STOP]

Cancel `Run::stop` to end a run. No further change starts, waiting ends, and calls under way still get their reply recorded. If you drop the future of `execute`, those replies are lost, and the next run has to look for the objects.

`Change::within` limits one change, from its start. When it passes, an order that was sent stays open and the next run continues it. Without it, a change waits for its supplier without end. Stop and time limit act where the change calls a supplier or uses `pause`, `idle` or `bounded` of `Step`. Your own long work has to go through `bounded`.

`Run::limit` is the number of changes at work in one `scope`, such as an account or a host. `limits` sets another number for some of them.

With `Run::settles`, a run asks suppliers about recorded orders and sends nothing. Use it to find out what became of them after a crash.

Await `execute` where you called it, or in a `LocalSet`, because its future can borrow what `tokio::spawn` would have to own.

## [04]-[SUPPLIERS]

`create`, `adopt`, `change` and `remove` of `Step` work with each `Supplier<T>` of [`zirbana-accounts`](../../cloud/accounts/README.md). They return when the object is ready, has the wanted state or is gone.

Store `identity` and the ID of the request that created or adopted the object, as the example does. Later changes prove with both that it is yours. When an update writes new outputs, repeat the owner in them.

One change can make more than one call, for example to stop, resize and start a server. After an interruption the closure runs from its beginning, and calls that are done return at once. Make the same calls in the same order each time.

`change` can take a stronger form, such as cutting the power. It is sent once, when the supplier refuses the first form or half the time in `within` has passed.

Creation is the one call that can buy twice. The others read the object first, and send only what is missing.

## [05]-[DECISIONS]

| [INDEX] | [FAULT]      | [MEANING]                                               | [NEXT]                                 |
| :-----: | :----------- | :------------------------------------------------------ | :------------------------------------- |
|  [01]   | `Unresolved` | No reply, no object, and a second order could buy twice | Look at the supplier, then decide      |
|  [02]   | `Open`       | Order for something else is not finished                | Run the former plan again, or decide   |
|  [03]   | `Unfinished` | Stopped, out of time, or waiting for somebody           | Run again                              |
|  [04]   | `Stale`      | Record or object changed since the plan                 | Plan again                             |
|  [05]   | `Rejected`   | Supplier accepted the order and then failed it          | Correct the change, clear what it left |
|  [06]   | `Unrecorded` | State cannot be written, or the claim ended             | Claim again, then run again            |
|  [07]   | `Unusable`   | Input, output or receipt is missing or has another type | Correct the program                    |

What the supplier itself refuses arrives as `Failure::Effect` with its `ProviderError`. If it refused the order, the next run sends a new one. After a timeout or a server error the order stays open, and the next run looks for the object.

When the supplier fails an order, or refuses a later call of its change, the request ends and its object stays recorded. What stood before stays recorded too: `Record::outputs` and `Step::standing` still return it. Nothing is removed on its own. Plan again from the new basis, as the former plan gets `Stale`.

`Step::take_left` hands the left objects to your change. Pass each one to `remove`, or keep it in your outputs. Once the change is complete, the record forgets the objects you took. If it fails, or you never took them, they stay in `Record::left`.

`Unresolved` comes only from suppliers that would make a second object. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists them. Run once more first, as every run looks for the object again. If it still does not show, search the console of the supplier for the ID in the message and record what you found:

```rust
use std::error::Error;

use uuid::Uuid;
use zirbana_provisioning::record::Record;
use zirbana_state::Claim;

pub async fn decide(claim: &Claim<String, Record<String>>, address: &str, request: Uuid, object: Option<&str>) -> Result<(), Box<dyn Error>> {
    let address = address.to_owned();
    let mut record = claim.state().get(&address).cloned().ok_or("nothing is recorded there")?;
    record.decide(request, object)?;
    claim.set(address, Some(record)).await?;
    Ok(())
}
```

With the native ID of the object, the next run continues with it. Nothing checks at this point that the request made this object, so be sure of it. With `None`, the request counts as failed and the next run orders again. If the first order did succeed after all, you pay for both.

## [06]-[REMOVAL]

After a removal, the record stays and says that it is done, so an interrupted plan does not repeat it. Once the plan is complete, delete each record for which `Record::is_vacant` is true with `claim.set(address, None)`.

## [07]-[FEATURES]

No feature is on by default.

- `suppliers` adds the calls of [04](#04-suppliers), `Step::take_left`, `Request::owned` and `Record::decide`
- `state` lets a claim of `zirbana-state` keep the records. For another store, implement `Ledger`, which must refuse a writer that lost its claim

[Releases](../../../docs/design/releases.md#03-interruption) describes what a Zirbana deployment does with this package.
