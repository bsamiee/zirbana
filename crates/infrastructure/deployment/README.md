# [DEPLOYMENT]

`zirbana-deployment` plans, applies, rolls back and removes the backend that a Zirbana definition describes, on servers or on this computer. The `zirbana` command line and its MCP server are built on it. Use it to run the same operations inside a program of your own.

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

`defined` evaluates `backend.ts` or `backend.py` in `Host::root` and applies the `timeout` it declares. Errors about the definition name its file and line. Operations below take its `Document`, so a program can also decode one that `zirbana config` printed.

- `Host::engine` has to be the `zirbana` executable of the same release, and not your program. Local sessions start it
- `Host::started` dates the release, and `timeout` counts from it. In a program that keeps running, set it again for each operation
- `Host::path` has to hold `node` or `python3`, whichever the definition needs
- Credentials come from the [environment variables](../../../cli/README.md#02-options) of your process, or from Doppler
- Images, dumps and clones are staged in the temporary folder of your process. Where `/tmp` is memory, as on Debian 13, set `TMPDIR` to a disk
- `Run::with_signals` takes over `SIGINT` and `SIGTERM`, which from then on stop the run and not your program

Linux and macOS are supported, with a nightly Rust toolchain.

## [01]-[OPERATIONS]

| [INDEX] | [CALL]                                       | [RETURNS]                     | [AFTER_AN_INTERRUPTION]                     |
| :-----: | :------------------------------------------- | :---------------------------- | :------------------------------------------ |
|  [01]   | `plan::inspect`                              | `Plan`                        | Repeat it                                   |
|  [02]   | `plan::Proposal::prepare`, then `apply`      | `Plan`, then `Applied`        | Prepare and apply again                     |
|  [03]   | `rollout::apply`                             | `Applied`, without a review   | Repeat it                                   |
|  [04]   | `plan::Executable::apply`                    | `Applied`                     | Apply the same plan again                   |
|  [05]   | `rollback::plan`, then `Rollback::restore`   | `Rollback`, then `Applied`    | Plan again with the ID of the same release  |
|  [06]   | `retirement::plan`, then `Retirement::apply` | `Retirement`, then `Applied`  | Apply the same plan again                   |
|  [07]   | `development::Session::start`, then `hold`   | `Session` of this computer    | Start again                                 |
|  [08]   | `continuity::backup`                         | `Backups`                     | Repeat it. An uploaded archive is completed |
|  [09]   | `continuity::removal::plan`, then `apply`    | `Removal`, then `Removed`     | Apply the same plan again                   |
|  [10]   | `continuity::verify`, `continuity::recover`  | `Recovery` of a trial restore | Repeat it                                   |
|  [11]   | `inspection::repair`                         | `RepairReport`                | Repeat it                                   |

[Releases](../../../docs/design/releases.md) describes what these operations do to an environment, and [backups](../../../docs/design/backup-and-movement.md) what an archive covers. `continuity::recover` restores a fresh copy of a live database into a temporary server. No operation here puts an archive back into service.

`Ok` does not mean that everything was done. `Err` means that an operation was refused before its first change. After that, `apply` returns `Applied`, and its `outcome` says how far it came:
- `released` names the apps whose release changed, and `removed` the apps that are gone
- `failures` holds the errors, each with its address. A run that was stopped adds `DeploymentError::Ended`
- `withheld` names each change that did not run and what it waited for. An empty set means that the run ended first

`unresolved` of `retirement::Applied` returns the errors of a removal. What stopped halfway is recorded, so a repetition as in the last column continues it.

`Apps` limits a plan to the apps you name. An empty set covers the environment, and only such a run removes what the definition no longer declares. `Target::Local` takes no apps.

To review now and apply elsewhere, call `inspect` with `true` and serialize `Plan::executable`. This uploads the source of each app to the declared `registry`. There is no executable plan for `Target::Local`, nor while `Plan::partial` is true, which means that something could not be read or placed. The first one of an environment holds the key that hides secrets in plans, so store it like a secret. `Executable::apply` returns `DeploymentError::Stale` with the address once something changed that is not its own work. `Rollback` and `Retirement` serialize as well.

Stop a run through its `Run`: with a signal, `within`, or the token of `with_cancellation`. It then [ends in order](../../../docs/design/releases.md#03-interruption). A second signal ends the time that orders under way have for their reply. If you drop its future, it leaves what a killed process leaves.

`Plan::changes` leaves out logins and variables, which `Plan::graph` holds for `apply`. Neither the graph nor `Plan::executable` is in the JSON.

`requests` has these operations as commands with arguments, description and `Printable` answer. Put a value that can hold a secret into `Withheld`, which removes it, or `Kept`, which leaves the value out. The command line and the [MCP server](../mcp/README.md) read them from `requests::each`. Implement `Visitor` and `Reply` to offer them in another way. `up` answers once its apps run, and its future ends with the session. `tokio::spawn` cannot take the future of `Request::answer`, as it stays on its thread.

## [02]-[LOCAL_APPLY]

`Session::start` and `rollout::apply` with `Target::Local` run the backend on this computer. [Development](../../../docs/design/development.md) describes both for a user. A session starts the apps as well, and `rollout::apply` starts services, containers and daemons alone.

- `Session::start` returns an error if something failed and no app serves. Otherwise `Session::outcome` holds what failed
- Keep the `Session`. Its containers go 10 seconds after the last holder ended, and `hold` keeps it until the run is stopped
- `hold` returns the failures of the start once the session ends, so print `Session::outcome` before
- `inspect` reads databases on their server. If a server that has data is stopped, or Docker is, the plan is partial

Sessions run a `release` task again when one of these differs from its last successful run:
- Image of the app, or declaration of the task
- Settings and secrets of the app
- Identity of a database, bucket or key-value store the app requests, which changes when it is deleted and created again

Tasks that failed or were cut off run again in any case.

On Linux, a local operation installs Docker if there is none and adds the user to the group `docker`. Your process is not in that group yet, and `DeploymentError::needs_group` answers true for the error it gets. Start your program again with `zirbana_machine::docker::with_group`, or after a new login.

## [03]-[ORDER_AND_TIME]

Plans hold one [graph](../provisioning/README.md) with a change for each address. A change starts as soon as those it needs are done, so machines, databases and apps proceed side by side. If one fails, only what needs it is withheld. `Plan::changes` prints the order of a real plan. These rules make it:

| [INDEX] | [ADDRESS]                                         | [STARTS_AFTER]                                            | [TIME]     |
| :-----: | :------------------------------------------------ | :-------------------------------------------------------- | :--------- |
|  [01]   | `network:main`, its subnets and peerings          | Networks they belong to                                   | 10 minutes |
|  [02]   | `network:main/ingress`, the firewall              | Network                                                   | 5 minutes  |
|  [03]   | `…/gateway` of a subnet                           | Subnet                                                    | 15 minutes |
|  [04]   | `…/route-table` of a subnet                       | Subnet, gateway, peerings, forwarding machine             | 5 minutes  |
|  [05]   | `disk:data`, `address:edge`                       | Snapshot of the disk                                      | 10 and 5   |
|  [06]   | `snapshot:data`, `image:base`                     | Disk or machine it copies                                 | 1 hour     |
|  [07]   | `machine:web`                                     | Its subnets                                               | 15 minutes |
|  [08]   | `disk:data/attachment`, `address:edge/attachment` | Object and machine. Moved address: workloads there        | 10 minutes |
|  [09]   | `machine:web/runtime`, Docker                     | Machine, jump host, firewall, route table, attachments    | 15 minutes |
|  [10]   | `instance:main/runtime` at a provider             | Nothing                                                   | 45 minutes |
|  [11]   | `machine:web/services`, servers and containers    | Runtime                                                   | Own checks |
|  [12]   | `instance:main`, its databases and queues         | Server, and servers it exchanges messages with            | 45 minutes |
|  [13]   | `machine:web/daemons`                             | Services of that machine                                  | Own checks |
|  [14]   | `app:shop/artifacts`, the image                   | Runtime of its machines                                   | None       |
|  [15]   | `app:shop/process:web`, tasks included            | Image, resources, processes it calls, earlier tasks       | Own checks |
|  [16]   | `app:shop/ingress`, routes at the proxy           | Processes of the app, proxy                               | Own checks |
|  [17]   | `zone:example.com/tunnel`, then its connector     | Nothing, then the proxy                                   | 5 and 15   |
|  [18]   | `route:shop.example.com`, DNS and certificate     | Routes at the proxy, connector, moved address             | 15 minutes |
|  [19]   | `app:shop/release`                                | Every part and hostname of the app, finished or failed    | None       |
|  [20]   | `…/release` of a machine or server, `…/artifacts` | Releases of the apps, then removes what none of them uses | None       |

- Time counts from the start of a change. When it is over, the change fails, and the next run continues it
- Databases of one server share 45 minutes, schema changes included
- Own checks are the `ready` and `stop` times of the declaration. Tasks have no limit
- `timeout` and `Run::within` limit the whole run
- `Run::with_parallel` limits the changes at work on `machine:` addresses, for each machine. Apps, databases and orders at a supplier are not counted
- On this computer, daemons do not wait for services, and there are no routes

## [04]-[ERRORS]

`DeploymentError::class` says what a repetition would do. For more than one failure, it is the lowest row that applies.

| [INDEX] | [CLASS]       | [CAUSE]                                                                            | [CALLER]                      |
| :-----: | :------------ | :--------------------------------------------------------------------------------- | :---------------------------- |
|  [01]   | `Unavailable` | Machine, supplier or service did not answer, or a plan is partial                  | Restore access, then repeat   |
|  [02]   | `Retry`       | Another run holds an address, state changed since the plan, or the run was stopped | Repeat later, from a new plan |
|  [03]   | `Refused`     | Definition, saved plan or recorded request does not allow it                       | Correct that first            |
|  [04]   | `Forbidden`   | Credential is missing or rejected, or a machine shows another host key             | Correct the access            |
|  [05]   | `Defect`      | Fault of the engine                                                                | Report it                     |

`recovery` returns the operation that helps, with the environment, and `Recovery::request` its command. For an address that another run holds it is `InspectState`, which names the holder and ends nothing. Release that claim only when its holder has stopped, as [another run holds an address](../../../cli/README.md#042-another_run_holds_an_address) explains. For `SettleRequest`, an order got no reply and somebody has to [look at the supplier](../../../cli/README.md#043-order_without_answer) before a second one is sent.

`At` and `During` wrap an error with its address or operation, and `Failed` holds more than one. Errors of other packages are in `Foreign`, where `downcast_ref` finds the original, such as `rollback::RestoreError`.
