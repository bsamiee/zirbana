# [MCP]

`zirbana-mcp` lets an agent plan, apply and observe a Zirbana project over the Model Context Protocol. Its tools are the [commands of the CLI](../../../cli/README.md) with the same options, results and errors. `zirbana mcp` runs this server. Use the library to put it into a program of your own, or behind another transport.

```rust
use std::env;

use jiff::Timestamp;
use zirbana_deployment::host::{Engine, Host};
use zirbana_mcp::Server;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host {
        root: std::fs::canonicalize("shop")?,
        home: env::home_dir().ok_or("no home folder")?,
        path: env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read("/usr/local/bin/zirbana".into())?,
        auth_config: None,
        doppler_token: None,
        started: Timestamp::now(),
    };
    let stopped = async { drop(tokio::signal::ctrl_c().await) };
    Server::new(host, None).serve_stdio(stopped).await?;
    Ok(())
}
```

- `root` is the project, and `engine` the `zirbana` executable of the same version as this library
- In place of `None`, `new` takes a time limit for every operation
- `serve_stdio` comes with the feature `stdio`, which is on by default. `serve` takes any transport of `rmcp`
- Await either one in the main future of Tokio or in `Runtime::block_on`, as neither can move between threads

Credentials come from the environment of the server. Many clients start a server with few variables, so state in the client's configuration those that `plan` names as missing.

## [01]-[TOOLS]

Tool names replace spaces in command names with hyphens (`state-repair`). Arguments use the CLI option names in camel case. `telemetry serve` has no tool, and `logs` returns a snapshot.

Each tool carries a hint, by which a client can decide whether to ask you:

| [INDEX] | [HINT]      | [TOOLS]                                                                                                                   |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Read-only   | `config`, `logs`, `cost`, `daemon-status`, and those that list, inspect or query, such as `backup-list`                   |
|  [02]   | Destructive | `apply`, `delivery`, `exec`, `connect`, `prune`, `backup-create`, `daemon-restart`, `telemetry-retention`                 |
|  [03]   | Destructive | `rebind`, `state-unlock`, `state-move`, `state-share`                                                                     |
|  [04]   | Neither     | All others, such as `plan`, `rollback`, `repeat`, `destroy`, `backup-remove`, `up`, `down`, `generate` and `state-repair` |

`rollback`, `repeat`, `destroy` and `backup-remove` only plan here. To carry one out, the agent saves its plan with `out: "rollback.json"` and passes that file to `apply` as `plan`. Your client can ask you at that call.

Hints confine nobody:
- `exec` and `connect` run any command, so an agent that may call them without a question can do everything else as well
- Reading a project runs its definition, a program with the credentials of the server. `directory` selects any folder of your user
- Agents read all that `exec`, `connect` and `logs` print, credentials included

## [02]-[RUNNING_WORK]

Operations end with their client. When the agent cancels a call or closes the connection, or you stop the server, each operation [ends in order](../../../docs/design/releases.md#03-interruption). Call `apply` again to continue.

`up` answers once an app serves. Inspect `failures` for any apps that failed to start. The server owns the [session](../../../docs/design/development.md#01-sessions) until `down`, a replacement `up` for the directory, or server shutdown. Call `down` before a local `apply`.

Sessions [follow edits](../../../docs/design/development.md#011-edits). In `zirbana://sessions`, each directory's `running` record contains the latest reply, including `failures` from the last edit and `earlier` processes still serving their previous version. A `lost` record contains the error that ended its session.

When a local operation has added your user to the group `docker`, the call fails with a message that names the group. Log in again and start the client from there.

Clients that support tasks can do other work while a tool runs. The server keeps a result until it stops, or for the time limit of the call. When a result is lost, `state-inspect` shows what happened.

## [03]-[FAILURES]

Failures are results with `isError`, or failed tasks. `class` says what a repetition would do, and `partial` holds what was done before the failure.

`next` is a call that can help, with its arguments, and agents tend to follow it. For an address that another run holds it is `state-inspect`, which ends nothing. Before `state-unlock`, [look at that run](../../../cli/README.md#042-another_run_holds_an_address).

`exec`, `connect` and `logs` keep the first and last 256 KiB of a longer stream, and `omittedBytes` counts the rest.
