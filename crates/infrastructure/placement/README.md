# [PLACEMENT]

`zirbana-placement` resolves a Zirbana definition to service instances, connections and machines. It places a whole environment or one app in it, and names what a change covers, needs and affects.

## [01]-[DEPLOY_ONE_APP]

State what changes and what you observed. `placed` reads the definition alone, so its result can tell you which machines to observe. Pass the document of a `Project`, whose rules `Document::compile` has checked.

```rust
use microlp::SolveOptions;
use nonempty_collections::nebts;
use zirbana::reference::{Address, Id, Kind};
use zirbana::{Document, Environment};
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::Evidence;
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;

fn deploy(document: &Document, environment: &Environment, app: &Id<{ Kind::App }>, evidence: Evidence) -> Result<Placement, PlanError> {
    let candidates = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    let change = Change { chosen: Some(nebts![Address::from(app)]), removed: false };
    let placement = candidates.schedule(document, environment, change, evidence).solve(SolveOptions::default())?;
    println!("{}", placement.selection);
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

`solve` can run on a blocking thread, because `Schedule` borrows nothing.

## [02]-[SELECTIONS]

Everything outside `Change::chosen` stays as it is, so the addresses you name decide how far a change goes.

| [INDEX] | [CHOSEN]                         | [CHANGE]                                                             |
| :-----: | :------------------------------- | :------------------------------------------------------------------- |
|  [01]   | App                              | Processes, tasks, routes, and resources and instances it alone holds |
|  [02]   | Process                          | Resize, restart or roll back that process. An absent app comes whole |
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

Whatever a change needs and `Evidence` does not list is created with it, under `Reason::Absent`.

- Absent shared instances start with the shares the change needs. Other apps on them stay out of the selection
- Absent named queues bring the receiver's database, and leave the receiver out
- Absent producers bring their whole app, because a process needs its tasks and resources first
- Stopped producers refuse the change while their app runs, because deploying that app would replace its version
- Storage proxies and each machine's outbox relay come with any share or instance they serve, and a removal keeps them while another one uses them
- Running PostgreSQL instances are included when an extension needs a library that `Evidence::installed` lacks. The restart affects their other apps
- Machines are included while `Evidence::allocating` names them, and required once they exist

Declared servers stay when an app is removed. Removal is refused with `PlacementConflict::Stranded` while anything outside the change uses a removed address, senders to a removed app's queue included. `resources::resolved` computes what one computer runs, and its `dependencies` answer the same questions through `Dependencies::select`.

## [03]-[ASSIGNMENT]

Workloads outside the change keep the machines `Evidence` finds them on. They hold their processors, memory, accelerators and ports, and a changed app must stay reachable from its callers.

- `Evidence::running` counts copies per machine, and `Evidence::present` lists what has no machine (databases, hosted instances)
- `Evidence::retained` names the machine that stores an instance's data
- Resources of an app with a running process count as present
- `Placement::refused` holds each chosen address without a place and its conflicts, or the limit of `SolveOptions` that ended the search
- `solve` places the others, and fails when none fits
- `PlacementConflict::Joint` names workloads that fit alone and not together. The shortages of the assignment that breaks the fewest limits follow it
- `Placement::choices` states where each workload runs, and what ruled every other machine out or made it worse
- Running copies are kept first. Copies then spread over failure domains and machines, and the cheapest machines win
- Prices decide nothing while one is unknown or in another currency
- `Schedule::eligibility` states for each machine how many copies of a workload fit, or what it lacks
- `Placement::termination` is set where the solver stopped before it proved the best assignment
- `catalog::service_memory` states what a service reserves. Object storage adds the amount of the proxy in front of it
- `Placement::service_memory` states the memory to configure a service with. PostgreSQL servers add an equal share of what is free
- PostgreSQL, SeaweedFS and Traefik that already run reserve at most what other running workloads leave
- `Placement::admit` compares a placement with newer evidence and returns its private paths
- `Placement::dependencies` orders app starts with `waves`
- `Placement::connections` lists the instances that each machine reaches on another machine
- `Limits::disk_bytes` is the space left to write, which excludes what neighbors store
- An amount left out of `Limits` was not read. It refuses the `cpus`, `memory` and `gpus` a definition states
- Log space and the memory of services are estimates of the engine, and an amount that was not read accepts them
- Processes, containers and services reserve what their rotated logs can take
- Ports that `Ingress` opens stay taken on its machine

## [04]-[SERVICES]

Instances with `serves` select requests from listed apps and stand-alone named queues. One instance without `serves` receives all remaining requests in its category. Other requests get their own instance. A `place` row that names an instance comes before one that names its category. Apps that share a bucket use one instance for it.

- Self-hosted instances use the pinned major version of their engine from `images.toml`
- Hosted placement passes an explicit `major` to the provider
- `postgres` chooses the image and server parameters for the extensions its databases request, through `zirbana_postgres::installation`
- `shared_preload_libraries` and `output_plugin_libraries` settings list plain names, and extensions add their own
- AWS bucket name reservations apply to the Amazon S3 global namespace
- `connection::Bindings` resolves each app request to its connection values
- `Bindings::authorities` lists the certificate files that the URLs of managed databases name
