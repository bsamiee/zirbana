# [PROVISIONING]

`zirbana-provisioning` runs reviewed changes to machines, networks, containers and other resources as one dependency graph. A program describes its changes, shows them, selects some and executes them. After an interruption it executes the same graph again, and finished work stays finished.

```rust
#![feature(default_field_values)]

use core::num::NonZero;

use tokio_util::sync::CancellationToken;
use zirbana_accounts::{ProviderError, Recorded, Supplier};
use zirbana_compute::disks::{self, Disk};
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Invalid, Output, Reason};
use zirbana_provisioning::record::Record;
use zirbana_state::Claim;

enum Work {
    Disk(NonZero<u64>),
    Backup,
}

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Change(#[from] ChangeError<String>),
    #[error(transparent)]
    Supplier(#[from] Failure<String, ProviderError>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

async fn provision(claim: &Claim<String, Record<String>>, disks: &dyn Supplier<Disk>, bytes: NonZero<u64>) -> Result<Execution<String, Failed>, Invalid<String>> {
    let state = claim.state();
    let basis = |address: &str| state.get(&address.to_owned()).and_then(Record::basis);
    let disk = Change {
        address: "disk/data".to_owned(),
        action: Action::Create,
        reason: Reason::Missing,
        work: Work::Disk(bytes),
        outputs: [("disk".to_owned(), Output::of::<Recorded>())].into(),
        basis: basis("disk/data"),
        scope: Some("digitalocean".to_owned()),
        ..
    };
    let backup = Change {
        address: "backup/data".to_owned(),
        action: Action::Create,
        reason: Reason::Missing,
        work: Work::Backup,
        inputs: [("disk".to_owned(), Input::output::<Recorded>(disk.address.clone(), "disk"))].into(),
        basis: basis("backup/data"),
        ..
    };
    let graph = Graph::new([disk, backup], state.iter())?;
    println!("{graph}");

    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: claim.into(), events: &|address, event| println!("{address}: {event:?}"), .. };
    let execution = graph.execute(&run, async |step, work| match work {
        Work::Disk(bytes) => {
            let created = step.create(disks, disks::Request { bytes, kind: None, snapshot: None }).await?;
            Ok(Outputs::default().with("disk", &Recorded { identity: created.identity, owner: Some(step.request.id) })?)
        }
        Work::Backup => {
            schedule(step.input::<Recorded>("disk")?).await;
            Ok(Outputs::default())
        }
    });
    Ok(execution.await)
}
```

Leave out `records` to run a graph without keeping any.

## [01]-[GRAPHS]

Graphs hold one change per address. `Change::work` is the caller's own value, which the graph hands over when the change runs. Give a part its own address when something else waits for it, such as `disk/data/attachment` beside `disk/data`.

- `Graph::new` takes the changes and the records of what already stands
- Unknown producers, mismatched output types and cycles are refused, and so is removal or replacement of a protected address
- Removals wait for the changes that stop using them. One that would strand a consumer is refused
- `select` returns the chosen changes with their dependencies and names the consumers they affect
- `cost` totals charges per currency and unit. One unknown price makes the total unknown
- Graphs serialize as their changes in dependency order, and print as the review

## [02]-[EXECUTION]

Every change starts once the changes it needs are done. A failure withholds its dependents alone. `Execution` always returns completed changes with their outputs, failed ones with their errors, and withheld ones with what they waited for.

- `Step::input` and `Step::secret` read outputs of earlier changes
- Plans, events and recorded inputs name a secret and leave out its value
- `Change::scope` names the supplier account or host a change works in. No scope means this computer
- `Run::limit` bounds the changes at work in each scope, and `limits` holds exceptions
- `Step::idle` waits for something else to finish. It gives up its place in the scope while it waits
- `Change::within` limits how long one change waits
- `Graph::execute_batches` hands over the changes of a scope that are ready together and takes a result for each. `limit` then counts batches
- Any type can be the failure of a change. A run that keeps records needs an `Error`, whose text it records
- Cancelling `Run::stop` starts nothing new and ends each wait. Submissions under way still get their reply recorded
- Executing with a cancelled token settles what has finished and submits nothing
- Supplier calls borrow their inputs, so run an execution on the task that made it, or on a `LocalSet`

## [03]-[RECORDS]

Feature `state` keeps one `Record` per address in a [`zirbana-state`](../state/README.md) claim: the request that stands there and the latest one, each with its inputs, dependencies, receipt and outputs. Outputs include their secrets, so give the environment a key.

`Change::basis` is the `Record::basis` its plan was made from. Execution compares both with the record:

| [INDEX] | [RECORD]                                      | [RESULT]                                     |
| :-----: | :-------------------------------------------- | :------------------------------------------- |
|  [01]   | Holds this change, applied                    | Return its outputs                           |
|  [02]   | Holds this change, open                       | Resume its request                           |
|  [03]   | Holds this change, rejected                   | Send a new request                           |
|  [04]   | Holds another open request                    | `Fault::Open`                                |
|  [05]   | Stands on another request than the plan names | `Fault::Stale`                               |
|  [06]   | Stands on the request the plan names          | Send a new request, which also repairs drift |

- `Change::observed` holds the live state a plan was reviewed with. A different one at the first submission is `Fault::Stale`
- Changes that fail before they submit anything settle as rejected, so a corrected plan can follow
- Pass `Graph::carries` to `Claim::require_basis` to run a saved plan again, as it accepts what the plan has already changed or tried
- Removals leave a settled record, which shows an interrupted plan that they are done
- When a plan is complete, drop the records that `Record::is_vacant` names

## [04]-[SUPPLIERS]

Feature `suppliers` adds `create`, `adopt`, `change` and `remove` to `Step`, for every `Supplier<T>` of [`zirbana-accounts`](../../cloud/accounts/README.md). Each records its request, submits it once, follows it until the resource is ready and recovers it in a later run. One step can make them in order, to stop, resize and start a machine. After an interruption it continues at the call it had reached. `change` takes a stronger change to send once half the time of the step has passed, such as cutting the power of a machine that does not stop.

Creations are found again by their owner, which is the request ID. After a lost reply they are sent again only as `Supplier::replay` allows. Other calls compare the live resource first, so they can always be repeated. A creation that fails and leaves an object behind stands in the record as failed, so the next plan can replace or remove it.

| [INDEX] | [FAULT]      | [MEANING]                                                      | [NEXT]                                         |
| :-----: | :----------- | :------------------------------------------------------------- | :--------------------------------------------- |
|  [01]   | `Stale`      | Record or live resource changed since the review               | Plan again                                     |
|  [02]   | `Open`       | Another request of the address is open                         | Finish or settle that one                      |
|  [03]   | `Unfinished` | Supplier accepted it, and the run or its time limit ended      | Execute again                                  |
|  [04]   | `Unresolved` | No answer, no visible object, and a repeat could make a second | `Record::decide` with the object, or as absent |
|  [05]   | `Rejected`   | Supplier refused it after accepting it                         | Correct the change                             |
|  [06]   | `Unrecorded` | Claim ended or its store cannot be written                     | Claim again, then execute again                |
|  [07]   | `Unusable`   | Input, output or receipt is missing or has another type        | Correct the program                            |

Refusals of the supplier itself, such as an object with another owner, arrive as `Failure::Effect` with its `ProviderError`. Implement `supplier::Goal` for a resource that has no `Supplier`, and pass it to `Step::converge`.
