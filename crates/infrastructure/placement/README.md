# [PLACEMENT]

`zirbana-placement` assigns processes, containers and services to machines using caller-supplied capacity, quotas, spread and data locations.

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

`resources::resolved` computes what one computer runs from `local`. Named environments and `local` use the same instance grouping. An instance with `serves` selects requests from listed apps and stand-alone named queues. An instance without `serves` receives all remaining requests in its category. Other requests get their own instance. A bucket shared by apps uses one instance for all of them.

Each self-hosted instance uses the pinned major version of the selected service engine. Hosted placement passes an explicit `major` to the selected provider. AWS bucket name reservations apply to the Amazon S3 global namespace. `connection::Bindings` resolves each app request to its connection values.
