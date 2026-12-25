# [PROVISIONING]

`zirbana-provisioning` runs reviewed changes to machines, networks, containers and other resources as one dependency graph. A program describes its changes, shows them, selects some and executes them. After an interruption it executes the same graph again, and finished work stays finished.

```rust
#![feature(default_field_values)]

use core::num::NonZero;

use serde::Serialize;
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{ProviderError, Recorded, Supplier};
use zirbana_compute::disks::{self, Disk};
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Invalid, Output, Reason};
use zirbana_provisioning::record::Record;
use zirbana_state::Claim;

#[derive(Serialize)]
enum Work {
    Disk { bytes: NonZero<u64> },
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
        work: Work::Disk { bytes },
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
        inputs: [("disk".to_owned(), Input::of::<Recorded>(disk.address.clone(), "disk"))].into(),
        basis: basis("backup/data"),
        ..
    };
    let graph = Graph::new([disk, backup], state.iter())?;
    println!("{graph}");

    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(claim), events: Some(&|address, event| println!("{address}: {event:?}")), .. };
    let execution = graph.execute(&run, async |step, work| match work {
        Work::Disk { bytes } => {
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

Graphs hold one change per address. Give a part its own address when something else waits for it, such as `disk/data/attachment` beside `disk/data`.

- `Change::work` states what a change orders, in any `Serialize` type. The review prints it, the record keeps it and the running change receives it
- `Change::observed` holds what was seen before the change. The review prints it in place of the setting of the same name
- `Change::inputs` names outputs of earlier changes that complete the work, such as a generated password
- `Change::after` names changes that finish first, whatever their result. `Step::incomplete` lists those that did not complete
- `Action::Keep` passes on what stands without running. `Action::Check` runs each time and tells the review that nothing changes
- `Change::part_of` names a larger change that completes this one while it runs, such as a server that prepares each of its databases
- `Graph::new` takes the changes and the records of what already stands
- Unknown producers, mismatched output types and cycles are refused, and so is removal or replacement of a protected address
- Removals wait for the changes that stop using them. One that would strand a consumer is refused, also when the order of that consumer is still open
- `select` returns the chosen changes with their dependencies and names the consumers they affect. Changes named in `after` are left out unless chosen
- `Change::interruption` states what a change holds up. `Queries` wait for a lock, `Connections` open again and `Service` stops
- `cost` totals charges per currency and unit. An empty list states that a change is free. One unknown price makes the total unknown
- `Change::recorded` is `false` for work that keeps no record, such as starting a container engine. Its `basis` is left out
- Graphs serialize as their changes in dependency order. They print the changes alone, with what each waits for

## [02]-[EXECUTION]

Every change starts once the changes it needs are done. A failure withholds its dependents alone. `Execution` always returns completed changes with their outputs, failed ones with their errors, and withheld ones with what they waited for. Withheld changes that name nothing had not started when the run stopped.

- `Step::input` and `Step::secret` read outputs of earlier changes
- Plans, events and debug output leave out the value of a secret
- `Change::scope` names the supplier account or host a change works in. No scope means this computer
- `Run::limit` bounds the changes at work in each scope, and `limits` holds exceptions
- `Step::settle_part` completes or fails one part. The first result counts and is recorded, even if something else the part needs failed
- A part that its change leaves open runs by itself afterwards, or is withheld when the change failed
- `Step::idle` waits for something else to finish. It gives up its place in the scope, and its time also covers the wait for a new one
- `Step::pause` does the same for a length of time, cut to what is left of the change
- `Step::bounded` keeps the place, for work that can be dropped when the run stops or the time of the change ends. After either it starts nothing
- `Step::submitted` tells `Run::events` of an order that the work sent by itself. Supplier calls do so themselves
- `Step::remaining` returns the time that is left, or refuses once the run stopped or that time is over. Ask it before an order that cannot be taken back
- `Change::within` limits how long one change waits
- Any type that converts from `ChangeError` can be the failure of a change. A run that keeps records needs an `Error`, whose text it records
- Cancelling `Run::stop` starts nothing new and ends each wait. Submissions under way still get their reply recorded
- `Run::settles` records what suppliers show as finished, and submits and waits for nothing. It withholds requests that were never sent
- Unrecorded changes run under `Run::settles` as well
- Supplier calls borrow their inputs, so run an execution on the task that made it, or on a `LocalSet`

## [03]-[RECORDS]

Feature `state` keeps one `Record` per address in a [`zirbana-state`](../state/README.md) claim: the request that stands there and the latest one, each with its work, inputs, dependencies, receipt and outputs. Inputs and outputs include their secrets, so give the environment a key.

Requests answer a change when their action, basis, scope, work and inputs are equal, and once applied their protection too. `Change::basis` is the `Record::basis` its plan was made from:

| [INDEX] | [LATEST_REQUEST]                     | [RESULT]                                     |
| :-----: | :----------------------------------- | :------------------------------------------- |
|  [01]   | Answers the change, applied          | Return its outputs                           |
|  [02]   | Answers the change, open             | Resume it                                    |
|  [03]   | Another one, open at a supplier      | `Fault::Open`                                |
|  [04]   | Another one, while the basis changed | `Fault::Stale`                               |
|  [05]   | Another one, while the basis stands  | Send a new request, which also repairs drift |

- Requests are recorded before they are sent, and with their reason when they fail. Changes that leave everything as recorded write nothing
- `Request::resumed` is the change that finishes an open request, whatever the plan orders now
- Failed requests leave what stood before them, which still answers the plan that made it
- Requests that sent nothing to a supplier give way to a corrected plan. Work without supplier calls must read the live state before it acts
- Such work can also record what it is about to do with `Step::submit`, and read it back after an interruption with `Step::receipt`
- Supplier calls compare the fields of `Change::observed` with the live resource before their first submission. A difference is `Fault::Stale`. Leave out a field that changes by itself
- Pass `Graph::carries` to `Claim::require_basis` to run a saved plan again, as it accepts what the plan has already changed or tried
- Removals leave a settled record, which shows an interrupted plan that they are done
- `Record::intend`, `complete` and `reject` record work that no graph runs. The protection of the address stays
- When a plan is complete, drop the records that `Record::is_vacant` names
- `Record::redacted` leaves the secrets of inputs and outputs out, for a record that people read

## [04]-[SUPPLIERS]

Feature `suppliers` adds `create`, `adopt`, `change` and `remove` to `Step`, for every `Supplier<T>` of [`zirbana-accounts`](../../cloud/accounts/README.md). Each records its request, submits it once, follows it until the resource is ready and recovers it in a later run. One step can make them in order, to stop, resize and start a machine. After an interruption it continues at the call it had reached.

- `change` takes a stronger change to send if the first is declined, fails or takes half the time of the step, such as cutting a machine's power
- Creations are found again by their owner, which is the request ID. After a lost reply they are sent again only as `Supplier::replay` allows
- Listings can lag behind a creation. An object that is not visible counts as missing five minutes after the last sign of it
- Other calls compare the live resource first, so they can always be repeated. One whose resource is gone ends as failed
- Objects of a failed creation, or made or adopted before a later call was refused, stand in the record as failed
- Plans after such a failure can change, replace or remove the object

| [INDEX] | [FAULT]      | [MEANING]                                                      | [NEXT]                                         |
| :-----: | :----------- | :------------------------------------------------------------- | :--------------------------------------------- |
|  [01]   | `Stale`      | Record or live resource changed since the review               | Plan again                                     |
|  [02]   | `Open`       | Another order of the address may exist at its supplier         | Finish or settle that one                      |
|  [03]   | `Unfinished` | Its result is open, and `Pending` tells why                    | Execute again                                  |
|  [04]   | `Unresolved` | No object is visible, and a repeat could make a second         | `Record::decide` with the object, or as absent |
|  [05]   | `Rejected`   | Supplier refused it after accepting it                         | Correct the change                             |
|  [06]   | `Unrecorded` | Claim ended or its store cannot be written                     | Claim again, then execute again                |
|  [07]   | `Unusable`   | Input, output or receipt is missing or has another type        | Correct the program                            |

Refusals of the supplier itself, such as an object with another owner, arrive as `Failure::Effect` with its `ProviderError`.
