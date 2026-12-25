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

Empty `Evidence` means that nothing runs yet. List what does. Otherwise its memory and ports count as free, and a change to one app creates the servers it shares once more.

| [INDEX] | [FIELD]                                   | [STATES]                                  | [LEFT_OUT]                                     |
| :-----: | :---------------------------------------- | :---------------------------------------- | :--------------------------------------------- |
|  [01]   | `machines`                                | Hardware, price, failure domain           | Machine gets no workload                       |
|  [02]   | `running`                                 | Copies of each workload on each machine   | Workload is new                                |
|  [03]   | `present`                                 | Databases, buckets and hosted servers     | They are new, unless a process of the app runs |
|  [04]   | `retained`                                | Machine that stores the data of a server  | Server can go to any machine                   |
|  [05]   | `compute`                                 | Limits of a running container             | What the definition states counts              |
|  [06]   | `servers`                                 | Category and engine of a running server   | Server outside the definition holds no memory  |
|  [07]   | `messages`                                | Queues and streams each database holds    | They are as the definition states them         |
|  [08]   | `installed`                               | PostgreSQL extensions of a running server | No restart is predicted                        |
|  [09]   | `addresses`, `overlay_addresses`          | Private addresses of each machine         | Servers serve their own machine alone          |
|  [10]   | `allocating`, `quotas`                    | Machines to order, limits of the account  | Machine exists, order has no limit             |

`placed` lists the machines that `place` allows for each workload, so you know which ones to observe.

Leave an amount of `Limits` at `None` when you could not read it. Workloads that state a value for that amount, as in `memory: '2GiB'`, are then refused there.

- Running workloads hold the larger of `compute` and what the definition states
- `Limits::disk_bytes` is the space left to write. New copies reserve room for their logs there, running ones have written theirs
- Releases count one set of copies, although old and new ones run side by side. Leave memory free for the second set

## [02]-[CHANGES]

`Change::chosen` decides how far a change goes, and everything outside it stays where it is.

| [INDEX] | [CHOSEN]                    | [CHANGE_COVERS]                                                      |
| :-----: | :-------------------------- | :------------------------------------------------------------------- |
|  [01]   | App                         | Its processes, tasks and routes, and the resources no other app uses |
|  [02]   | Process                     | That process, or its whole app if the app does not run yet           |
|  [03]   | Container, daemon, instance | That workload                                                        |
|  [04]   | `None`                      | Whole environment                                                    |
|  [05]   | App, `removed`              | Its processes, tasks, routes and caches, and no stored data          |
|  [06]   | App and database, `removed` | Data of that database as well                                        |

`Placement::selection` gives each address one role, with the reasons:
- `Included` is created, changed or removed
- `Required` has to be there and stays as it is
- `Affected` lies outside the change and uses something that the change touches, such as another app on a server that restarts

What the change needs and `Evidence` does not list becomes part of the change. An app that is called and does not run yet therefore comes whole. A new shared server gets only the databases the change needs, and other apps of that server wait for their own change. A named queue brings the database of its receiver, but not the receiver.

- New extensions can need a library that a running PostgreSQL server did not load. That server is then included, and its other apps are affected
- Declared servers stay when their last app is removed
- Removals are refused while something outside the change uses what would go, such as a sender to the queue
- Deployments are refused when a called process stopped while its app runs, as starting it means deploying that app too

`Dependencies::select` answers the same question without choosing machines. `Placement::dependencies` has it, and `Dependencies::waves` orders the apps so that each comes after those it calls.

## [03]-[CHOICES]

[Machines](../../../docs/design/machines.md#06-placement) lists the rules that rank machines. `Placement::choices` states the outcome for each workload: the machines with their copies, and for each other machine the reason, such as a shortage, a missing path, fewer copies kept running or a higher price.

Copies spread over the machines whose `Limits::failure_domain` you state, and one without it adds no domain. Prices decide only among machines on which nothing else runs, and not at all while one of these has no price or another currency.

`solve` places the whole change or explains what is in the way:

| [INDEX] | [RESULT]                         | [MEANING]                                                              |
| :-----: | :------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `Placement::refused` has entries | Chosen addresses that got no machine, with reasons. Others are placed  |
|  [02]   | `PlanError::Conflicts`           | Nothing fits. `Joint` names workloads that fit alone and not together  |
|  [03]   | `PlanError::Refused`             | Definition cannot be placed, whatever the machines have                |
|  [04]   | `Placement::termination` is set  | Limit ended the search. Placement is valid, and a better one can exist |
|  [05]   | `PlanError::Interrupted`         | Limit ended the search before every workload had a machine             |

Set `SolveOptions::time_limit` when a person waits, as the search has no limit of its own. `Schedule` borrows nothing, so `solve` can run on a blocking thread. `Schedule::eligibility` tells how many copies of one workload fit on each machine.

Some workloads have to share a machine. A process runs only where each process it calls has a copy, and a seed task beside its database. Servers that pass messages between their databases stay together, because the relay reaches only its own machine. To a server on another machine, a process needs a private path. A change is refused when it brings such a need between two workloads that already run apart.

## [04]-[BEFORE_YOU_ACT]

Machines change between observing and acting. Read them again and call `Placement::admit` with the new `Evidence`. It returns the private paths that exist now, and an error if a workload no longer fits or cannot reach what it uses. Solve again in that case.

`admit` is also stricter about networks. `solve` trusts that a machine in `allocating` gets an address in its declared subnet. `admit` accepts only addresses that were found, so call it once such a machine runs.

Configure each server with the memory that `Placement::service_memory` returns. PostgreSQL servers get an equal share of the machine's free memory on top of what they reserve.

## [05]-[SERVICES]

Each request of an app gets a server of its own, unless a declared `instance` or a hosted service takes it. `Placement::resources` holds the servers with the databases, buckets and key prefixes on them.

Pass the names that servers and databases already have as `NativeNames`. The library derives names from addresses, so without them an app that was renamed gets a new, empty server while its data stays on the old one.

`connection::Bindings` finds the server or process behind each request. `Bindings::connect` turns the requests of an app into its environment variables, once you pass the published ports or endpoint of each server and its passwords. `Bindings::authorities` returns the certificate files that the URLs of managed databases refer to.

Self-hosted servers run the images pinned in [`images.toml`](images.toml). A definition that states another `major` for one of them is refused. So is a database name with `/`, `?`, `#` or a line break, as clients read such a connection URL in different ways. The name `pgbouncer` is refused too, because the pooler opens its console under it. `postgres::image` and `postgres::parameters` give the image and settings for the extensions its databases request.

## [06]-[THIS_COMPUTER]

`resources::resolved` returns the servers, containers and daemons that a definition needs on one computer. It takes no evidence, as everything runs in one place, and `resources::runs` lists the processes. It refuses a port that more than one process states, and settings of a daemon that `launchd` or `systemd` [cannot honor](../../../docs/design/processes.md#05-host_supervisors).
