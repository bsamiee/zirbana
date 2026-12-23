# Placement and service planning

`zirbana-placement` resolves a document and computes assignments from supplied observations. Its results identify workloads, resource demand, service shares, and private paths.

## Resolve and schedule

Use `resources::resolved` for local resources or `placement::placed` for a named environment. Give `Placement::schedule` the machine, address, quota, and retained-storage evidence. `Schedule::eligibility` reports per-machine exclusions, including inaccessible dependencies. `Schedule::solve` accepts native solver limits. A feasible placement records an early solver stop in `Placement::termination`.

`PlanError` preserves request and placement diagnostics. Capacity equations use integer units. An assignment whose individual resource demand exceeds the host or account limit remains infeasible even when other coefficients fit in fewer digits.

After provisioning, call `Placement::admit` with fresh evidence. It returns refreshed routes alongside admission diagnostics. An executor can continue with independent hosts whose observations satisfy the plan. Route reports include every candidate path for each source and destination.

## Bind application requests

Build `connection::Bindings` once over the available instances. `get` resolves one request, `resolve` enumerates requests and results, and `needed` selects instances including reachable work databases and colocated storage proxies. `connect` accepts one target per instance, so an application can use hosted and machine endpoints together. A supplied process socket represents its observed address and port.

Choose `secrets::Scope` to resolve input requirements. `input_variables` returns credential alternatives and applicable optional provider variables. `unheld` reports missing inputs with their requesting subjects.
