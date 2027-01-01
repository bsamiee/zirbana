# [PROVISIONING]

`zirbana-provisioning` runs changes in dependency order and records their results. After an interruption, run the same plan again. It reuses completed work and looks up orders whose replies were lost.

## [01]-[ONE_PROGRAM]

```toml
[dependencies]
jiff = "1"
object_store = "0.14"
serde = { version = "1", features = ["derive"] }
thiserror = "2"
tokio = { version = "1", features = ["fs", "macros", "rt-multi-thread", "signal"] }
tokio-util = "0.7"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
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
use std::time::Duration;

use jiff::Timestamp;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ObjectReference, ProviderError, Supplier};
use zirbana_compute::disks::{self, Disk};
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::errors::{ChangeError, StepError};
use zirbana_provisioning::execution::{Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;
use zirbana_state::{Claim, Files, Holder, Partition, Scope};

#[derive(Debug, Clone, PartialEq)]
struct Shop;

impl Resources for Shop {
    type Address = String;
    type Work = Work;
    type Outputs = Output;
    type Supplied = ObjectReference;
    type Error = Failed;

    fn supplied(outputs: &Outputs<Self>) -> Option<ObjectReference> { if let Output::Disk(disk) = &outputs.values { Some(disk.clone()) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Work {
    Disk { bytes: NonZero<u64> },
    Inventory { file: PathBuf },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
enum Output {
    #[default]
    Nothing,
    Disk(ObjectReference),
}

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Change(#[from] ChangeError<String>),
    #[error(transparent)]
    Supplier(#[from] ProviderError),
    #[error(transparent)]
    File(#[from] std::io::Error),
    #[error("{failure}, and could not be undone: {cleanup}")]
    Unrestored { failure: Box<Self>, cleanup: Box<Self> },
}

impl StepError<String> for Failed {
    fn with_cleanup(self, cleanup: Self) -> Self { Self::Unrestored { failure: Box::new(self), cleanup: Box::new(cleanup) } }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let team = Team::connect(&std::env::var("DIGITALOCEAN_TOKEN")?, Some("fra1"))?;
    let disks: &dyn Supplier<Disk> = &team;
    let bytes = NonZero::new(10_u64 << 30).ok_or("a disk has a size")?;

    let environment = Partition { store: Arc::new(Files::new(PathBuf::from("state"))), root: Path::from("shop/production"), .. };
    let holder = Holder { user: "ann".to_owned(), host: "laptop".to_owned(), program: "provision 1.0".to_owned(), command: "provision".to_owned(), started: Timestamp::now() };
    let claim: Claim<String, Record<Shop>> = environment.claim(Scope::everything(), &holder).await?;

    let (state, data) = (claim.state(), "disk/data".to_owned());
    let planned = |address: &str, work: Work| {
        let desired = Desired::supplied(address.to_owned(), Action::Create, work);
        let record = state.get(&desired.address);
        desired.change(record, Some(&ObservedState::Current))
    };
    let disk = Change { scope: Some("digitalocean".to_owned()), within: Some(Duration::from_mins(10)), ..planned(&data, Work::Disk { bytes }) };
    let inventory = Change { inputs: [data.clone()].into(), ..planned("inventory", Work::Inventory { file: PathBuf::from("disk.txt") }) };
    let graph = Graph::new([disk, inventory], state.iter())?;
    print!("{graph}");
    if std::env::args().nth(1).as_deref() != Some("apply") {
        return Ok(claim.release().await?);
    }

    let run = Run { stop: CancellationToken::new(), records: Some(&claim), .. };
    let execution = graph.execute(&run, async |step| match &step.change.work {
        Work::Disk { bytes } => {
            let order = disks::Request { bytes: *bytes, kind: None, snapshot: None };
            let disk = match step.obtain(disks, &Origin::Create, None).await? {
                Some((disk, _)) => disk,
                None => step.create(disks, order).await?.0,
            };
            Ok(Outputs::new(Output::Disk(disk)))
        }
        Work::Inventory { file } => {
            tokio::fs::write(file, &step.input(&data)?.identity.id).await?;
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

    execution.unfinished.iter().for_each(|(address, unfinished)| match unfinished {
        Unfinished::Failed(failure) => eprintln!("{address} did not finish: {}", Report::new(failure)),
        Unfinished::Withheld(needs) if needs.is_empty() => eprintln!("{address} was stopped"),
        Unfinished::Withheld(needs) => eprintln!("{address} did not run, as it {}", waiting(needs)),
    });
    claim.release().await?;
    if execution.unfinished.is_empty() { Ok(()) } else { Err("not finished. Run it again to continue".into()) }
}
```

First run:

```text
create disk/data in digitalocean, as it does not exist
  Disk: {"bytes":10737418240}
  interruption: unknown, data: unknown, cost: unknown
create inventory, as it does not exist
  Inventory: {"file":"disk.txt"}
  reads disk/data
  interruption: unknown, data: unknown, cost: unknown
  waits for disk/data to be ready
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

### [02.1]-[TYPES]

Name your types once, in an `impl Resources`. `Change`, `Graph`, `Record`, `Run`, `Step` and all others take that one parameter.

| [INDEX] | [TYPE]     | [CONTENTS]                                                            | [DEFAULT]                     |
| :-----: | :--------- | :-------------------------------------------------------------------- | :---------------------------- |
|  [01]   | `Address`  | Name of an object, one per graph and state                            | None                          |
|  [02]   | `Scope`    | Account or host that a limit counts for                               | `String`                      |
|  [03]   | `Work`     | What a change does. Plans print it, and records compare it            | None                          |
|  [04]   | `Observed` | What the plan saw of an object, compared again before the first order | `()`                          |
|  [05]   | `Receipt`  | What an open request keeps, such as the stage of a procedure          | `()`                          |
|  [06]   | `Outputs`  | What a finished change says about its object                          | `()`                          |
|  [07]   | `Secrets`  | Passwords and keys, which `Request::redacted` drops                   | `()`                          |
|  [08]   | `Supplied` | What a change gets from a producer in its `inputs`                    | `()`                          |
|  [09]   | `Error`    | What a step fails with                                                | `Failure<Address, io::Error>` |

- Records decode each of them but `Error`, so they are owned and have `Clone`, `Debug`, `PartialEq`, `Serialize` and `Deserialize`
- `Outputs` and `Secrets` also have `Default`
- Programs with more than one kind of object take an enum for each type, with a case per kind
- Implement `resources::Resource` for the work of each kind, with the types of the receipt, outputs and secrets it has
- `request.outputs_of::<Disk>()` then gives the outputs of a disk, and `Request::open(disk, stage)` refuses the stage of another kind
- `Record::revise_outputs::<Disk>` corrects what the record says of a disk, such as an address it got since
- Hold each secret in an `outputs::Secret`, which records keep and `Debug` hides
- `supplied` takes `Supplied` out of the outputs of a producer. Reports show it, so it holds no secret
- Consumers record `Supplied`, and an open request goes on only while it is the same, unless [its change supersedes](#033-decisions)
- Give out in `Supplied` what an order needs, such as the reference of an object, and nothing that changes beside it

### [02.2]-[CHANGES]

Say with `desired::Desired` what each object should be. Its `change` compares that with the record of the address and with what you observed, and returns the `Change` with its action and reason:

| [INDEX] | [CONSTRUCTOR] | [OBJECT]                                         | [WITHOUT_A_RECORD]                    | [NOT_OBSERVED]     |
| :-----: | :------------ | :----------------------------------------------- | :------------------------------------ | :----------------- |
|  [01]   | `supplied`    | At a supplier                                    | `Create`, `Read` or `Adopt`, as given | Is requested again |
|  [02]   | `placed`      | Under a name of your own, as a container has one | Takes over what stands, or creates it | Is checked         |
|  [03]   | `recorded`    | Like `placed`, with a record of each check       | As `placed`                           | Is checked         |
|  [04]   | `step`        | None. You chose the action                       | Runs, and leaves no record            | Runs               |
|  [05]   | `withdrawn`   | One nothing declares any more                    | Removes it                            | Removes it         |

- `ObservedState` says what you saw: `Absent`, `Current`, `Differs` with the names of the fields, or `Unread` with the reason
- Fields of the work that differ from the record come before what differs in the object, as `Resources::differences` names them
- Open requests go on with their action. `recorded` also keeps their work, so that the changed declaration follows in the next run
- `Resources::conflict` says what a change does with [an open request for other work](#033-decisions)
- `Resources::within` says the time limit of an address
- `Change::over(record, address, action, work)` makes a change you ask for by itself, such as one removal
- `Change::cost` holds the prices of an object from [`zirbana-costs`](../../cloud/costs/README.md#04-prices), and `None` while one is unknown
- `Graph::cost` adds up what is due however much is used, one `Cost` for each currency, and `Graph::metered` names what follows from use

Without `Desired`, read the record of each address and state its `Change` yourself:

| [INDEX] | [IN_THE_RECORD]     | [MEANING]                                             | [NEXT]                                                   |
| :-----: | :------------------ | :---------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | Nothing             | Nothing was ever made                                 | `Create`                                                 |
|  [02]   | `current`           | Object stands, with its outputs in `step.record`      | `Keep`, `Update`, `Replace` or `Remove`                  |
|  [03]   | `latest`, open      | Request was sent and has no recorded end              | Same change again, or `Request::resumed`                 |
|  [04]   | `latest`, rejected  | Last request failed or was undone                     | Corrected change                                         |
|  [05]   | `latest`, completed | Object was removed, and the record keeps the request  | `Create`, or delete the record once the plan is complete |
|  [06]   | `abandoned`         | Failed or undone orders, also the first, left objects | Find with `Step::abandoned`, and call `Step::remove`     |

`Record::open` and `Record::removed` return the latest request in those states, and `Record::last` the most recent one in any. `Request::state` is `Open`, `Completed` or `Rejected`. An open request holds what only it needs: new secrets, what it waits for and a withdrawal. An ended one has the time of its end, with the outputs or the reason. `Request` answers the common questions itself, with `is_open`, `outputs`, `rejection` and `ended`.

State `basis` in each case. `Create` with the current object's ID as the basis orders a second object. To reuse a completed result, repeat the original inputs, dependencies, references, scope and basis. Open requests block different changes at the same address, including `Keep`. `Request::resumed` recovers one with its recorded inputs when the original graph is unavailable.

Changes name other changes in these ways:

| [INDEX] | [FIELD]        | [WAITS_FOR]                                      | [KEEPS_THE_OBJECT] |
| :-----: | :------------- | :----------------------------------------------- | :----------------- |
|  [01]   | `inputs`       | Success. The step gets what they supply          | Yes                |
|  [02]   | `dependencies` | Success                                          | Yes                |
|  [03]   | `after`        | Its end, also a failed one                       | No                 |
|  [04]   | `references`   | Nothing, as when it uses an address alone        | Yes                |
|  [05]   | `part_of`      | Whole change, or its call of `Step::settle_part` | Yes                |

- With a dependency, name the values the change reads there, such as `login`
- `Event::Waiting`, `Graph::waits` and `Unfinished::Withheld` give those values as the reason of the wait, and `waiting` puts the reasons into words
- For the values of a part, an event names the change that performs it
- `Graph::find(&address)` returns the change of an address, also one that changes nothing, such as `Keep`
- `Graph::find` reads the changes in order, so collect a map by address before you look up many
- `Graph::new` refuses to remove an object while a recorded holder stays unchanged or still names it
- Removals are ordered behind a holder that lets go or is removed too. `Request::holds` lists what a request keeps
- References may form a cycle. Objects that name each other are removed in any order

### [02.3]-[STEPS]

Your closure for `execute` does the work, and runs from its beginning after an interruption. It takes the step, with your work in `step.change.work`, or by its [kind](#021-types) in `step.work::<Disk>()?`.

- Return `Outputs::new(values)`, or `Outputs::of::<Disk>(values)` with [kinds](#021-types)
- Add `with_secrets(secrets)` for what plans and events must hide
- `step.input(&address)` returns what a producer in `inputs` supplies, or `Fault::Unsupplied` without that input or when its outputs supply nothing
- `Step::earlier` lends the outcome of any change this one waits for: its outputs with their secrets, or its [`Unfinished`](#024-results) state
- Nothing of that outcome is recorded with this change
- `step.refused(fault)` is the error of a step that cannot go on, with its address and its request
- Parts that their whole settled can finish even if another part fails later, and unsettled ones run once the whole succeeded
- `Step` has `create`, `release`, `change` and `remove` for any `Supplier` of [`zirbana-accounts`](../../cloud/accounts/README.md)
- `Step::obtain` takes the object a declaration means, by its `Origin`:
  - `Create` keeps the current object or one an earlier order left usable. `None` says that there is none, and that `Step::create` has to order it
  - `Adopt` marks the object with that ID as ours
  - `Existing` reads the object with that ID, and takes our mark off when we managed it before
- Objects leave `abandoned` for the request that takes them, and go back if that one is refused too
- When a refused order was for the very object you pass as the current one, nothing is left of it
- `Fault::Abandoned` lists what failed orders left when the declaration names none of it. Nothing is ordered until somebody removes or adopts it
- To let `obtain` know the object you managed until now, return its reference from `Resources::object`
- Orders keep the provider, native location and account ID when available to distinguish repeated resource IDs on retry
- After an interruption, make the same calls again. Each finds its recorded order by what it asks for, and a change by its JSON
- Changes that had nothing to do send nothing after an interruption either, even if later ones altered their object
- After a lost reply, the same run looks for the object. A change that it does not show goes out again after a pause
- `Step::create` orders again only while the idempotency in `Supplier::guarantees` allows it
- Rejection of a repeat order leaves the first request open. The supplier may have accepted it
- `create` and `obtain` return the object with its reference, which holds the owner
- `Step::has_created` tells whether this request sent an order for an object of a kind, and so whether an object it finds can be its own
- Put that reference into the outputs of an object, as `obtain` returns it above. Later changes prove with it that the object is yours
- Before another effect that cannot bear a repetition, call `step.submit(receipt)`. The next run reads it in `step.request.receipt`
- Keep a new password or key with `step.keep_secrets(secrets)` before the order that uses it. The next run reads it with `step.request.secrets()`
- Write work as a [procedure](#03-procedures) when a failure has to undo its earlier steps

Outside the scheduler, open a request with `Record::intend(&address, request)`. Build it with `Request::new(action, work)`, or with `Request::open(work, receipt)` for a stage to begin at. An open request for the same action and work goes on under its ID and takes the receipt you pass. A different open request returns `Fault::Open` with its ID.

When an open request should go on with other work, state `conflict: Conflict::Amend` in the change you perform. The request keeps its ID, its stage and its orders, and its new work is saved before its next effect. Without an open request, the change begins one. To begin at another stage as well, call `step.enter(&stage)` before `proceed`. It returns `Fault::Open` while an order of the former stage has no answer.

Receipts say that something was sent, so a request keeps its receipt until it ends. Replace it with `Step::submit` or `Record::revise`, and never clear it.

When a step could not save its last change, it sends nothing more and does not count as done, also if your code goes on after the error. The next run continues from what was saved.

### [02.4]-[RESULTS]

`Execution` has the outputs of each completed change, and one state for each address in `unfinished`:

| [INDEX] | [STATE]           | [MEANING]                                                                          |
| :-----: | :---------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `Withheld(needs)` | Another change it needs did not succeed. Without needs, the run stopped or drained |
|  [02]   | `Failed(error)`   | Its step returned this error, also when it waits for an approval                   |

`failures` goes through the changes that failed, with the address and the error of each. `StepError::pending` says what a failure waits for: an answer (`Awaiting`), the supplier (`Underway`, `Unobserved`) or another run (`Expired`, with the reason of the wait that took the rest of its time). An error without an answer there ended. `StepError::awaited` gives the reason of a failure that waits for an answer.

Your error type takes a `ChangeError` and, when its steps order at a supplier, a `ProviderError`. It implements `StepError`:
- `with_cleanup` joins the error of an undo to the failure that caused it
- `pending` answers with the `Pending` that `find_source` finds. A change whose error says `Stopped` counts as withheld
- Write `pending` yourself too for an error that gathers others, and answer with the greatest
- `Pending` is ordered by what it needs before somebody can go on, from `Stopped` to `Underway`
- By default, `find_source` searches the sources of the error. Write it yourself for an error that gathers others
- `Failure<Address, E>` implements `StepError` for programs with one kind of error besides `ChangeError`
- After a failed undo, `Failure` has both failures in `Unrestored`. Run again to finish the undo

Removed records stay, so that a repeated plan does not remove again. Those with abandoned objects remain live.

## [03]-[PROCEDURES]

In a procedure, a restart goes on where the last run ended, and a failure undoes the steps before it. Write each step as a case of an enum that implements `procedure::Stage`. The request keeps that stage as its receipt, saved before the command of the stage begins.

This program moves a file to another disk while readers open it through a link. It waits for somebody to approve the copy. Until then, `withdraw` undoes the move. It needs no suppliers, so the dependencies on accounts and compute are left out:

```rust
#![feature(default_field_values, error_reporter)]

use std::error::{Error, Report};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio_util::sync::CancellationToken;
use zirbana_provisioning::errors::{Failure, Fault};
use zirbana_provisioning::execution::Run;
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{self, Cause, Next, Undo, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Claim, Files, Holder, Partition, Scope};

#[derive(Debug, Clone, PartialEq)]
struct Archive;

impl Resources for Archive {
    type Address = String;
    type Work = Move;
    type Receipt = Stage;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Move {
    from: PathBuf,
    to: PathBuf,
    link: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Stage {
    Copying,
    Reviewing { is_approved: bool },
    Linking,
    Removing,
    Discarding { reason: String },
}

impl procedure::Stage<Archive> for Stage {
    fn undo(self, _: &Request<Archive>, cause: Cause<'_, Failure<String, io::Error>>) -> Undo<Self> {
        let reason = match cause {
            Cause::Failed(failure) => Report::new(failure).to_string(),
            Cause::Withdrawn(withdrawal) => withdrawal.to_string(),
        };
        match self {
            Self::Copying | Self::Reviewing { .. } => Undo::Stage(Self::Discarding { reason }),
            Self::Linking | Self::Removing => Undo::Irreversible,
            Self::Discarding { .. } => Undo::Stage(self),
        }
    }
}

impl Stage {
    fn approve(self) -> Result<Self, Fault> {
        match self {
            Self::Reviewing { .. } => Ok(Self::Reviewing { is_approved: true }),
            Self::Copying | Self::Linking | Self::Removing | Self::Discarding { .. } => Err(Fault::Stale),
        }
    }
}

async fn link_to(file: &Path, link: &Path) -> io::Result<()> {
    let next = link.with_extension("next");
    remove(&next).await?;
    fs::symlink(file, &next).await?;
    fs::rename(&next, link).await
}

async fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let environment = Partition { store: Arc::new(Files::new("state".into())), root: "archive".into(), .. };
    let holder = Holder { user: "ann".to_owned(), host: "laptop".to_owned(), program: "archive 1.0".to_owned(), command: "move".to_owned(), started: Timestamp::now() };
    let claim: Claim<String, Record<Archive>> = environment.claim(Scope::everything(), &holder).await?;

    let (address, mut arguments) = ("orders".to_owned(), std::env::args().skip(1));
    let mut record = claim.state().get(&address).cloned().unwrap_or_default();
    match (arguments.next().as_deref(), arguments.next()) {
        (Some("approve"), _) => record.revise(Stage::approve)?,
        (Some("withdraw"), reason) => record.withdraw::<Stage>(reason.unwrap_or_else(|| "nobody needs it".to_owned()))?,
        _ => (),
    }
    claim.set(address.clone(), Some(record)).await?;

    let work = Move { from: "orders.csv".into(), to: "/mnt/archive/orders.csv".into(), link: "current.csv".into() };
    let change = Change { address, action: Action::Run, reason: Reason::Requested, work, .. };
    let run = Run { stop: CancellationToken::new(), patience: Some(Duration::ZERO), records: Some(&claim), .. };
    let moving = change.perform(&run, async |step| {
        let Move { from, to, link } = &step.change.work;
        let moving = step.proceed(Stage::Copying, async |step, stage| match stage {
            Stage::Copying => {
                step.perform(fs::copy(from, to)).await?.map_err(Failure::Effect)?;
                Ok(Next::Stage(Stage::Reviewing { is_approved: false }))
            }
            Stage::Reviewing { is_approved: false } => Ok(Next::Wait { stage, until: Until::Action, reason: "waits for an approval".to_owned() }),
            Stage::Reviewing { is_approved: true } => Ok(Next::Stage(Stage::Linking)),
            Stage::Linking => {
                step.perform(link_to(to, link)).await?.map_err(Failure::Effect)?;
                Ok(Next::Stage(Stage::Removing))
            }
            Stage::Removing => {
                step.perform(remove(from)).await?.map_err(Failure::Effect)?;
                Ok(Next::Complete(()))
            }
            Stage::Discarding { reason } => {
                step.perform(remove(to)).await?.map_err(Failure::Effect)?;
                Ok(Next::Undone { reason })
            }
        });
        moving.await.map(|()| Outputs::default())
    });
    let moved = moving.await;
    claim.release().await?;
    println!("{}", moved.map_or_else(|failure| Report::new(failure).to_string(), |_| "moved".to_owned()));
    Ok(())
}
```

On its first run, the program copies the file and prints that it waits. Its argument in the next run decides:

| [INDEX] | [ARGUMENT]              | [PRINTS]                                                           |
| :-----: | :---------------------- | :----------------------------------------------------------------- |
|  [01]   | None                    | `orders is unfinished (request <ID>): waits for an approval`       |
|  [02]   | `approve`               | `moved`, with the link changed and the former file removed         |
|  [03]   | `withdraw "wrong disk"` | `orders was rejected: wrong disk (request <ID>)`, without the copy |

After a kill, the next run goes on from the saved stage. After a withdrawal, it begins a new move.

### [03.1]-[COMMANDS]

- Commands perform one stage and return what follows. They can run again after a restart, so make them repeatable, as `fs::copy` and `remove` are
- Begin with the first stage that has something to change. The plan observed that already, and work without any change is `Action::Keep`
- Keep in a stage what later ones need, such as the reference that `step.create` returns. The process that goes on has nothing else
- When its change supersedes, a stage can read other `inputs` than the stages before it, and so can the undo
- Keep in the stage what has to stay as it was despite other `inputs`, such as where a copy stands
- Stages that run again get the object that their former order made, so compare it with the inputs and `step.change` it
- Send each effect of your own through `step.perform`. It confirms your claim and the time left, then runs the effect until the run stops
- Read through `step.bounded`, which needs no claim. The calls of a supplier do both by themselves
- `Next::Wait` saves a stage and says what it waits `until`:
  - `After` asks it again after that time
  - `NextRun` ends this run, and the next one goes on by itself
  - `Action` ends it until a person did something
- `Run::patience` limits how long one stage waits in a run. Zero never waits, and `None` waits without limit
- `Step::patience` holds that limit for one change. Set it to limit the next wait of its step
- Helpers that stages share can return an `Obstacle`, which is a wait or a failure
- `Obstacle::at(stage)` turns an obstacle into the answer of the stage that asks again
- Beyond the limit, the change ends with `Pending::Awaiting`, and you can release the claim
- Requests of such a change stay open, and the next run asks the stage again
- `Change::within` counts for each command anew, and not while the procedure waits. An undo has the full time
- To perform one procedure without a graph, use `Change::perform`

### [03.2]-[UNDO]

Implement `procedure::Stage` for your enum. Its `undo` answers for the stage that failed or was withdrawn, with an `Undo`. It reads the open request, and without one of your own every stage is `Irreversible`:

| [INDEX] | [ANSWER]       | [EFFECT]                                                                                           |
| :-----: | :------------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | `Stage`        | Goes on with that stage until a command returns `Next::Undone`. Undo stages answer with themselves |
|  [02]   | `Nothing`      | Ends the request as rejected, as before the first effect                                           |
|  [03]   | `Irreversible` | Leaves the request open for the next run. Use it from the point of no return on                    |

- `Cause` says why: the error of the command, a request of an operator, or a newer change
- After the undo, the run returns the first error. If the undo fails as well, it returns both, and the next run goes on with the undo
- What a stage ordered before it was undone stands in `Record::abandoned`
- `step.abandoned(supplier)` returns each of these objects with its reference, for `step.remove`
- Adopted objects lose their mark there and are not deleted
- Stops, drains, lost claims, records that could not be written and answers still awaited undo nothing. The next run goes on from the stage
- Neither does a failure while an order has no answer. The next run asks the supplier first

### [03.3]-[DECISIONS]

Decisions come from outside, under a claim and without a graph:
- `Record::stage` returns the stage of the open request, and `Request::waiting` since when and for what it waits
- `awaited` says what the request waits for:
  - `Time` when it is looked at again
  - `NextRun` when a later run goes on by itself
  - `Action` when a person has to act first, also for an order that waits at its supplier, such as for payment
- `Record::revise` replaces the stage, for a decision such as an approval. It returns `Fault::Open` while an order of the stage has no answer
- `Record::withdraw` asks for the undo. The next run performs it, once each order of the stage has an answer
- Requests that sent nothing have nothing to undo, so `withdraw` ends them as rejected at once
- Past the point of no return, `withdraw` returns `Fault::Irreversible`
- `Change::conflict` says what becomes of an open request for other work at the same address:
  - `Refuse` returns `Fault::Open`, and is the default
  - `Amend` goes on with that request, under its ID and with the new work
  - `Supersede` withdraws it
- Amended requests keep the orders that are open or hold an object. They look again at what else the former work had finished
- For example, a server that the former work resized and started has to stop once more before it gets another size
- Amended creations take the object that their request has ordered, with what the former work asked for
- Compare the object of an amended creation afterwards, and send what differs with `step.change`
- Superseded procedures are undone first, or finished past their point of no return. Then the new change starts in the same run
- With the same work, a superseding change goes on where the open procedure stands
- `inputs`, `dependencies` and `references` of a superseding change with the same work replace the former ones
- While an order has no answer, other `inputs` return `Fault::Open`, as the order was made of the former ones
- Open requests that have begun nothing give way to a superseding change at once, also when that change finds nothing to do
- Open removals never give way, as they can be half done

## [04]-[LIMITS_AND_STOP]

- `Run::limit` bounds concurrent work in each `scope`, such as an account, and is 1 by default. Override individual scopes in `Run::limits`
- Before calling your closure, the graph checks cancellation and the deadline
- When you set `Run::records`, the graph calls `Ledger::admit_change` even for changes with `recorded: false`
- For recorded supplier changes, `Ledger::write` saves the intent and confirms ownership before dispatch
- To undo a rejected order or send an unrecorded change, the step calls `admit_change` again
- If your ledger grants temporary ownership, enforce it in both methods. The default `admit_change` allows every call
- Let `Ledger::ended` return the reason once that ownership is lost. Steps then end their waits and `Step::bounded` with `Fault::Unrecorded`
- By default, `ended` never returns, so such a step finds out at its next write or `admit_change`
- When another writer displaces the state claim, the step returns an `Interrupted` `Fault::Unrecorded`, with `StateFailure::Ended` in its `get_ref`
- Ledgers of your own return `io::Error::new(kind, failure)`, and `Fault::kind` passes that kind on
- For every other fault, `Fault::kind` says whether the change can succeed later (`ResourceBusy`) or has to be another one (`InvalidInput`)
- Set `Run::events` to follow changes
- `Event::Ended` says how a change ended: with nothing when it completed, otherwise with its `Unfinished`
- `Event::Waiting` gives pending prerequisites in `needs`, what a procedure waits for in `reason`, and retry delays in `retry_in`
- `needs` and `retry_in` are empty while waiting for a scope permit or an operation passed to `Step::idle`
- With a ledger, supplier submissions report their native ID after saving the order. Read result values from `Execution::completed`
- `Step::pause`, `Step::idle` and a waiting procedure release the scope permit, then reacquire it and confirm your claim again before resuming
- `Change::within` limits the change, its supplier calls and the time it takes to drop an open request it replaces
- Orders still running at that deadline keep their intent for recovery
- Cancel `Run::stop` and await `execute` to stop queued work and record replies to orders under way. Dropping the future defers recovery
- Cancel `Run::drain` to let orders under way finish and withhold the rest, as when a newer graph takes over. Its withheld changes name no needs
- Draining runs send no new order, also from a step that has begun. The operations of suppliers see to it themselves
- Place each order without a supplier through `Step::perform`. It refuses once the run drains and confirms your claim
- For work of more than one effect, `Step::admit` does that alone and returns the time left
- Write the receipt with `Step::submit`. A first one written as the run begins to drain is taken back, so place no order when `submit` fails
- Without a receipt, `Step::remaining` and `Step::bounded` refuse too once the run drains. With one they still give time to finish that order
- Work already running in `Step::bounded` goes on until the run stops
- Undoing a request the supplier rejected still goes out, such as a server's start after a refused resize, as no later run continues it
- Requests with a receipt stay open, so a draining run leaves their undo to the next one
- `Step::pause` and `Step::idle` end at once when the run drains, and a later run waits for the recorded order again
- Pass work with nothing to finish, such as a build, to `Step::unless_drained`. It ends the same way
- For a stop with a grace period, cancel `drain` first and `stop` once the period is over
- Cancellation during the ledger write before dispatch restores the previous receipt
- Run long work of your own through `Step::bounded`, or neither limit nor stop reaches it

## [05]-[REPEATED_GRAPHS]

Programs that run a new graph after each edit, such as a development session, keep a `History` in memory. `History::resume` turns each change that an earlier run completed with the same work into `Keep`. It also returns the refusals that still hold, by address. After the run, give its execution to `History::record`.

- Completed changes run again when their work differs or their record still wants a change
- They also run again with any change in their `inputs`, `dependencies` or `after`. Wholes run again with any of their parts
- `references` repeat nothing, as a changed value also changes the work of the change that reads it
- Refusals hold until the work or one of those earlier changes differs. Return the refusal from your closure in place of another attempt
- `lasting` gives what `record` keeps of a failure as its refusal. Failures for which it gives `None` run again
- Withheld changes run again if they were due, and count as completed if they were not. Changes that wait for an answer always run again
- `is_repeated` names changes that run each time without repeating those that need them, such as observing a host
- Call `History::retain` to drop addresses your program no longer declares. An object declared again would otherwise count as completed
- Drop an address the same way after something else changed its object, as `History` observes nothing. A new `History` runs every change

## [06]-[REVIEWED_PLANS]

Graphs serialize. To let a person review one, save it with a release ID and [a fingerprint of each record](../state/README.md#07-reviewed_plans), then release the claim. Before execution, claim again and compare the fingerprints. Somebody else changed a record that differs, unless `record.last().is_some_and(|last| last.release == Some(release))`, which is what earlier attempts recorded. Set `Run::release` to that ID on every attempt, and use it for this graph alone.

Put what you reviewed of an object in `Change::observed`, as your type `Observed`. Before sending the first mutation, the step compares its fields with the live object and returns `Stale` on a difference. `Resources::native_fields` selects the fields that the supplier knows too. By default, it takes all of them. For example, if a server is already off, the comparison still runs before resizing it. An order that needs no mutation can finish without sending one. On retry, the recorded order identifies work the supplier may already have done.

`Change::work` is printed in plans and kept in records, so put no secret there. Pass one on with `Outputs::with_secrets`. Records contain it, so encrypt the state, and pass each request through `Request::redacted` before a report shows it.

## [07]-[FAILURES]

| [INDEX] | [FAULT]        | [NEXT]                                                                       |
| :-----: | :------------- | :--------------------------------------------------------------------------- |
|  [01]   | `Unfinished`   | Run again. It was stopped, out of time, still at work or waits               |
|  [02]   | `Unrecorded`   | Claim again, then run again, as the claim ended or the store is away         |
|  [03]   | `Stale`        | Plan again, as record or object changed                                      |
|  [04]   | `Open`         | Run the former plan again, as its order for something else is unfinished     |
|  [05]   | `Rejected`     | Correct the change, and look for an object the failed order left             |
|  [06]   | `Unresolved`   | Look at the supplier, then say what you found, as below                      |
|  [07]   | `Abandoned`    | Remove the listed objects, or adopt one by its ID                            |
|  [08]   | `Irreversible` | Run again to finish the procedure, as it cannot be undone any more           |
|  [09]   | `Unsupplied`   | Name the producer in `inputs`, and let `supplied` answer for its outputs     |
|  [10]   | `Invalid`      | Correct the change given to `Change::perform`, as a graph would refuse it    |
|  [11]   | `Incomparable` | Correct `Observed`, `native_fields` or the change, as one does not serialize |

`Unresolved` means that a reply was lost, no object is found, and a second order could buy a second object. [Lost replies](../../../docs/design/providers.md#04-lost_replies) lists the suppliers where this can happen. Run once more first, as their lists can lag. Then search the console of the supplier for the ID in the message, and run the same change with what you found:

```rust
#![feature(default_field_values)]

use tokio_util::sync::CancellationToken;
use zirbana_provisioning::execution::{Execution, Finding, Run, Step};
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resources;
use zirbana_state::Claim;

pub async fn settle<R: Resources>(
    graph: Graph<R>,
    claim: &Claim<R::Address, Record<R>>,
    finding: Finding,
    apply: impl AsyncFn(&mut Step<'_, R>) -> Result<Outputs<R>, R::Error>,
) -> Execution<R> {
    let run = Run { stop: CancellationToken::new(), records: Some(claim), settles: Some(finding), .. };
    graph.execute(&run, apply).await
}
```

Such a run sends nothing. It asks the supplier about each open request and records the answer:

| [INDEX] | [FINDING]         | [EFFECT]                                                                            |
| :-----: | :---------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `Unknown`         | Records what the supplier shows                                                     |
|  [02]   | `Object(id)`      | Takes the object with that ID for the creation that has none yet                    |
|  [03]   | `Nothing(reason)` | Ends each open order for which the supplier shows no object, with `Fault::Rejected` |

- `Object` changes nothing when the supplier does not show that ID, and refuses an object with the mark of another request
- If none or more than one of the open creations lacks an object, `Object` returns `Fault::Invalid` with that reason and the creations in question
- `Nothing` counts once the supplier had the time to show the object
- Before that, the step fails with `Pending::Underway`, and `until` says when that time is over
- If the supplier shows the object after all, `Nothing` records it
- Orders that wait for a person end too, and `waiting` in `Fault::Rejected` says for what they waited
- Requests that sent nothing end by the word `Nothing` alone
- `Pending::Unobserved` means that nothing shows the order
- `Step::finding` returns the finding to a step whose work no supplier holds, such as a task in a container

Objects that an earlier call of the request made stay in the record, and the next run continues with them. Otherwise the next run orders again. If the first order did succeed after all, you pay for both. In a procedure, `Nothing` ends the order alone. Its stage stays open, and the next run performs it again, or undoes it if somebody withdrew it. Procedures that answer a rejected order with their next offer do so here too.
