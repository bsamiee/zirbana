# [PROVISIONING]

`zirbana-provisioning` runs reviewed changes to cloud and host resources as one dependency graph. A program describes its changes, shows them, selects some and executes them. After an interruption it runs the same graph again, and finished work stays finished.

```rust
use core::net::IpAddr;
use core::num::NonZero;

use zirbana_provisioning::change::{Action, Change, Input, Output, Reason};
use zirbana_provisioning::execution::{Execution, Outputs};
use zirbana_provisioning::graph::{Graph, Invalid};
use zirbana_provisioning::journal::{Journal, Policy, Provisioning, Refusal};

fn site() -> Result<Graph<String>, Invalid<String>> {
    let machine = Change {
        outputs: [("address".to_owned(), Output::of::<IpAddr>())].into(),
        ..Change::new("machine/web".to_owned(), Action::Create, Reason::Missing)
    };
    let record = Change {
        inputs: [("target".to_owned(), Input::output::<IpAddr>(machine.key(), "address"))].into(),
        ..Change::new("record/www".to_owned(), Action::Publish, Reason::Missing)
    };
    Graph::new([machine, record])
}

async fn provision<J, E>(journal: J, graph: &Graph<String>, order: impl AsyncFn() -> IpAddr, publish: impl AsyncFn(IpAddr)) -> Execution<String, E>
where
    J: Journal<String>,
    E: core::error::Error + From<J::Error> + From<Refusal<String>> + From<serde_json::Error>,
{
    println!("{graph}");
    let run = Provisioning { journal, policy: Policy::Submit, deadline: None };
    let events = |event| println!("{event:?}");
    run.execute(graph, NonZero::<usize>::MIN, &events, async |step| match step.task.change.address.as_str() {
        "machine/web" => Ok(Outputs::default().with("address", &order().await)?),
        _ => {
            publish(step.task.input("target")?).await;
            Ok(Outputs::default())
        }
    })
    .await
}
```

- `Graph::new` refuses missing producers, mismatched output types, unordered changes of one address and cycles, which it reports with their members
- Graphs serialize as their changes in dependency order
- `Graph::select` returns the chosen changes with their dependencies and names the consumers they affect
- `graph::removals` reverses recorded dependencies into removal changes and refuses one that strands a consumer
- `Graph::cost` totals charges per currency and unit. One unknown price makes the total unknown
- `Execution` holds completed changes with their outputs, failed changes with their errors and withheld changes with the ones they waited for

## [01]-[EXECUTION]

`Graph::execute` needs no journal. It starts each change once its producers finish, within the limit, and withholds the dependents of a failure alone. `Provisioning::execute` also records each change before it releases dependents.

Changes read values with `Task::input` and secrets with `Task::secret`. Plans, events, recorded intents and debug output name a secret output and leave out its value. Journals that seal secrets can store them from `Outputs::secrets`. Without a stored secret, a finished change runs again to read it, and `Step::request` shows its settled outcome.

`Change::basis` holds the address's last settled request and the evidence the plan was made from. Execution then behaves as follows:
- Requests recorded after that point with the same action and intent belong to this plan, so they resume or count as done
- Requests from another plan refuse the change as superseded
- Different evidence at the first submission refuses it as drifted

Plans made after drift name the newer request, so an unchanged definition repairs the resource. `change::differences` names the fields that drifted.

`Change::protected` refuses a later replacement or removal of its address before anything is submitted, until an applied change clears it.

## [02]-[JOURNAL]

Requests belong to an address. `Journal` lists an address's requests, starts one and stores its receipt, outputs and outcome. Each address has at most one open request. Execution resumes it when the intent is equal and refuses another one until it settles.

`Policy::Observe` settles requests that reached their state and submits nothing. `Provisioning::forget` records that an address holds nothing.

Feature `claims` adds `claim::Shared`, which lets concurrent changes share one `zirbana-state` claim.

## [03]-[SUPPLIERS]

Feature `suppliers` adds `Reconciler`, which brings one supplier resource to a requested state. The caller supplies four operations: read the resource, decide whether it reached the state, submit a request and read an accepted operation. Call `Reconciler::apply` once inside a step, or `ensure`, `converge` and `retire` with a journal alone.

| [INDEX] | [REPETITION]  | [AFTER_A_LOST_REPLY]                                      |
| :-----: | :------------ | :-------------------------------------------------------- |
|  [01]   | `Token`       | Send the same request again while its token is valid      |
|  [02]   | `Conditional` | Send again, as the name or precondition allows one object |
|  [03]   | `Owner`       | Find the object by its owner mark                         |
|  [04]   | `Never`       | Wait for the state the request asked for                  |

Creations with no visible object are refused as unresolved, and so are expired operations that cannot be repeated. `Provisioning::decide` settles it as absent, or as the native object an operator names.

| [INDEX] | [OUTCOME]     | [MEANING]                                                      |
| :-----: | :------------ | :------------------------------------------------------------- |
|  [01]   | `Rejected`    | Supplier refused the request, at once or after accepting it    |
|  [02]   | `Unfinished`  | Time limit passed, and the request stays open for the next run |
|  [03]   | `Predecessor` | Replacement was accepted and the replaced object is still live |
|  [04]   | `Drifted`     | Live object differs from its record or from the review         |
|  [05]   | `Unowned`     | Object exists that no request created                          |
|  [06]   | `Unresolved`  | Outcome is unknown and a repeat could create a second object   |

`Change::within` and `Reconciler::within` limit one resource, and `Provisioning::deadline` limits the run. Without either, a request is followed until it settles.
