# [PLACEMENT]

`zirbana-placement` decides which machine runs each part of a backend and says why no other machine does. It takes a Zirbana definition and what you observed on the machines. It contacts no machine and changes nothing.

```rust
use std::error::Error;
use std::fs;

use microlp::SolveOptions;
use nonempty_collections::nebts;
use zirbana::names::Name;
use zirbana::project::Project;
use zirbana::reference::Address;
use zirbana_placement::PlanError;
use zirbana_placement::placement::placed;
use zirbana_placement::scheduling::{Evidence, Limits};
use zirbana_placement::selection::Change;
use zirbana_placement::services::NativeNames;

fn main() -> Result<(), Box<dyn Error>> {
    let project = Project::from_json(&fs::read("shop.json")?)?;
    let document = project.document();
    let production = document.environment(&Name::try_new("production")?).ok_or("no environment has this name")?;

    let limits = |mebibytes: u64| Limits { available: true, cpus: Some(4), memory_bytes: Some(mebibytes << 20), disk_bytes: Some(40 << 30), ..Limits::default() };
    let machines = [(Name::try_new("web")?, limits(8192)), (Name::try_new("edge")?, limits(460))].into();
    let evidence = Evidence { machines, ..Evidence::default() };

    let candidates = placed(document, production, &NativeNames::default()).map_err(PlanError::Refused)?;
    let change = Change { chosen: Some(nebts!["app:shop".parse::<Address>()?]), removed: false };
    let placement = candidates.schedule(document, production, change, evidence).solve(SolveOptions::default())?;

    print!("{}", placement.selection);
    placement.choices.iter().for_each(|(workload, choice)| print!("{workload} {choice}"));
    Ok(())
}
```

`zirbana config` prints the document that `shop.json` holds. In this one, the app `shop` has a process `web` and a database on the server `main`, and `production` has the machines `web` and `edge`. The program first prints what the change includes, then where each workload runs:

```text
included app:shop: chosen
included app:shop/process:web: app:shop runs app:shop/process:web
included app:shop/database:db: app:shop needs app:shop/database:db
required machine:web: app:shop/process:web runs on machine:web, instance:main runs on machine:web
included instance:main: app:shop/database:db needs instance:main
app:shop/process:web on machine:web (1)
  not machine:edge: no open path joins app:shop/process:web on edge and instance:main
instance:main on machine:web (1)
  not machine:edge: edge is short of memory: 512.0 MiB (536870912 bytes) needed (instance:main 512.0 MiB), 0 B (0 bytes) held by its other workloads, 460.0 MiB (482344960 bytes) observed
```

`placement.processes`, `placement.resources` and `placement.routes` hold the same result as values to act on. The package needs a nightly Rust toolchain.

## [01]-[EVIDENCE]

`Evidence` states what runs already. What you leave out counts as absent, so its memory and ports count as free, and the result can create a second, empty server beside one that holds data.

| [INDEX] | [FIELD]                          | [STATES]                                  | [LEFT_OUT]                                     |
| :-----: | :------------------------------- | :---------------------------------------- | :--------------------------------------------- |
|  [01]   | `machines`                       | Hardware, price, failure domain           | Machine gets no workload                       |
|  [02]   | `running`                        | Copies of each workload on each machine   | Workload is new                                |
|  [03]   | `present`                        | Databases, buckets and hosted servers     | They are new, unless a process of the app runs |
|  [04]   | `retained`                       | Machine that stores the data of a server  | Server can go to any machine                   |
|  [05]   | `compute`                        | Limits of a running container             | What the definition states counts              |
|  [06]   | `servers`                        | Category and engine of a running server   | Server outside the definition holds no memory  |
|  [07]   | `messages`                       | Queues and streams each database holds    | They are as the definition states them         |
|  [08]   | `installed`                      | PostgreSQL extensions of a running server | No restart is predicted                        |
|  [09]   | `addresses`, `overlay_addresses` | Private addresses of each machine         | Servers serve their own machine alone          |
|  [10]   | `allocating`, `quotas`           | Machines to order, limits and orders      | Machine exists, order has no limit             |
|  [11]   | `reviewed`                       | Machines and copies of an earlier review  | Every allowed machine is considered            |

`placed` lists the machines that the definition allows for each workload, so you know which ones to observe. Leave an amount of `Limits` at `None` when you could not read it. Workloads that need a stated amount are then refused there.

Use `Limits::available` to mark a machine suitable for consideration. An absent entry means its availability is unknown. Deployment can estimate placement and price for an offering, and requires launch settings or an existing server ID to act on it.

Use `Limits::incompatible` for restrictions specific to a machine. An app address excludes its processes. A resource address excludes its self-hosted server or the programs that need its hosted supplier. An instance address applies to every share.

Saved assignments must still meet current replica counts, machine restrictions and disk attachments. Admission uses the solved assignments even when new evidence includes a different review.

What other projects and programs hold on a machine goes into `Limits`: `reserved_bytes` is taken off `memory_bytes`, and `listeners` are the TCP sockets they listen on. Leave out the sockets and memory of your own workloads, or a running one is refused beside itself.

Pass the names that servers and databases already have as `NativeNames`. The library derives missing names from addresses, so a renamed app would get a new, empty server while its data stays on the old one.

## [02]-[CHANGES]

`Change::chosen` names what you want to change, and `None` covers the whole environment. An app brings its processes, tasks and routes, and the resources no other app uses. What it needs and `Evidence` does not list becomes part of the change as well.

With `removed`, an app loses its processes, tasks, routes and caches and keeps its stored data. A database you name beside the app loses its data as well.

When a queue changes its database, each sender outside the change has to stay on the machine of the new one. `PlacementConflict::Parted` names queue, sender, old and new database.

Read `Placement::selection` before you act. It gives each address one role, with the reasons:
- `Included` is created, changed or removed
- `Required` has to be there and stays as it is
- `Affected` stays as well, but uses something that changes, such as another app on a server that restarts

## [03]-[RESULTS]

Chosen workloads get a machine by the [rules of placement](../../../docs/design/machines.md#06-placement). All others stay where they are.

| [INDEX] | [RESULT]                         | [MEANING]                                                              |
| :-----: | :------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `Placement::refused` has entries | Chosen addresses that got no machine, with reasons. Others are placed  |
|  [02]   | `PlanError::Conflicts`           | Nothing fits. `Joint` names workloads that fit alone and not together  |
|  [03]   | `PlanError::Refused`             | Definition cannot be placed, whatever the machines have                |
|  [04]   | `Placement::termination` is set  | Limit ended the search. Placement is valid, and a better one can exist |
|  [05]   | `PlanError::Interrupted`         | Limit ended the search before every workload had a machine             |

- Set `SolveOptions::time_limit`, as the search blocks its thread and has no limit of its own
- Releases count one set of copies, although old and new ones run side by side. Leave memory free for the second set
- Prices decide only among machines on which nothing else runs, and only when all of them have one in the same currency
- Bucket servers share one proxy reservation per machine. PostgreSQL divides spare memory after reservations for other programs
- `Limits::failure_domain` spreads copies over zones or regions. Machines without one count as no further domain

## [04]-[BEFORE_YOU_ACT]

Machines change between observing and acting. Read them again and call `Placement::admit` with the new `Evidence`. If it returns an error, a workload no longer fits or cannot reach what it uses, so solve again.

- `solve` trusts that a machine in `allocating` gets its private address. Call `admit` once that machine runs, as it accepts only addresses you found
- Start each server with the memory that `Placement::service_memory` returns, or the machine can run out of it

## [05]-[CONNECTIONS]

Each request of an app for a database, cache or bucket gets a server of its own, unless a declared `instance` or a hosted service takes it. `connection::Bindings` finds the server behind each request. `Bindings::connect` returns the environment variables of an app, once you pass ports, endpoints and passwords.

`Bindings::field` resolves one field for a process, container or daemon. Select `Access` for the network of that program and pass the servers it uses to `Access::authorities` for their certificates. `Placement::connections` lists the private links that carry these requests between machines.

Engines that no deployment can run, as Zitadel for `identity()`, are `Hosting::Unserved`. They get no machine, memory or port, and nothing that needs them is refused, so hold back the apps that use them.

Self-hosted servers run the images pinned in [`images.toml`](images.toml). `Instance::postgres_installation` collects the requested extensions. `postgres::image` picks its image, and `Installation::parameters` derives the required settings.

Set `memory`, `cpus`, `volume` and `settings` on the instance. A declared volume places all its users on one machine. CPU limits start at `0.01` and accept thousandths. Use PostgreSQL parameter names, Redis and Valkey option names without `--`, SeaweedFS `mini` flags without `-`, or RustFS environment variable names beginning with `RUSTFS_`. Redis and Valkey receive booleans as `yes` or `no`. The pinned engine determines which native options apply. The deployment owns credentials, ports and data paths.

For a definition that runs on one computer, `resources::resolved` returns the servers, containers and daemons, and `resources::runs` the processes. Neither takes evidence.
