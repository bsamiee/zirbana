# [DEPLOYMENT]

`zirbana-deployment` plans, applies, rolls back and removes the backend that a Zirbana definition describes, on servers or on this computer. The `zirbana` command line and its MCP server are built on it. Use it to run the same operations inside a program of your own.

This program plans the environment `production`, prints the plan and applies it at once:

```rust
use std::env;
use std::error::Error;
use std::path::PathBuf;

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::requests::defined;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let host = Host {
        root: env::current_dir()?,
        home: env::home_dir().ok_or("no home directory")?,
        path: env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read(PathBuf::from("/usr/local/bin/zirbana"))?,
        auth_config: None,
        doppler_token: None,
        started: Timestamp::now(),
    };
    let run = Run::new("release", host.started).with_signals()?;
    let released = defined(&run, &host, async |run, definition| {
        let proposal = Proposal::prepare(run, definition.document(), &Name::try_new("production")?, &Apps::new(), &host).await?;
        println!("{}", proposal.report());
        let outcome = proposal.apply(run, None).await?.outcome;
        outcome.released.iter().for_each(|app| println!("app {app} released"));
        outcome.withheld.keys().for_each(|address| println!("{address} did not run"));
        DeploymentError::all(outcome.failures)
    });
    Ok(released.await?)
}
```

`defined` evaluates `backend.ts` or `backend.py` in `Host::root` and applies the `timeout` it declares. The package runs on Linux and macOS and needs a nightly Rust toolchain.

- `Host::engine` has to be the `zirbana` executable of the same release, and not your program
- `Host::started` dates the release, and `timeout` counts from it. Set it again for each operation of a program that keeps running
- `Host::path` has to hold `node` or `python3`, whichever the definition needs
- Credentials come from the [environment variables](../../../cli/README.md#02-options) of your process, or from Doppler
- Images and dumps pass through the temporary folder. Where `/tmp` is memory, as on Debian 13, set `TMPDIR` to a disk

## [01]-[OPERATIONS]

[Releases](../../../docs/design/releases.md) describes what these calls do to an environment, and [backups](../../../docs/design/backup-and-movement.md) what an archive covers.

| [INDEX] | [CALL]                                       | [EFFECT]                                                         |
| :-----: | :------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `plan::inspect`                              | Shows what would change                                          |
|  [02]   | `plan::Proposal::prepare`, then `apply`      | Plans, then releases                                             |
|  [03]   | `rollout::apply`                             | Releases without showing a plan                                  |
|  [04]   | `plan::Executable::apply`                    | Releases a plan you saved                                        |
|  [05]   | `rollback::plan`, then `Rollback::restore`   | Returns to an earlier release                                    |
|  [06]   | `retirement::plan`, then `Retirement::apply` | Removes apps, data or an environment, and empties former servers |
|  [07]   | `development::Session::start`, then `follow` | Runs the backend on this computer and follows edits              |
|  [08]   | `continuity::backup`                         | Archives databases and key-value stores on your machines         |
|  [09]   | `continuity::removal::plan`, then `apply`    | Removes one archive                                              |
|  [10]   | `continuity::verify`, `continuity::recover`  | Restores a copy into a temporary server, to test it              |
|  [11]   | `inspection::repair`                         | Completes or undoes what a killed run left                       |

The request `requests::backups::BackupRestore` returns a hosted database to a backup or a time on a new server. No call puts an archive back into service, which you do [with the package of its engine](../../../docs/design/backup-and-movement.md#05-recovery).

`Ok` of an `apply` does not mean that everything was done. It returns `Err` only when it was refused before its first change. Otherwise read the `outcome` of `Applied`:
- `released` and `removed` name the apps that changed or are gone
- `failures` holds the errors, each with its address
- `withheld` names the changes that did not run and what they waited for

Removals state their errors in `unresolved` of `retirement::Applied`. After a failure or an interruption, repeat the call to continue. Saved deployments and removals can be applied again, and a rollback needs a new plan for the same release.

`Apps` limits a plan to the apps you name. An empty set covers the environment, and only then does `apply` remove what the definition no longer declares.

### [01.1]-[SAVED_PLANS]

To review now and apply later, call `inspect` with `true` and serialize `Plan::executable`. This uploads the source of each app to the declared `registry`. There is no plan to save while `Plan::partial` is true, which means that something could not be read.

Store the first saved plan of an environment like a secret, as it holds the key that hides secrets in plans. `Executable::apply` returns `DeploymentError::Stale` when something changed since the review.

### [01.2]-[STOPPING_A_RUN]

Stop a run through its `Run`: with a signal after `with_signals`, a time limit in `within`, or the token of `with_cancellation`. It then [ends in order](../../../docs/design/releases.md#03-interruption). If you drop its future instead, a process can stay down, or both versions of an app can run.

After `with_signals`, `SIGINT` and `SIGTERM` stop the run and not your program.

`defined` closes the SSH connections of its work before it returns, also after a failure, and waits until commands that still run on a server got `TERM`. For calls outside `defined`, put them in `Run::connected`, which does the same, and pass on the `Run` that it gives you.

## [02]-[LOCAL_APPLY]

`Session::start` runs services and apps on this computer, and `rollout::apply` with `Target::Local` runs services, containers and daemons without the apps. [Development](../../../docs/design/development.md) says what stays afterwards.

- Keep the `Session`. Its containers go 10 seconds after the last holder ended, and `follow` keeps it until the run is stopped
- `follow` hands your `Reply` the session, then its state after each edit
- Read `Session::outcome`. `start` succeeds when one app serves, even if others failed
- Call `Edits::open` before you load the definition, so that `follow` also sees edits made during the start. With `None`, it follows no edits
- On Linux, Docker is installed if there is none, and your user joins the group `docker`. A plan names both and does neither
- When `DeploymentError::needs_group` is true, start your program again with `zirbana_machine::docker::with_group`

Sessions run a `release` task again when it failed, was cut off, or one of these differs from its last successful run:
- Image of the app, or declaration of the task
- Settings and secrets of the app
- Identity of a database, bucket or key-value store the app requests, which changes when it is deleted and created again

## [03]-[ERRORS]

`DeploymentError::class` says what a repetition would do. For more than one failure, it is the lowest row that applies.

| [INDEX] | [CLASS]       | [CALLER]                                                        |
| :-----: | :------------ | :-------------------------------------------------------------- |
|  [01]   | `Unavailable` | Restore access to the machine, supplier or service, then repeat |
|  [02]   | `Retry`       | Repeat later, from a new plan                                   |
|  [03]   | `Refused`     | Correct the definition, or plan again                           |
|  [04]   | `Forbidden`   | Correct the credential or the host key                          |
|  [05]   | `Defect`      | Report it, as the engine is at fault                            |

`advice` returns the request that helps, and prints as its command. When another run holds an address, it is `state inspect`, which ends nothing. Release that claim only when [the run has stopped](../../../cli/README.md#042-another_run_holds_an_address). The advice is the same when an order got no reply. [Look at the supplier](../../../cli/README.md#043-order_without_answer) before you send another, or you can pay twice.

## [04]-[OWN_INTERFACE]

`requests::each` lists every operation as a command with arguments, description and answer. The command line and the [MCP server](../mcp/README.md) are made from it. Implement `Visitor` and `Reply` to offer them in another way, and wrap a value that can hold a secret in `Withheld`.
