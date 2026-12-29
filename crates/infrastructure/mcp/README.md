# [MCP]

`zirbana-mcp` lets an agent plan, apply and observe a Zirbana project over the Model Context Protocol. Its tools are the [commands of the CLI](../../../cli/README.md) with the same options, results and errors. `zirbana mcp` runs this server. Use the library to put it into a program of your own, or behind another transport.

```rust
use std::env;

use jiff::Timestamp;
use zirbana_deployment::definition::Source;
use zirbana_deployment::host::Host;
use zirbana_deployment::host::engine::Engine;
use zirbana_mcp::Server;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host {
        root: std::fs::canonicalize("shop")?,
        definition: Source::Project,
        secret_root: None,
        sql: None,
        home: env::home_dir().ok_or("no home folder")?,
        path: env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read("/usr/local/bin/zirbana".into())?,
        started: Timestamp::now(),
    };
    let stopped = async { drop(tokio::signal::ctrl_c().await) };
    Server::new(host, None).serve_stdio(stopped).await?;
    Ok(())
}
```

- `root` is the project, and `engine` the `zirbana` executable of the same version as this library
- `Source::Document` sets a [compiled definition](../../../docs/design/definition.md#011-compiled_definitions) for calls without a `definition`
- In place of `None`, `new` takes a time limit for every operation
- `serve_stdio` comes with the feature `stdio`, which is on by default. `serve` takes any transport of `rmcp`
- Await either one in the main future of Tokio or in `Runtime::block_on`, as neither can move between threads

Credentials come from the environment of the server. Many clients start a server with few variables, so state in the client's configuration those that `plan` names as missing.

## [01]-[TOOLS]

Tool names replace spaces in command names with hyphens (`state-repair`). Use the argument names in each tool's input schema, such as `recover_machine` for `apply`. `telemetry serve` has no tool, and `logs` returns a snapshot.

Each tool carries a hint, by which a client can decide whether to ask you:

| [INDEX] | [HINT]      | [TOOLS]                                                                                                                |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Read-only   | `config`, `logs`, `cost`, `daemon-status`, and those that list, inspect or query, such as `backup-list`                |
|  [02]   | Destructive | `apply`, `delivery`, `exec`, `connect`, `prune`, `queue-discard`, `daemon-restart`, `telemetry-retention`              |
|  [03]   | Destructive | `copy`, `rebind`, `state-unlock`, `state-move`, `state-share`                                                          |
|  [04]   | Neither     | `plan`, `rollback`, `repeat`, `destroy`, `backup-create`, `backup-remove`, `up`, `down`, `generate` and `state-repair` |

`rollback`, `repeat`, `destroy` and `backup-remove` only plan here. To carry one out, the agent saves its plan with `out: "rollback.json"` and passes that file to `apply` as `plan`. Your client can ask you at that call.

Hints confine nobody:
- `exec` and `connect` run any command, so an agent that may call them without a question can do everything else as well
- Reading a project runs its definition, a program with the credentials of the server. `directory` selects any folder of your user
- Agents read all that `exec`, `connect` and `logs` print, credentials included

## [02]-[RUNNING_WORK]

Pass a progress token to receive changes under `_meta["zirbana/progress"]`. A `run` event names the environment and run ID. Each `runEvent` includes a persistent `sequence`. If notifications fall behind or delivery fails, the tool result sets `_meta["zirbana/progressIncomplete"]` to `true`. To replay missed events, call `run-follow` with `after` set to the last sequence before the gap, or zero if you received none.

Closing the connection requests cancellation of an attached `apply`. Use `detach: true` to start a worker on the submitting machine or `handoff: true` to leave the run for the controller. Both return a receipt. Save `result.value.environment` and `result.value.id` before closing the connection.

On another connection, call `run-follow` with the receipt's `environment` and `id` and the project's `directory`. Closing this connection ends only the watch. Read `result.status.state` for the outcome of the run. The watch can complete even when the run fails. In that case `result.status.failure` holds the cause and any partial result. Use `run-resume` or [`run-cancel`](../../../docs/design/releases.md#03-interruption) with the same identity to continue interrupted work or ask the worker to stop.

`up` answers once its first attempt is through and an app serves. An app that failed to start has the failure under `update` in `components`. The server owns the [session](../../../docs/design/development.md#01-sessions) until `down`, a successful replacement `up` or server shutdown. Call `down` before a local `apply`. It stops running and starting sessions for that project and waits for release. [Container cleanup](../../../docs/design/development.md#02-what_stays) can finish later.

Sessions [follow edits](../../../docs/design/development.md#011-edits). In `zirbana://sessions`, each directory's `running` record is the [session as it stands](../../../docs/design/development.md#012-reports). After an edit, wait until `settled` is true and compare the `revision` of the session with the one each process serves. A `lost` record contains the error that ended its session.

When a local operation has added your user to the group `docker`, the call fails with a message that names the group. Log in again and start the client from there.

Clients that support tasks can poll `tasks/get` and request cancellation with `tasks/cancel`. A cancelled operation can return a tool result with a run ID or partial output. A task belongs to its server. After a reconnect, use the run ID to follow the operation independently of its task.

## [03]-[FAILURES]

Each tool publishes its output schema. Read `structuredContent.status` to select `result` for a completed operation or `failure` for a failed one. A command that exits unsuccessfully also sets `isError` and carries its exit code or interruption in `result`. In a failure, `class` says what a repetition would do, `diagnostics` gives each message with its optional primary position and related positions, `partial` holds what was done and `run` identifies an accepted run.

When a failure includes `next`, pass it as the parameters of `tools/call`. Its `name` identifies the tool. If you passed `directory` to the current call, `next.arguments.directory` repeats that path. Add the `definition` you passed yourself. This also applies to failures in a run report, replayed events and live progress. For an address that another run holds, `state-inspect` names the holder and leaves the claim in place. Before `state-unlock`, [look at that run](../../../cli/README.md#042-another_run_holds_an_address).

`exec`, `connect` and `logs` keep the first and last 256 KiB of a longer stream, and `omittedBytes` counts the rest.
