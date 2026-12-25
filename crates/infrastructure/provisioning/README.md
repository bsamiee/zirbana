# [PROVISIONING]

`zirbana-provisioning` runs changes to servers, disks and other things in the order they need, and remembers how far it came. When your program is cut off, run it again: finished work stays, and an order whose reply was lost is looked up at the supplier before anything is bought twice.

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
    let run: Run<'_, String, Failed> = Run { limit: NonZero::<usize>::MIN, stop, records: Some(&claim), .. };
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

A next run continues where the first one ended:

| [INDEX] | [CUT_OFF]                    | [NEXT_RUN]                                                       |
| :-----: | :--------------------------- | :--------------------------------------------------------------- |
|  [01]   | Order sent, no reply         | Finds the disk by the recorded request, or sends the order again |
|  [02]   | Disk ordered, not ready      | Waits for that disk                                              |
|  [03]   | Disk ready, file not written | Keeps the disk and writes the file                               |
|  [04]   | After the end                | Prints `nothing to change`                                       |

Feature `suppliers` adds the calls of `Step` that order at a supplier, and `state` keeps the records in a claim of [`zirbana-state`](../state/README.md). For another store, implement `Ledger`. Without `records` in `Run`, a second run orders everything again.

## [02]-[YOUR_PART]

Your program reads the record of each address and states one `Change`:
- Nothing stands -> `Create`
- It stands as wanted -> `Keep`
- It stands and differs -> `Update`, `Replace` or `Remove`. `Step::standing` returns its recorded outputs, the ID among them
- Order failed and left an object -> `Record::basis` is set and `Record::outputs` is empty. Remove or replace the object, as it can cost money
- Order failed beside an object that stands -> `Record::left` holds it. `Step::abandoned` finds its object, and `Step::remove` takes it off the record

State `basis` in each case. `Create` for something that stands orders a second one, which the library cannot notice.

Connect changes through `outputs` and `inputs`, as the disk and the inventory above. When one fails, those that need it are withheld, all others go on, and nothing is undone. `Execution` returns all three groups.

The closure of `execute` does the work, and runs from its beginning after an interruption:
- `create`, `adopt`, `release`, `change` and `remove` of `Step` work with any `Supplier` of [`zirbana-accounts`](../../cloud/accounts/README.md). Calls that are done return at once, so make the same calls in the same order each time
- Other work has to bear a repetition. Where it cannot, call `step.submit(&receipt)` before the effect. The next run gets that value from `step.receipt()` and can look at what was done
- Put the owner into the outputs of an object, as the example does. Later changes prove with it that the object is yours

After a removal, the record stays so that a repeated plan does not remove again. Delete each record with `Record::is_vacant` once the plan is complete.

## [03]-[LIMITS_AND_STOP]

- `Run::limit` is the number of changes at work in one `scope`, such as an account
- `Change::within` limits one change. Without it, a change waits for its supplier without end. Run long work of your own through `Step::bounded`, or neither limit nor stop reaches it
- Cancel `Run::stop` to end a run. Orders under way still get their reply recorded. If you drop the future of `execute`, the next run has to look for them

## [04]-[REVIEWED_PLANS]

Graphs serialize when `Work` does. To let a person review one, save it with [the basis of the state](../state/README.md#04-reviewed_plans) and release the claim. Before the run, claim again and call `claim.require_basis(&basis, |address, record| graph.carries(address, record))`. It refuses when somebody else changed one of the addresses, and accepts what an interrupted run of this graph did.

State `Change::observed` to refuse a change with `Stale` when somebody changed the object at its supplier after the review.

`Change::work` is printed in plans and kept in records, so put no secret there. Pass one on with `Outputs::with_secret`. Records contain it, so encrypt the state.

## [05]-[FAILURES]

| [INDEX] | [FAULT]      | [NEXT]                                                                   |
| :-----: | :----------- | :----------------------------------------------------------------------- |
|  [01]   | `Unfinished` | Run again. It was stopped, out of time or waits for a person             |
|  [02]   | `Unrecorded` | Claim again, then run again, as the claim ended or the store is away     |
|  [03]   | `Stale`      | Plan again, as record or object changed                                  |
|  [04]   | `Open`       | Run the former plan again, as its order for something else is unfinished |
|  [05]   | `Rejected`   | Correct the change, and look for an object the failed order left         |
|  [06]   | `Unresolved` | Look at the supplier, then decide as below                               |

`Unresolved` means that a reply was lost, no object is found, and a second order could buy a second object. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists the suppliers where this can happen. Run once more first, as their lists can lag. Then search the console of the supplier for the ID in the message and record what you found:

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

With the native ID, the next run continues with that object. Nothing checks that the request made it. With `None`, the next run orders again. If the first order did succeed after all, you pay for both.
