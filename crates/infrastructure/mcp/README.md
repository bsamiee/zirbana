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

- `up` answers with the ports and endpoints once the apps run, also when a terminal already runs them. Call it again after a change to the code
- Sessions last until `down`, the next `up` in their directory or the end of the server. Run `down` before a local `apply`
- `zirbana://sessions` holds each directory `up` runs, with its ports, or the failure that ended its session
- Tool names replace spaces in command names with hyphens (`state-repair` for `state repair`)
- Set `apps` on `plan` or `apply` to change those apps alone, such as `["app:shop"]`
- Set `out` on `plan`, `rollback` or `destroy` to save the plan to a project file
- Pass that path to `apply` as `plan` and omit `environment`. Pass it again to resume a deployment
- Clients can run `daemon-status` without approval. `daemon-restart` asks the supervisor to restart the unit
- Set `directory` to a project path relative to the server's project or an absolute path. Set `within` to bound an operation, or the start of `up`
- Operations that change something run as tasks for clients that support tasks
- Task status and progress notifications name each change as it starts and ends
- Cancelled operations answer with what they finished
- Failures include the class, causes, definition positions, any recovery tool and any partial result, in a task as in a call
- Resources hold the schema, the evaluated document and the sessions
- Long output keeps its start and end and states how many bytes were left out

Feature `stdio` is on by default and serves standard input and output.
