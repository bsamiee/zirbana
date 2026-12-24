# [PLACEMENT]

`zirbana-placement` resolves a Zirbana definition to service instances, connections and machines. It assigns a whole environment, or changes selected apps and leaves their neighbors in place.

## [01]-[SELECT_AND_PLACE]

Deploy one app out of an environment. `Evidence` holds what the caller observed on its machines.

```rust
use microlp::SolveOptions;
use nonempty_collections::NEBTreeSet;
use zirbana::reference::{Id, Kind};
use zirbana::{Document, Environment};
use zirbana_placement::PlanError;
use zirbana_placement::placement::placed;
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::{Operation, Role};

fn deploy(document: &Document, environment: &Environment, app: Id<{ Kind::App }>, evidence: Evidence) -> Result<Vec<String>, PlanError> {
    let apps = NEBTreeSet::new(app);
    let candidates = placed(document, environment).map_err(PlanError::Refused)?;
    let selection = candidates.dependencies(document).select(&apps, Operation::Deploy)?;
    let placement = candidates.schedule(document, environment, evidence, Some(&selection))?.solve(SolveOptions::default())?;
    let selection = placement.dependencies(document).select(&apps, Operation::Deploy)?;
    println!("{selection}");
    let started = placement.processes.iter().filter(|run| selection.role(run.process.clone()) == Some(Role::Included));
    Ok(started.flat_map(|run| run.on.iter().map(|(machine, copies)| format!("{machine} runs {copies} of {}", run.process))).collect())
}
```

Pass `None` in place of the selection to assign every workload of the environment.

## [02]-[SELECTIONS]

`Dependencies` links each app to its processes, tasks, databases, buckets, queues, streams, routes, daemons, instances and machines, and to the processes it calls in other apps. `select` gives each address one role and the links that explain it.

| [INDEX] | [ROLE]     | [MEANING]                                                               |
| :-----: | :--------- | :---------------------------------------------------------------------- |
|  [01]   | `Included` | Operation creates, changes or removes it                                |
|  [02]   | `Required` | Must be present, and stays as it is                                     |
|  [03]   | `Affected` | Belongs to another app that calls, sends to or shares a part of the app |

| [INDEX] | [OPERATION]          | [INCLUDED]                                                                     |
| :-----: | :------------------- | :----------------------------------------------------------------------------- |
|  [01]   | `Deploy`             | Processes, tasks and routes, with the resources and machines no other app uses |
|  [02]   | `Resize`, `RollBack` | Continuous processes and routes                                                |
|  [03]   | `Remove`             | Processes, tasks, routes and caches                                            |

- Shared instances are `Required`, and the other apps they serve are `Affected`
- Senders to a queue are consumers of the app that receives it
- `Remove` keeps databases, buckets, key-value data, declared instances and machines under `Reason::Retained` or their links
- `Remove` returns `PlanError::Stranded` while an app outside the selection calls the removed app or sends to its queue
- Select an app from the document that declares it. Use the recorded document to remove an app the current one lacks
- `resources::resolved` computes what one computer runs from `local`, and its `dependencies` answer the same questions

## [03]-[ASSIGNMENT]

Unselected workloads keep the machines `Evidence` finds them on. They hold their processors, memory, accelerators and ports, and a selected app must stay reachable from the machines of its callers.

- `Evidence::running` names each workload on a machine. `Evidence::retained` names the machine that stores an instance's data
- `PlacementConflict::Absent` names a required workload that `Evidence` does not find
- `Limits::disk_bytes` is the space left to write, which excludes what neighbors store
- `Schedule::eligibility` states for each machine how many copies of a workload fit, or what it lacks
- `Placement::termination` is set where the solver stopped before it proved the best assignment
- `Placement::admit` compares a placement with newer evidence and returns its private paths
- Solver units are at most a millionth of a machine's capacity. An assignment within one unit per workload of a full machine can be refused

`PlanError::Refused` holds faults of the definition and `PlanError::Conflicts` those of the machines.

## [04]-[SERVICES]

Instances with `serves` select requests from listed apps and stand-alone named queues. One instance without `serves` receives all remaining requests in its category. Other requests get their own instance. Apps that share a bucket use one instance for it.

- Self-hosted instances use the pinned major version of their engine from `images.toml`
- Hosted placement passes an explicit `major` to the provider
- `extensions.toml` names the PostgreSQL extensions that need a preloaded library, a background worker or the spatial image
- `shared_preload_libraries` and `output_plugin_libraries` settings list plain names, and extensions add their own
- AWS bucket name reservations apply to the Amazon S3 global namespace
- `connection::Bindings` resolves each app request to its connection values
