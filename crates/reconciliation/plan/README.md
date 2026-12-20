# Placement and service planning

`zirbana-plan` resolves backend declarations without contacting hosts. It models workload placement, scoped service shares, connection values and storage identities.

## Use in a Rust project

Add `zirbana-plan` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Pass a decoded `Document` and operating system to `resolved` for local resources. For a named environment, use `placed` to resolve candidate placement, supply inventory evidence to `Placement::schedule` and call `Schedule::solve` within the caller's time budget.

Keep an unresolved resource or failed assignment visible to the caller. A declared machine choice, a candidate and a scheduled workload have different meanings. Use the connection types to represent who consumes an address and which location it describes.
