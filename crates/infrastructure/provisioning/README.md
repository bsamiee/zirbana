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
#![feature(default_field_values, error_reporter)]

use std::error::{Error, Report};
use std::num::NonZero;
use std::path::PathBuf;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use object_store::path::Path;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{ProviderError, ObjectReference, Supplier};
use zirbana_compute::disks::{self, Disk};
use zirbana_provisioning::errors::{ChangeError, Failure, StepError};
use zirbana_provisioning::execution::Run;
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Reason, waiting};
use zirbana_provisioning::outputs::{Output, Outputs};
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

impl StepError<String> for Failed {}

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
        outputs: [("disk".to_owned(), Output::of::<ObjectReference>())].into(),
        scope: Some("digitalocean".to_owned()),
        within: Some(SignedDuration::from_mins(10)),
        ..planned("disk/data", Work::Disk { bytes })
    };
    let inventory = Change { inputs: [("disk".to_owned(), Input::of::<ObjectReference>("disk/data".to_owned(), "disk"))].into(), ..planned("inventory", Work::Inventory { file: PathBuf::from("disk.txt") }) };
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
            let disk: ObjectReference = step.input("disk")?;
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

    execution.failed.iter().for_each(|(address, failure)| eprintln!("{address} failed: {}", Report::new(failure)));
    execution.withheld.iter().for_each(|(address, needs)| eprintln!("{address} did not finish, as it {}", waiting(needs)));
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
  waits for the disk of disk/data
total cost: unknown, as no price is known for disk/data, inventory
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

| [INDEX] | [IN_THE_RECORD]       | [MEANING]                                                | [NEXT]                                                    |
| :-----: | :-------------------- | :------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Nothing               | Nothing was ever made                                    | `Create`                                                  |
|  [02]   | `current`             | An object stands. `Step::current` returns its outputs    | `Keep`, `Update`, `Replace` or `Remove`                   |
|  [03]   | `current`, no outputs | A failed order left the object                           | Remove or replace it, as it can cost money                |
|  [04]   | `latest`, open        | A request was sent and has no recorded end               | The same change again, or `Request::resumed`              |
|  [05]   | `latest`, rejected    | The last request failed and left nothing                 | A corrected change                                        |
|  [06]   | `latest`, completed   | The object was removed, and the record keeps the request | `Create`, or delete the record once the plan is complete  |
|  [07]   | `abandoned`           | Failed orders left objects beside the current one        | Find them with `Step::abandoned`, and call `Step::remove` |

`Record::open` and `Record::removed` return the latest request in those states, and `Record::last` the most recent one in any. `Request::outcome` is empty while a request is open. Then it has the time of its end with the outputs or the reason of the rejection.

State `basis` in each case. `Create` with the current object's ID as the basis orders a second object. To reuse a completed result, repeat the original inputs, dependencies, references, scope and basis. Open requests block different changes at the same address, including `Keep`. `Request::resumed` recovers one with its recorded inputs when the original graph is unavailable.

A change names other changes in five ways:

| [INDEX] | [FIELD]        | [WAITS_FOR]                                   | [KEEPS_THE_OBJECT] |
| :-----: | :------------- | :-------------------------------------------- | :----------------- |
|  [01]   | `inputs`       | An output, which the step reads               | Yes                |
|  [02]   | `dependencies` | Success                                       | Yes                |
|  [03]   | `after`        | The end, also a failed one                    | No                 |
|  [04]   | `references`   | Nothing, as when it uses an address alone     | Yes                |
|  [05]   | `part_of`      | The whole, or its call of `Step::settle_part` | Yes                |

- With a dependency, name the values the change reads there, such as `login`. `Event::Waiting`, `Graph::waits` and `Execution::withheld` give them as the reason of the wait, and `waiting` puts the reasons into words. For the values of a part, an event names the change that performs it
- `Graph::new` refuses to remove an object while a recorded holder stays unchanged or still names it. It orders the removal behind a holder that lets go or is removed too. `Request::holds` lists what a request keeps
- References may form a cycle. Objects that name each other are removed in any order
- `Graph::new` matches each input to a declared output by name and schema identity. Declare secret edges with `Output::Secret` and `Input::secret`
- Supply public outputs with `Outputs::with` and secrets with `Outputs::with_secret`. A missing name or another visibility than declared fails the producer with `Fault::Unusable`, for fresh results, `Keep` and replayed requests alike
- Read inputs with `Step::input` or `Step::secret`. `Step::earlier` reads from a change in `after` and answers with a `Reading`: the value, `Absent` for a null, `Unknown` for an output it does not have, `Failed` or `Pending`
- `Step::incomplete` names failed or withheld predecessors in `after`. A part its whole settled can finish even if another part fails later, and an unsettled one runs once the whole succeeded

Your closure for `execute` does the work, and runs from its beginning after an interruption:
- `Step` has `create`, `adopt`, `release`, `change` and `remove` for any `Supplier` of [`zirbana-accounts`](../../cloud/accounts/README.md)
- Receipts keep the provider, native location and account ID when available to distinguish repeated resource IDs on retry
- Repeat calls in order. After a lost reply, `Step::create` looks for the object and reorders only while `Supplier::replay` allows it
- Rejection of a repeat order leaves the first request open. The supplier may have accepted it
- After the ledger records a rejection, use `Step::change` to undo an earlier change. The rejection and any acquired object stay on record
- Before another effect that cannot bear a repetition, call `step.submit(&receipt)`. The next run reads it with `step.receipt()`
- Put the owner into the outputs of an object, as the example does. Later changes prove with it that the object is yours

Outside the scheduler, use `Record::intend` to submit an intent. It retains the request ID when given the same action and work. A different open request returns `Fault::Open` with its ID.

Your error type implements `StepError`. `is_stopped` tells a step that only the end of the run stopped from one that failed. By default it looks for `Pending::Stopped` among the sources of the error. Write it yourself for an error that gathers several. `Execution` returns the first as withheld without needs, beside completed and failed changes and those whose needs did not succeed.

A removed record stays, so that a repeated plan does not remove again. One with abandoned objects remains live.

## [03]-[LIMITS_AND_STOP]

- `Run::limit` bounds concurrent work in each `scope`, such as an account. Override individual scopes in `Run::limits`
- Before calling your closure, the graph checks cancellation and the deadline
- When you set `Run::records`, the graph calls `Ledger::admit_change` even for changes with `recorded: false`
- For recorded supplier changes, `Ledger::write` saves the intent and confirms ownership before dispatch
- To undo a rejected order or send an unrecorded change, the step calls `admit_change` again
- If your ledger grants temporary ownership, enforce it in both methods. The default `admit_change` allows every call
- When another writer displaces the state claim, the step returns `Fault::Unrecorded` with the cause `StateFailure::Ended`
- Set `Run::events` to follow changes. `Event::Waiting` gives pending prerequisites in `needs` and retry delays in `retry_in`
- `needs` and `retry_in` are empty while waiting for a scope permit or an operation passed to `Step::idle`
- With a ledger, supplier submissions report their native ID after saving the receipt. Read result values from `Execution::completed`
- `Step::pause` and `Step::idle` release the scope permit while waiting, then reacquire it and confirm your claim again before resuming
- `Change::within` limits the change and its supplier calls. Orders still running at the deadline keep their intent for recovery
- Cancel `Run::stop` and await `execute` to stop queued work and record replies to orders under way. Dropping the future defers recovery
- Cancel `Run::drain` to let orders under way finish and withhold the rest, as when a newer graph takes over. Its withheld changes name no needs
- A draining run sends no new order, also from a step that has begun. The operations of suppliers see to it themselves
- Call `Step::admit` before each order you place without a supplier. It refuses once the run drains, confirms your claim and returns the time left
- Write the receipt with `Step::submit`. A first one written while the run begins to drain is taken back, so do not place the order when `submit` fails
- Without a receipt, `Step::remaining` and `Step::bounded` refuse too once the run drains. With one they still give time to finish that order
- Work already running in `Step::bounded` goes on until the run stops
- Undoing a request the supplier rejected still goes out, such as starting a server again after its resize was refused, as no later run continues a rejected request
- `Step::pause` and `Step::idle` end at once when the run drains, and a later run waits for the recorded order again
- Pass work with nothing to finish, such as a build, to `Step::unless_drained`. It ends the same way
- For a stop with a grace period, cancel `drain` first and `stop` once the period is over
- Cancellation during the ledger write before dispatch restores the previous receipt
- Run long work of your own through `Step::bounded`, or neither limit nor stop reaches it

## [04]-[REPEATED_GRAPHS]

Programs that run a new graph after each edit, such as a development session, keep a `History` in memory. `History::resume` turns each change that an earlier run completed with the same work into `Keep`. It also returns the refusals that still hold, by address. After the run, give `History::record` the work of each change and the execution.

- Completed changes run again when their work differs or their record still wants a change
- They also run again with any change in their `inputs`, `dependencies` or `after`. Wholes run again with any of their parts
- `references` repeat nothing, as a changed value also changes the work of the change that reads it
- Refusals hold until the work or one of those earlier changes differs. Return the refusal from your closure in place of another attempt
- `is_lasting` selects the failures `record` keeps as refusals. Other failures run again
- Withheld changes run again if they were due, and count as completed if they were not
- `is_repeated` names changes that run each time without repeating those that need them, such as observing a host
- Call `History::retain` to drop addresses your program no longer declares. An object declared again would otherwise count as completed
- Drop an address the same way after something else changed its object, as `History` observes nothing. A new `History` runs every change

## [05]-[REVIEWED_PLANS]

Graphs serialize when `Work` does. To let a person review one, save it with a release ID and [the basis of the state](../state/README.md#05-reviewed_plans), then release the claim. Before execution, claim again and call `claim.require_basis(&basis, |address, record| graph.carries(release, address, record))`. Set `Run::release` to that ID on every attempt. This accepts recorded progress from the same reviewed change and release.

Put the supplier fields you reviewed in `Change::observed`. Before sending the first mutation, the step compares those fields with the live object and returns `Stale` on a difference. For example, if a server is already off, the comparison still runs before resizing it. An order that needs no mutation can finish without sending one. On retry, the receipt identifies work the supplier may already have done.

`Change::work` is printed in plans and kept in records, so put no secret there. Pass one on with `Outputs::with_secret`. Records contain it, so encrypt the state.

## [06]-[FAILURES]

| [INDEX] | [FAULT]      | [NEXT]                                                                      |
| :-----: | :----------- | :-------------------------------------------------------------------------- |
|  [01]   | `Unfinished` | Run again. It was stopped, out of time, still at work or waits for a person |
|  [02]   | `Unrecorded` | Claim again, then run again, as the claim ended or the store is away        |
|  [03]   | `Stale`      | Plan again, as record or object changed                                     |
|  [04]   | `Open`       | Run the former plan again, as its order for something else is unfinished    |
|  [05]   | `Rejected`   | Correct the change, and look for an object the failed order left            |
|  [06]   | `Unresolved` | Look at the supplier, then say what you found, as below                     |
|  [07]   | `Unusable`   | Correct the named input, output or receipt. Its source says what is wrong   |

`Unresolved` means that a reply was lost, no object is found, and a second order could buy a second object. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists the suppliers where this can happen. Run once more first, as their lists can lag. Then search the console of the supplier for the ID in the message.

If you find the object, call `step.identify(id)` before `step.create` in the next run. The step looks for that ID in place of the mark, and records it once the supplier shows the object. A wrong ID leaves the record as it was. An object with the mark of another request is refused.

If you find nothing, end the request:

```rust
use std::error::Error;

use uuid::Uuid;
use zirbana_provisioning::record::Record;
use zirbana_state::Claim;

pub async fn abandon(claim: &Claim<String, Record<String>>, address: &str, request: Uuid) -> Result<(), Box<dyn Error>> {
    let address = address.to_owned();
    let mut record = claim.state().get(&address).cloned().ok_or("nothing is recorded there")?;
    record.abandon(request, "nobody found its object".to_owned())?;
    claim.set(address, Some(record)).await?;
    Ok(())
}
```

An object that an earlier call of the request made stays in the record, and the next run continues with it. Otherwise the next run orders again. If the first order did succeed after all, you pay for both.

Before you abandon a request, run its change once with `Run::settles`. Such a run sends nothing and records what the supplier shows. If it fails with `Pending::Underway`, the order may still be at work, so wait. `Pending::Unobserved` means that nothing shows it.
