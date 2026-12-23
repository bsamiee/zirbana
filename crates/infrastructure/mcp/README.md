# Backend operations for agents

`zirbana-mcp` serves the operations of `zirbana-deployment` as tools and resources of the Model Context Protocol. An agent plans, applies, rolls back, backs up and observes a project with the same operations and results the command line uses.

```rust
use tokio::task::LocalSet;
use zirbana_deployment::host::Host;
use zirbana_mcp::{Server, TransportError};

async fn serve(host: Host) -> Result<(), TransportError> {
    let shutdown = async { drop(tokio::signal::ctrl_c().await) };
    LocalSet::new().run_until(Server::new(host, None).serve_stdio(shutdown)).await
}
```

`Host` names the project folder, the caller's home and the engine binary. Tools take the arguments of the command they are named after (`state-repair` for `state repair`), and `destroy-apply` and `rollback-apply` take the plan `destroy` and `rollback` returned. Each takes `directory` to select another project below that folder and `within` to bound its time. The server runs its work on the current thread, so it is polled inside a `LocalSet`.

- Tools state whether they read, change or replace
- Long operations run as tasks for clients that support them, and cancelling a task cancels its operation
- Failures return their message and sources, the tool that recovers, positions in the definition and the result reached before
- Resources hold the schema, the evaluated document, and the plan, state, metrics and backups of each environment
- Long output keeps its start and end and states how many bytes were left out

Feature `stdio` is on by default and serves standard input and output.
