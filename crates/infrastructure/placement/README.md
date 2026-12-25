# [PLACEMENT]

`zirbana-placement` decides which machine runs each part of a backend. It reads a Zirbana definition and what you observed, and touches no machine itself.

- Place an environment, or one app in it, and read why each machine was chosen
- See what a change creates, needs and disturbs before you make it
- Resolve the containers, daemons and services of one computer
- Give each app the addresses and credentials of the services it asked for
- Find the private paths between machines

## [01]-[DEPLOY_ONE_APP]

Pass a document that `Document::compile` accepted. `placed` lists the machines each workload may use, so you know which ones to observe. `Evidence` then holds what you found there.

```rust
use microlp::SolveOptions;
use nonempty_collections::nebts;
use zirbana::reference::{Address, Id, Kind};
use zirbana::{Document, Environment};
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Evidence, Limits};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;

fn place(document: &Document, environment: &Environment, app: &Id<{ Kind::App }>) -> Result<Placement, PlanError> {
    let limits = Limits { available: true, cpus: Some(8), memory_bytes: Some(16 << 30), disk_bytes: Some(80 << 30), ..Limits::default() };
    let machines = environment.machines.iter().map(|machine| (machine.id.name().clone(), limits.clone())).collect();
    let evidence = Evidence { machines, ..Evidence::default() };

    let candidates = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    let change = Change { chosen: Some(nebts![Address::from(app)]), removed: false };
    let placement = candidates.schedule(document, environment, change, evidence).solve(SolveOptions::default())?;
    print!("{}", placement.selection);
    Ok(placement)
}
```

Printed for `app:shop`, whose database shares the server `main` with other apps, before any of them ran:

```text
included app:shop: chosen
included app:shop/process:web: app:shop runs app:shop/process:web
included app:shop/database:db: app:shop needs app:shop/database:db
required machine:web: app:shop/process:web runs on machine:web, instance:main runs on machine:web
included instance:main: absent, app:shop/database:db needs instance:main
```

- `placement.processes`, `placement.resources` and `placement.routes` hold what runs and where
- `solve` can run on a blocking thread, because `Schedule` borrows nothing
- `Placement::admit` checks the result against newer evidence before you act on it, and returns the private paths found then

## [02]-[SELECTIONS]

Everything outside `Change::chosen` stays as it is, so the addresses you name decide how far a change goes.

| [INDEX] | [CHOSEN]                         | [CHANGE]                                                             |
| :-----: | :------------------------------- | :------------------------------------------------------------------- |
|  [01]   | App                              | Processes, tasks, routes, and resources and instances it alone holds |
|  [02]   | Process                          | That process. An app that does not run yet comes whole               |
|  [03]   | Container, daemon, instance      | That workload                                                        |
|  [04]   | `None`                           | Whole environment                                                    |
|  [05]   | App with `removed`               | Processes, tasks, routes and caches. Stored data stays               |
|  [06]   | App and database, with `removed` | Data as well                                                         |

`Placement::selection` gives each address one role and the reasons for it.

| [INDEX] | [ROLE]     | [MEANING]                                                                |
| :-----: | :--------- | :----------------------------------------------------------------------- |
|  [01]   | `Included` | Change creates, alters or removes it                                     |
|  [02]   | `Required` | Must be present, and stays as it is                                      |
|  [03]   | `Affected` | Outside the change, and uses something the change or its server includes |

What a change needs and `Evidence` does not list is created with it, under `Reason::Absent`.

- Absent shared instances start with the shares the change needs. Their other apps stay out of the selection
- Absent named queues bring the receiver's database, and leave the receiver out
- Absent apps that the change calls come whole, because a process needs its app's tasks and resources first
- Called processes that stopped while their app runs refuse the change, because deploying that app would replace its version
- Storage proxies and outbox relays come with the shares they serve. A removal keeps one that something else still uses
- Running PostgreSQL servers are included when an extension needs a library that `Evidence::installed` lacks. The restart affects their other apps
- Machines are included while `Evidence::allocating` names them, and required once they exist
- Declared servers stay when their last app is removed
- Removals fail with `PlacementConflict::Stranded` while something outside the change uses a removed address, such as a sender to its queue

## [03]-[ASSIGNMENT]

Workloads outside the change keep the machines `Evidence` finds them on. They hold their ports, and the larger of what their containers may take and what the definition states.

- `Evidence::running` counts copies per machine. `Evidence::present` lists what has no machine, such as databases and hosted instances
- `Evidence::retained` names the machine that stores an instance's data, and the instance stays there
- Resources of an app with a running process count as present
- `Limits::disk_bytes` is the space left to write, without what is stored already
- New copies of processes, containers and services reserve the disk their rotated logs can take. For running ones `disk_bytes` already excludes what they wrote
- A release counts one set of copies, although old and new ones run side by side until the new ones are ready
- `catalog::service_memory` states what a service reserves. Object storage adds the amount of the proxy in front of it
- `Placement::service_memory` states the memory to configure a service with. PostgreSQL servers add an equal share of what is free
- PostgreSQL, SeaweedFS and Traefik that already run reserve at most what other running workloads leave
- An amount left out of `Limits` was not read. It refuses the `cpus`, `memory` and `gpus` a definition states
- Log space and the memory of services are estimates of the engine, and an amount that was not read accepts them
- An amount left out of `Limits` was not read. It refuses the `cpus`, `memory` and `gpus` a definition states
- Log space and the memory of services are estimates of the engine, and an amount that was not read accepts them
- `Ingress::machine` keeps port 80 for public routes, and port 443 when `Ingress::certificates` is stated
- Changed apps have to reach what they call, and stay reachable for their callers
- Servers that pass messages between their databases need one machine, because an outbox relay reaches only the databases beside it

Running copies are kept first. Copies then spread over failure domains and machines, and the cheapest machines win. A machine without `Limits::failure_domain` counts as none. Prices decide only where the change can choose among machines without neighbors, and nothing while one of those has no price or another currency.

- `Placement::choices` states where each workload runs, and why it runs on no other machine
- `Placement::refused` holds each chosen address that got no machine, with the reasons. `solve` places the others, and fails when none fits
- `PlacementConflict::Joint` names workloads that fit alone and not together, followed by what they are short of
- `Placement::termination` is set when a limit of `SolveOptions` ended the search before the best answer was proved
- `Schedule::eligibility` states how many copies of a workload fit on each machine, or what the machine lacks
- `Dependencies::waves` on `Placement::dependencies` orders the apps, each after those it calls
- `Placement::connections` lists the instances each machine reaches on another machine

## [04]-[SERVICES]

Instances with `serves` take the requests of the apps and named queues they list. One without `serves` takes the rest of its category. Any other request gets an instance of its own, and apps that share a bucket use one.

- `place` rows that name an instance come before those that name its category
- Self-hosted instances run the engine versions of `images.toml`. A declared `major` has to match them
- `InstancePlacement::major` hands a declared `major` to the provider of a hosted instance
- `postgres::image` and `postgres::parameters` choose the image and server settings for the extensions that `Instance::postgres_installation` returns
- `NativeNames` holds the names that servers and databases already have. Pass them, and a renamed declaration keeps its data
- `connection::Bindings` finds the instance or process behind each request. `Bindings::connect` turns all of an app's requests into its variables
- `Bindings::authorities` lists the certificate files that the URLs of managed databases name

## [05]-[THIS_COMPUTER]

`resolved` answers without evidence, because everything runs in one place. It refuses what the service manager cannot do, and a port that more than one process states.

```rust
use nonempty_collections::NEVec;
use zirbana::Document;
use zirbana::errors::Refusal;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;

fn list(document: &Document) -> Result<(), NEVec<Refusal>> {
    let resources = resolved(document, Os::Linux, &NativeNames::default())?;
    resources.instances.iter().for_each(|instance| println!("{} runs {}", instance.name(), instance.placed));
    resources.daemons.iter().for_each(|daemon| println!("{} is kept: {}", daemon.id, daemon.keep));
    Ok(())
}
```

- `runs` lists the processes of all apps with their port, readiness probe and restart policy. `Run::command` gives the command
- `Resources::dependencies` answers what an app needs here, and `Dependencies::select` what a change of it touches
