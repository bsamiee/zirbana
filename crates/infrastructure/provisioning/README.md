# [PROVISIONING]

`zirbana-provisioning` runs changes in dependency order and records their results. After an interruption, run the same plan again. It reuses completed work and looks up orders whose replies were lost.

## [01]-[ONE_PROGRAM]

```toml
[dependencies]
jiff = "1"
object_store = "0.14"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["fs", "macros", "rt-multi-thread", "signal"] }
tokio-util = "0.7"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-compute = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-provisioning = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["state", "suppliers"] }
zirbana-state = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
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

    let run: Run<'_, String, Failed> = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let execution = graph.execute(&run, async |step, work| match work {
        Work::Disk { bytes } => {
            let made = step.create(disks, disks::Request { bytes, kind: None, snapshot: None }).await?;
            let disk = disks.record(&made, Some(step.request.id)).await.map_err(Failure::Effect)?;
            Ok(Outputs::default().with("disk", &disk)?)
        }
        Work::Inventory { file } => {
            let disk: Recorded = step.input("disk")?;
            tokio::fs::write(file, disk.identity.id).await?;
            Ok(Outputs::default())
        }
    });
    tokio::pin!(execution);
    let execution = tokio::select! {
        result = &mut execution => result,
        _ = tokio::signal::ctrl_c() => {
            run.stop.cancel();
            execution.await
        }
    };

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

Later runs continue where the first one ended:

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

State `basis` in each case. `Create` with the current object's ID as the basis orders a second object. To reuse a completed result, repeat the original inputs, dependencies, scope and basis.

Open requests block different changes at the same address, including `Keep`. Use `Request::resumed` to recover an unfinished order with its recorded inputs when the original graph is unavailable.

Connect changes through `outputs` and `inputs`, as in the disk and inventory above. `Graph::new` matches each input to a declared output by name and schema identity. Declare secret edges with `Output::Secret` and `Input::secret`. Supply public outputs with `Outputs::with` and secrets with `Outputs::with_secret`. A missing name, a value in the wrong channel or a name in both channels fails the producer with `Fault::Unusable`. This applies to fresh results, `Keep` and replayed requests. A consumer starts once its inputs are available. Read them with `Step::input` or `Step::secret`.

Use `dependencies` for changes that must succeed and `after` for changes that only have to finish. `Step::incomplete` names failed or withheld predecessors in `after`. A change with `part_of` can finish when its parent calls `Step::settle_part`, even if another part later fails. Its explicit dependencies, input producers and ordering still apply. An unsettled part runs after its parent succeeds. `Execution` returns completed, failed and withheld changes separately.

Your closure for `execute` does the work, and runs from its beginning after an interruption:
- `Step` has `create`, `adopt`, `release`, `change` and `remove` for any `Supplier` of [`zirbana-accounts`](../../cloud/accounts/README.md)
- Receipts keep the provider, native location and account ID when available to distinguish repeated resource IDs on retry
- Repeat calls in order. After a lost reply, `Step::create` looks for the object and reorders only while `Supplier::replay` allows it
- Rejection of a repeat order leaves the first request open. The supplier may have accepted it
- After the ledger records a rejection, use `Step::change` to undo an earlier change. The rejection and any acquired object stay on record
- Before another effect that cannot bear a repetition, call `step.submit(&receipt)`. The next run reads it with `step.receipt()`
- Put the owner into the outputs of an object, as the example does. Later changes prove with it that the object is yours

Outside the scheduler, use `Record::intend` to submit an intent. It retains the request ID when given the same action and work. A different open request returns `Fault::Open` with its ID.

After a removal, the record stays so that a repeated plan does not remove again. A record with former objects remains live. Delete vacant records once the plan is complete.

## [03]-[LIMITS_AND_STOP]

- `Run::limit` bounds concurrent work in each `scope`, such as an account. Override individual scopes in `Run::limits`
- Before calling your closure, the graph checks cancellation and the deadline
- When you set `Run::records`, the graph calls `Ledger::admit_change` even for changes with `recorded: false`
- For recorded supplier changes, `Ledger::write` saves the intent and confirms ownership before dispatch
- To undo a rejected order or send an unrecorded change, the step calls `admit` again
- If your ledger grants temporary ownership, enforce it in both methods. The default `admit` allows every call
- When another writer displaces the state claim, the step returns `Fault::Unrecorded` with the cause `StateFailure::Ended`
- Set `Run::events` to follow changes. `Event::Waiting` gives pending prerequisites in `needs` and retry delays in `retry_in`
- `needs` and `retry_in` are empty while waiting for a scope permit or an operation passed to `Step::idle`
- With a ledger, supplier submissions report their native ID after saving the receipt. Read result values from `Execution::completed`
- `Step::pause` and `Step::idle` release the scope permit while waiting, then reacquire it and repeat the admission checks before resuming
- `Change::within` limits the change and its supplier calls. Orders still running at the deadline keep their intent for recovery
- Cancel `Run::stop` and await `execute` to stop queued work and record replies to orders under way. Dropping the future defers recovery
- Cancellation during the ledger write before dispatch restores the previous receipt
- Run long work of your own through `Step::bounded`, or neither limit nor stop reaches it

## [04]-[REVIEWED_PLANS]

Graphs serialize when `Work` does. To let a person review one, save it with a release ID and [the basis of the state](../state/README.md#04-reviewed_plans), then release the claim. Before execution, claim again and call `claim.require_basis(&basis, |address, record| graph.carries(release, address, record))`. Set `Run::release` to that ID on every attempt. This accepts recorded progress from the same reviewed change and release.

Put the supplier fields you reviewed in `Change::observed`. Before sending the first mutation, the step compares those fields with the live object and returns `Stale` on a difference. For example, if a server is already off, the comparison still runs before resizing it. An order that needs no mutation can finish without sending one. On retry, the receipt identifies work the supplier may already have done.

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
|  [07]   | `Unusable`   | Correct the named input, output or receipt before resuming               |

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
