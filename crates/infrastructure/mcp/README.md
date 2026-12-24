# [MCP]

`zirbana-mcp` serves the operations of `zirbana-deployment` as tools and resources of the Model Context Protocol. An agent plans, applies, rolls back, backs up and observes a project with the same operations and results the command line uses.

```rust
use zirbana_deployment::host::Host;
use zirbana_mcp::{Server, TransportError};

async fn serve(host: Host) -> Result<(), TransportError> {
    let shutdown = async { drop(tokio::signal::ctrl_c().await) };
    Server::new(host, None).serve_stdio(shutdown).await
}
```

Await `serve_stdio` from Tokio's main future or `Runtime::block_on`. `Server::serve` accepts an RMCP transport for other connections. `Host` sets the project directory, caller's home and engine binary.

- Tool names replace spaces in command names with hyphens (`state-repair` for `state repair`)
- Pass `plan`'s `executable` object to `apply` as `plan`. Omit `environment`. Supply the same object to resume
- Pass the `plan` from `destroy` or `rollback` to `destroy-apply` or `rollback-apply`
- Call `daemon` with `action` set to `status` or `restart` and the daemon's `name`. Set `environment` and `machine` to select a named host
- Set `directory` to a project path relative to the server's project or an absolute path. Set `within` to bound an operation
- Long operations with a time limit run as tasks for clients that support tasks
- Failures include the class, causes, definition positions, any recovery tool and any partial result
- Resources hold the schema, the evaluated document, and the plan, state, metrics and backups of each environment
- Long output keeps its start and end and states how many bytes were left out

Feature `stdio` is on by default and serves standard input and output.
