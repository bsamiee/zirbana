# Placement of workloads on machines

`zirbana-placement` assigns the processes, containers and services of a backend to machines under capacity, quota, spread and location of existing data. It reads no system: the caller passes what each machine has.

```rust
use microlp::SolveOptions;
use zirbana::{Document, Environment};
use zirbana_placement::PlanError;
use zirbana_placement::placement::placed;
use zirbana_placement::scheduling::Evidence;

fn assignments(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Vec<String>, PlanError> {
    let candidates = placed(document, environment).map_err(PlanError::Refused)?;
    let placement = candidates.schedule(document, environment, evidence)?.solve(SolveOptions::default())?;
    Ok(placement.allocations().map(|held| format!("{} runs {} of {}", held.machine, held.copies, held.workload)).collect())
}
```

- `Evidence` holds each machine's limits, addresses, running workloads and stored data, and the quotas left at its provider
- `Schedule::eligibility` states for each machine how many copies of a workload fit, or what it lacks
- `PlanError::Refused` holds faults of the definition, `PlanError::Conflicts` those of the machines
- `Placement::termination` is set where the solver stopped before it proved the best assignment
- `Placement::admit` compares a placement with newer evidence and returns its private paths

`resources::resolved` returns what one computer runs, with no machine to choose. `connection::Bindings` answers the connection values an app receives for each request, over self-hosted and hosted services alike. `catalog` holds each self-hosted service's pinned image, ports, generated secrets, volume and memory limit.
