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

`root` is the project, and `engine` the `zirbana` executable that the server copies to machines, of the same version as this library. In place of `None`, `new` takes a limit for the time of every operation. `serve_stdio` comes with the feature `stdio`, which is on by default. `serve` takes any transport of `rmcp`. Await either one in the main future of Tokio or in `Runtime::block_on`, as neither can move between threads.

Credentials come from the environment of the server. Many clients start a server with few variables, so state in the client's configuration those that `plan` names as missing.

## [01]-[TOOLS]

Tools are named after commands, with hyphens for spaces, as in `state-repair`. `telemetry serve` has none, `logs` cannot follow, and `down` ends what `up` holds. Options have the names of the CLI in camel case, and `apps: ["app:shop"]` selects apps of `plan` and `apply`.

Each tool carries a hint, by which a client can decide whether to ask you:

| [INDEX] | [HINT]      | [TOOLS]                                                                                                                                             |
| :-----: | :---------- | :-------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Read-only   | `config`, `logs`, `cost`, `daemon-status`, and those that list, inspect or query, such as `backup-list`                                             |
|  [02]   | Destructive | `apply`, `delivery`, `backup-create`, `connect`, `exec`, `daemon-restart`, `prune`, `telemetry-retention`, and `state-unlock`, `-move` and `-share` |
|  [03]   | Neither     | All others, such as `plan`, `rollback`, `destroy`, `up`, `down`, `generate` and `state-repair`                                                      |

`rollback` and `destroy` only plan here, and refuse `apply: true`. To carry one out, the agent saves its plan with `out: "rollback.json"` and passes that file to `apply` as `plan`, without `environment` or `apps`. Your client can ask you at that call. `plan` saves in the same way, and passing its file again resumes an unfinished deployment. `out` takes a new or empty file, or one that holds a saved plan, and refuses any other.

These hints guide a client and confine nobody:
- `exec` and `connect` run any command, so an agent that may call them without a question can do everything else as well
- Reading a project runs its definition, a program with the credentials of the server. `directory` selects any folder of your user
- Agents read all that `exec`, `connect` and `logs` print, credentials included

Every tool takes `directory`, relative to the project or absolute, and `within`, such as `10m`. The shortest of `within`, the limit of the server and the `timeout` of the definition counts.

## [02]-[RUNNING_WORK]

Operations end with their client. When the agent cancels a call or closes the connection, or you stop the server, the server interrupts each operation as Ctrl+C does in the CLI and waits until it has recorded its state. Call `apply` again to continue. [Interruption](../../../docs/design/releases.md#03-interruption) says what stands until then.

`up` answers with the ports and addresses once the apps run, and the server holds the [session](../../../docs/design/development.md#01-sessions) from then on:
- Call `up` again after a change to the code or the definition. `within` limits the start alone
- Read `failures` and `withheld` in its answer. The call counts as a success as long as one app serves
- Sessions last until `down`, the next `up` for the folder or the end of the server. Call `down` before a local `apply`
- `zirbana://sessions` holds the ports of each session. When one ends on its own, as after a restart of Docker, it holds the failure

Clients that support tasks get one for each tool that is not read-only, and can do other work meanwhile. The server keeps the result until it stops. If the call states `within`, it keeps the result for that time, at least five minutes. When a result is lost, `state-inspect` shows what happened.

## [03]-[ANSWERS]

Failures are results with `isError`, or failed tasks with the same fields under `data`. Wrong arguments give a message alone, which names the argument.

- `message` holds the error with its causes, and `positions` the lines of the definition at fault
- `class` is `refused`, `forbidden`, `retry`, `unavailable` or `defect`. After `refused`, the same call fails again until somebody corrects something
- `partial` holds the report of what was done before the failure
- `next` is a call that can help, with its arguments

Agents tend to follow `next`. For an address that another run holds it is `state-inspect`, which ends nothing. Before `state-unlock`, [look at that run](../../../cli/README.md#042-another_run_holds_an_address).

`exec`, `connect` and `logs` return exit code or signal and both streams. Streams over 512 KiB keep their first and last 256 KiB, and `omittedBytes` counts the rest.

Resources describe the project of the server: `zirbana://schema` holds the JSON Schema of definitions, and `zirbana://document` the evaluated one. `zirbana://sessions` lists what `up` holds in every folder. For another folder, call `config` with `directory`.
