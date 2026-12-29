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
|  [05]   | `compute`                        | Limits per workload and machine           | Declared limits and service defaults count     |
|  [06]   | `servers`                        | Category and engine of a running server   | Server outside the definition holds no memory  |
|  [07]   | `messages`                       | Queues and streams each database holds    | They are as the definition states them         |
|  [08]   | `installed`                      | PostgreSQL extensions of a running server | No restart is predicted                        |
|  [09]   | `addresses`, `overlay_addresses` | Private addresses of each machine         | Servers serve their own machine alone          |
|  [10]   | `allocating`, `quotas`           | Machines to order, limits and orders      | Machine exists, order has no limit             |
|  [11]   | `reviewed`                       | Machines and copies of an earlier review  | Every allowed machine is considered            |
|  [12]   | `released`                       | Machines of the release under repair      | Every allowed machine is considered            |

`placed` lists the machines that the definition allows for each workload, so you know which ones to observe. Leave an amount of `Limits` at `None` when you could not read it. Workloads that need a stated amount are then refused there.

Both `reviewed` and `released` fix where a workload runs. If one workload of a review cannot stay, the solver refuses all of them. In a release under repair it refuses that app or service alone.

Use `Limits::available` to mark a machine suitable for consideration. An absent entry means its availability is unknown. Deployment can estimate placement and price for an offering, and requires launch settings or an existing server ID to act on it.

Use `Limits::incompatible` for restrictions specific to a machine. An app address excludes its processes. A resource address excludes its self-hosted server or the programs that need its hosted supplier. An instance address applies to every share.

Saved assignments must still meet current replica counts, machine restrictions and disk attachments. Admission uses the solved assignments even when new evidence includes a different review.

Index `compute` by workload address and then machine name, like `running`. When copies on one machine have different limits, combine them with `Compute::reserve` to take the largest value of each resource. Placement charges that amount per copy on that machine, subject to the declared limits and service defaults.

Count each active task in `running` under its process or container address on the machine where it started. One active invocation on the assigned machine uses the task's reservation. Overlapping invocations and those still running on other machines keep their own reservations.

In `Limits`, put other projects' full memory commitments in `reserved_bytes` and outside use beyond those commitments in `unreserved_bytes`. Admission subtracts both from `memory_bytes`. Give `listeners` the TCP sockets those programs use. Exclude the memory and sockets of your own workloads so each counts once.

Pass the names that servers and databases already have as `NativeNames`. The library derives missing names from addresses, so a renamed app would get a new, empty server while its data stays on the old one.

## [02]-[CHANGES]

`Change::chosen` names what you want to change, and `None` covers the whole environment. An app brings its processes, tasks and routes, and the resources no other app uses. What it needs and `Evidence` does not list becomes part of the change as well.

With `removed`, an app loses its processes, tasks, routes and caches and keeps its stored data. A database you name beside the app loses its data as well.

When a queue changes its database, each sender outside the change has to stay on the machine of the new one. `PlacementConflict::Parted` names queue, sender, old and new database.

`Placement::dependencies` holds a `Link` for each use, and its `Relation` says what follows from it:

| [INDEX] | [RELATION]   | [EXAMPLE]                                    | [WAITS] | [KEEPS] | [PRIVATE_PATH] |
| :-----: | :----------- | :------------------------------------------- | :-----: | :-----: | :------------: |
|  [01]   | `Needs`      | App and its database, process and its volume |   Yes   |   Yes   |      Yes       |
|  [02]   | `Uses`       | Login of another request, called process     |   Yes   |   Yes   |      Yes       |
|  [03]   | `Calls`      | `host`, `port` or `url` of a program         |   No    |   Yes   |      Yes       |
|  [04]   | `References` | `publicUrl` of a program, `url` of a route   |   No    |   Yes   |       No       |
|  [05]   | `Follows`    | `after`, and release tasks before a process  |   Yes   |   No    |       No       |
|  [06]   | `Configures` | Bucket server and the proxy in front of it   |   No    |   Yes   |       No       |
|  [07]   | `Serves`     | Process and the route that leads to it       |   No    |   No    |       No       |

- `Dependencies::awaited` returns what must be ready before a program starts, and `references` what it names without waiting
- `Dependencies::consumers` answers who still needs an object. Pass it the uses you recorded, so a running app that left the definition counts
- `Consumers::of` returns the direct consumers of an object, and `reached` everything behind them
- `Dependencies::readers` returns the owner and each reader of a database or bucket. Each `existing` request is a reader, also before it is deployed

Readers can write data without owning it. Use these pairs to pause consumers during recovery.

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
- Capacities count to the byte. `microlp` calculates in floating point, so the solver splits a limit it cannot represent exactly into smaller ones
- Releases count one set of copies, although old and new ones run side by side. Leave memory free for the second set
- Prices decide only among machines on which nothing else runs, and only when all of them have one in the same currency
- Bucket servers share one proxy reservation per machine. PostgreSQL divides spare memory after reservations for other programs
- `Limits::failure_domain` spreads copies over zones or regions. Machines without one count as no further domain

## [04]-[BEFORE_YOU_ACT]

Machines change between observing and acting. Read them again and call `Placement::admit` with the new `Evidence`. If `Admission::result` is an error, a workload no longer fits or cannot reach what it uses, so solve again. Otherwise use `Admission::paths` for routing and `Admission::memory` for each server's budget by instance address.

- Include running copies, retained volumes and container limits for workloads outside the change
- Include restarted servers in `running` even when `retained` holds their volumes
- For a server removed from the definition, give `servers` its category and engine so admission can reserve its default memory
- On available machines, `admit` uses current limits
- Omitting an unchanged process or standalone container from `running` releases its reservation
- Give each required volume, instance, daemon or continuous standalone container a single location
- For machines in `allocating` absent from `addresses`, `solve` can use declared subnets. Call `admit` once the machines run
- `admit` uses observed addresses and skips destinations whose address the source machine also holds
- Choosing only a route requires a running backend and an available ingress machine that can reach every running copy
- Pass `Limits::service_capacity()` to `Placement::service_memory` for an estimate
- PostgreSQL's share accounts for workload reservations and other projects' memory commitments
- Unreserved memory use can prevent placement without changing PostgreSQL settings

## [05]-[CONNECTIONS]

Each request of an app for a database, cache or bucket gets a server of its own, unless a declared `instance` or a hosted service takes it. `connection::Bindings` finds the server behind each request. `Bindings::connect` returns the environment variables of an app from what you know of the servers, one `Serving` each. A server you run is described by its published ports, a hosted one by its `Endpoint`.

- `Bindings::field` resolves one field for a process, container or daemon. `None` is a field without a value, such as an unused certificate path
- `Bindings::get` answers `Binding::Endpoint` or `Binding::Granted` for a request that an environment binds to a server elsewhere. It gets no server and no variables from here
- `PlanError::Unissued` names the server and what it has yet to issue, its endpoint or a login. What a name decides resolves before that
- `Access` says which network the program is in, and `Access::authorities` returns the certificates it needs, by path
- `connection::outputs` returns the fields you name of one endpoint for a login, without a definition
- `Placement::connections` lists the private links that carry these requests between machines

`ServiceBinding::credential_owner` and `credential_name` identify the login to rotate. A direct queue sender has its own login on the receiving database. A sender using an outbox keeps the login of its publishing database.

Engines that no deployment can run, as Zitadel for `identity()`, are `Hosting::Unserved`. They get no machine, memory or port, and nothing that needs them is refused, so hold back the apps that use them.

Self-hosted servers run the images pinned in [`images.toml`](images.toml). `Instance::postgres_installation` collects the requested extensions. `postgres::image` picks its image, and `Installation::parameters` derives the required settings.

Set `memory`, `cpus`, `volume` and `settings` on the instance. A declared volume places all its users on one machine. CPU limits start at `0.01` and accept thousandths. Use PostgreSQL parameter names, Redis and Valkey option names without `--`, SeaweedFS `mini` flags without `-`, or RustFS environment variable names beginning with `RUSTFS_`. Redis and Valkey receive booleans as `yes` or `no`. The pinned engine determines which native options apply. The deployment owns credentials, ports and data paths.

### [05.1]-[OTHER_ENVIRONMENTS]

Two environments know each other's machines by what each reports as a `reach::Host`: its SSH host key and its private interfaces. `Host::reached` returns the `Endpoint`s of a service that a program on the other machine can use.

- `Host::links` pairs the private interfaces that reach each other, by the native ID of their network, a declared peering, or ranges that contain both addresses
- `Path` says who can use an endpoint: programs of the same host, containers on a shared bridge, or sources a firewall accepts
- `Gap::Closed` means a path exists that the service has not opened yet. `Gap::Apart` means none exists

## [06]-[ONE_COMPUTER]

`Intent::local` returns what a definition runs on a development computer: servers, containers, daemons, processes and their dependencies. It takes no evidence. `Intent::select` reduces it to what some targets need, and leaves the whole as it is.

```rust
use std::collections::BTreeSet;
use std::error::Error;
use std::fs;

use zirbana::project::Project;
use zirbana_placement::PlanError;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Os;
use zirbana_placement::selection::Target;
use zirbana_placement::services::NativeNames;

fn main() -> Result<(), Box<dyn Error>> {
    let project = Project::from_json(&fs::read("shop.json")?)?;
    let whole = Intent::local(project.document(), Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?;
    let selected = whole.select(&BTreeSet::from([Target::Component("app:shop/process:web".parse()?)]))?;

    selected.processes.iter().for_each(|run| println!("{}", run.process));
    selected.resources.instances.iter().for_each(|instance| println!("{}", instance.name));
    Ok(())
}
```

- `Target::Component` starts an app, a process, a container, a daemon or a resource
- One process brings the servers and called processes of its app, with the release tasks and seeds before it
- `Target::Command` is a program you start yourself, beside an app or in place of one of its processes. It brings servers and volumes alone
- Servers come with all their databases, so their startup settings stay the same. `selected.dependencies.declares` tells which ones are used
- `after` orders what is selected and brings nothing
