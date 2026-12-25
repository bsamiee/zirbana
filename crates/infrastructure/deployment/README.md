# [DEPLOYMENT]

`zirbana-deployment` inspects a local or named environment and applies a backend definition. A caller can preview a change without starting a deployment.

```rust
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::{Apps, Target, inspect};
use zirbana_deployment::{Definition, DeploymentError};

async fn preview(host: &Host, environment: &Target) -> Result<String, DeploymentError> {
    let run = Run::new("plan", host.started).with_signals()?;
    let definition = Definition::load(&run, host).await?;
    let plan = inspect(&run.within(definition.document().timeout), definition.document(), environment, &Apps::new(), host, false).await?;
    Ok(plan.to_string())
}
```

`Host` identifies the project directory, user home, engine executable and program search path. `Run` holds the cancellation, time limit and concurrency limit of one request. Clone it to share them between operations. Choose `Target::Local` for this computer or `Target::Named` for an environment in the definition.

- `inspect` returns a report. Use `Plan::partial()` to distinguish incomplete observations and `Plan::changes` to read the graph `apply` runs
- Name apps in `Apps` to plan and apply those alone. An empty set covers the environment
- `rollout::apply` plans and applies a change from the document
- `plan::Proposal::prepare` keeps a named deployment in memory. Read `report()` and consume the proposal with `apply` in the same process
- Pass `true` to `inspect` to save a plan. A complete one is in `Plan::executable`, and the captured source a second runner needs is published. Read it as `plan::Executable` and call `apply` to start or resume
- A saved plan carries its release. While that release is unfinished, `apply` continues what its own run did. Once it is applied, each live change is refused by address and reason
- `Plan::executable` stays out of the JSON of a report. Before the first apply of an environment it holds the key of the digests in it, so keep that file as you keep the state
- `rollback` and `retirement` support saved plans. A rollback applies recorded releases of the apps
- `continuity` archives and restores data separately
- `requests` states each operation once, with its arguments and answer. The CLI and the MCP server read their commands and tools from `requests::each`
- `requests::access::Connect` opens a shell or service client. `metrics` samples machines, containers and services

`Plan::applications` holds the digest of each app's captured source, and its image once the declared `registry` holds one. A build goes to that registry, or to the engine of each machine that runs the app.

`DeploymentError` has a case where a caller can act. Any other failure is `Foreign`, which keeps the error of its package for `downcast_ref`. `class()` says whether to retry, correct or report it. After an interruption, inspect `recovery()`. A provider can accept a request before the engine receives its reply. When ownership remains uncertain, recover the recorded request before ordering another resource. Only release a claim once the previous writer has stopped.

## [01]-[NAMED_APPLY]

`plan` builds one [graph](../provisioning/README.md) of changes for a named environment, and `apply` runs it. Each change starts once the changes it needs are done, and independent machines, databases and apps proceed at the same time. At most `--parallel` changes run on one machine.

| [INDEX] | [ADDRESS]                              | [STARTS_AFTER]                                                | [TIME]     |
| :-----: | :------------------------------------- | :------------------------------------------------------------ | :--------- |
|  [01]   | `network`, `subnet`, `peering`         | Networks they belong to                                       | 10 minutes |
|  [02]   | `disk`, `attachment`                   | Source snapshot, then their machine                           | 10 minutes |
|  [03]   | `address`, `route-table`, `tunnel`     | Attachment target, forwarding gateway, nothing                | 5 minutes  |
|  [04]   | `image`, `snapshot`                    | Source machine or disk                                        | 1 hour     |
|  [05]   | `machine`, `runtime`, NAT gateway      | Subnets, then its firewall rules, jump host and routes        | 15 minutes |
|  [06]   | Managed `instance`                     | Nothing                                                       | 45 minutes |
|  [07]   | `services`, databases and queues       | Runtime of their machine. Each service and database by itself | Own checks |
|  [08]   | Tasks and processes of an app          | Image, own services and databases, called processes, tasks    | Own checks |
|  [09]   | Routes of an app at the proxy          | Processes of that app, then drain for `keep.stop.within`      | Own checks |
|  [10]   | Public host name and certificate       | Loaded routes, connected tunnel of its zone and moved address | 15 minutes |
|  [11]   | Release of an app                      | Every part and route of that app                              | None       |
|  [12]   | Unused pools, roles, containers, ports | Releases and routes that used them                            | None       |

Time counts from the start of the change. `timeout` and `--timeout` alone limit the whole run. When a run is stopped, supplier requests under way get ten seconds to record their reply. The result lists what is pending.

Services of a machine wait for another machine only when that machine calls them and is new in this run.

Failed changes withhold their dependents. Unreadable zones, prices, images and machines count as failures of what needs them. A refused schema, an unreadable database, a service that does not start or a route without a private path concerns its own app alone, also on a shared server.

Services, databases, queues, containers, daemons and processes have a record too, with their image or program digest, settings and containers. A change is planned when the declaration differs from the record, or when a recorded container is gone. Databases and daemons are [read while planning](../../../docs/design/releases.md#01-plans), so one that differs from its declaration is a change although its record agrees. Anything else is checked during the run and left out of the review. Release tasks run once for each release of their own app.

Runs for chosen apps change what [placement](../placement/README.md#02-selections) includes. What those apps need and already have stays as it is. Undeclared apps, containers and open ports are left to a run for the whole environment. Runs for different apps claim different addresses and proceed at the same time, unless both change something they share.

`existing` records an object without an owner, and no change or removal reaches it. `adopt` records the request that marked it. `Plan` lists the holdings of an account before the first of either. Adopting a database gives the login with its name a new password, and the plan says so. An override names a database or bucket on the server of the app.

A plan, a cost report and a removal look once at each supplier. One that cannot be reached is named at each address that needs it, and the rest stands. `apply` asks again when a change starts. A managed database is ordered open to every address, which its `create` change states under `accepts`.

Every other operation claims what it changes. Rollback is an apply of the apps it moves, and an app that release did not have is removed with them. Removal claims its objects and the owners of their containers. `state settle` and `state adopt` claim their object. `state repair` claims open requests and unfinished container replacements, and runs both as one graph that orders nothing. Backups claim the databases they capture, a preview its own environment, and `daemon restart` the daemon.

Apps commit one by one, each after its own routes. Apps that did not finish get their previous routes and containers back, and their new copies stop. First versions keep the processes that started.

Each supplier object has one record at its address, with its declared settings, native identity and open request. `app:<name>/release` records what an app runs, with its images, containers and loaded routes. Objects that stand as declared are left alone. An interrupted request continues under its own ID. An order with a lost reply goes out again where its supplier recognizes the name or token of the first one, and otherwise waits for `state repair`. Each zone with a tunnel route has its own tunnel and connector.

When `ingress` names another machine, one apply moves it. The new proxy starts with the certificates of the old one, takes the routes and then the public host names. The old proxy and the containers behind it keep serving until the lifetime of the replaced DNS records has passed. Each app waits for its own records, also when another part of the move fails. The old proxy then goes with its certificates. An environment whose last route is gone closes its proxy in the same apply.

Repeating `apply` continues with what is missing. Release tasks interrupted under an earlier definition finish before their new version runs. Undeclared apps, unused pools and open ports are removed by a run that observed every machine and placed every app. Containers that Docker reports healthy are not probed again.

`Outcome` holds the result of a run:
- `released` and `removed` name apps
- `withheld` names changes with what each waits for. An empty wait means that the run ended first
- `failures` hold the address each error belongs to

## [02]-[LOCAL_APPLY]

`Session::start` and `rollout::apply` on `Target::Local` build the same changes for this computer, `machine:local`, with the same records. A session also starts the apps. Its containers, except those that a local apply made, end with its last holder.

| [INDEX] | [ADDRESS]                           | [STARTS_AFTER]                                       | [LEFT_OUT]                      |
| :-----: | :---------------------------------- | :--------------------------------------------------- | :------------------------------ |
|  [01]   | `machine:local`                     | Nothing. Installs the engine that daemons need       | Same engine and timer           |
|  [02]   | `machine:local/daemons`             | Engine. Each daemon by itself                        | Units as declared               |
|  [03]   | `machine:local/runtime`             | Nothing. Starts the Mac guest or Docker              | Nothing here uses Docker        |
|  [04]   | `machine:local/services`            | Runtime. Each service and container by itself        | Nothing here uses Docker        |
|  [05]   | `instance`, databases and queues    | Own service, and services it exchanges messages with | Never, as it reads live state   |
|  [06]   | `machine:local/daemon:outbox-relay` | Databases that exchange messages                     | Local apply, no messages        |
|  [07]   | Image of an app                     | Runtime                                              | Local apply                     |
|  [08]   | Tasks and processes of an app       | Image, own databases, called processes, tasks        | Local apply, tasks already done |
|  [09]   | Release of an app, `machine:local`  | Processes of that app, then every app                | Nothing obsolete                |

`plan` shows these changes. The work of `machine:local` and its parts names each native object they create, replace, start or remove, and programs to install such as Lima. Its interruption follows from those objects, so starting a stopped Mac guest interrupts nothing. Databases and daemons are read as in a named environment. `plan` needs no running Docker, but cannot read databases without it.

Tasks are recorded with the digest of their image, their declaration, their settings and the identity of each database they use. They run again when one of these differs, or when the last run failed or was interrupted. A seed runs once in each database that local apply or a session created. When `up` is killed, the lease process records finished tasks before it removes the containers of the session.

`Session::outcome` holds `withheld` and `failures`. `Session::start` returns an error when nothing serves. `Session::hold` returns the failures once the session ends.
