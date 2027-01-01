# [PLACEMENT]

`zirbana-placement` decides which machine runs each part of a backend and says why no other machine does. It takes a Zirbana definition and what you observed on the machines. It contacts no machine and changes nothing.

```rust
use std::error::Error;
use std::fs;

use nonempty_collections::nebts;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::reference::{Address, Id};
use zirbana::{Document, View};
use zirbana_placement::PlanError;
use zirbana_placement::inventory::{Availability, Evidence, Limits};
use zirbana_placement::placement::Intent;
use zirbana_placement::scheduling::SearchLimits;
use zirbana_placement::services::NativeNames;

fn main() -> Result<(), Box<dyn Error>> {
    let document = Document::decode(&fs::read("shop.json")?)?.compile()?;
    let production = document.environments.find(&"production".parse::<Name>()?).ok_or("no environment has this name")?;

    let limits = |mebibytes: u64| Limits { availability: Availability::Active, cpus: Some(4), memory_bytes: Some(mebibytes << 20), disk_bytes: Some(40 << 30), ..Limits::default() };
    let machines = [(Id::parse_name("web")?, limits(8192)), (Id::parse_name("edge")?, limits(460))].into();
    let evidence = Evidence { machines, ..Evidence::default() };

    let view = View::new(&document, production);
    let intent = Intent::named(&view, &NativeNames::default()).map_err(PlanError::Refused)?;
    let chosen = nebts!["app:shop".parse::<Address>()?];
    let placement = intent.schedule(&view, Some(chosen), evidence).solve(SearchLimits::default())?;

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
  not machine:edge: edge has no open path between app:shop/process:web and instance:main
instance:main on machine:web (1)
  not machine:edge: edge is short of memory: 512.0 MiB (536870912 bytes) needed (instance:main 512.0 MiB), 0 B (0 bytes) held by its other workloads, 460.0 MiB (482344960 bytes) observed
```

`placement.processes`, `placement.resources` and `placement.routes` hold the same result as values to act on. `Run::on` is an `Assignment`, the copies on each machine or cluster. For a continuous process without data on a machine, it lists every machine the process may use, with zero where no copy is. The package needs a nightly Rust toolchain.

`Intent` has the same workloads at each stage, and its parameter says what is known of their places: nothing on one computer (`Intent<()>`), the machines and clusters they may use (`Intent<Candidates>`) or those they got (`Intent<Assignment>`). A `Placement` is the last one with the reasons for it, so these questions have one answer before and after solving:
- `on` returns the copies of a process, container, daemon, server, volume or whole app by machine and cluster
- `places` goes through all of them
- `run`, `container`, `daemon` and `instance` find a declaration by its address
- `deferred` returns the programs that run on a schedule or on request

## [01]-[EVIDENCE]

`Evidence` states what you know before a change. What you leave out counts as absent, so its memory and ports count as free, and the result can create a second, empty server beside one that holds data.

| [INDEX] | [FIELD]     | [STATES]                                  | [LEFT_OUT]                                     |
| :-----: | :---------- | :---------------------------------------- | :--------------------------------------------- |
|  [01]   | `machines`  | Hardware, price, failure domain           | Machine gets no workload                       |
|  [02]   | `hosts`     | Addresses and networks of each host       | Workloads reach their own machine alone        |
|  [03]   | `workloads` | One `Workload` by address                 | They are new, unless a process of the app runs |
|  [04]   | `quotas`    | Limits of an account and what orders take | Orders have no limit                           |

Each `Workload` is a process, container, daemon, server, volume, database, queue or bucket. State what you know of it:

| [INDEX] | [FIELD]       | [STATES]                                     | [LEFT_OUT]                                    |
| :-----: | :------------ | :------------------------------------------- | :-------------------------------------------- |
|  [01]   | `running`     | Copies on each machine or cluster            | It does not run                               |
|  [02]   | `compute`     | Limits of its copies on each machine         | Declared limits and service defaults count    |
|  [03]   | `stored`      | Machines with the data of a server or volume | It can go to any machine                      |
|  [04]   | `desired`     | Wanted copies of a process with a range      | Range starts at its fewest copies             |
|  [05]   | `assigned`    | Places that are decided                      | Every allowed machine is considered           |
|  [06]   | `server`      | Category, engine and PostgreSQL installation | Server outside the definition holds no memory |
|  [07]   | `messages`    | Queues and streams a database holds          | They are as the definition states them        |
|  [08]   | `connections` | Copies a database can take at once           | It limits no app                              |

Give databases, buckets and hosted servers that exist a `running` without a place. They have none of their own.

Collect facts by address into `Evidence`, as many of a workload as you find. Copies add up, and each machine keeps the largest limits:

```rust
let running = containers.iter().map(|container| (container.owner.clone(), Workload::copy(container.machine.clone(), container.limits)));
let stored = volumes.iter().map(|volume| (volume.owner.clone(), Workload { stored: [volume.machine.clone()].into(), ..Workload::default() }));
let evidence = Evidence { machines, hosts, ..running.chain(stored).collect() };
```

`earlier.refreshed(later, lists)` joins an earlier reading with a later one, such as your records with what the machines answer. The later one decides about the machines and wherever it saw a workload. What it did not see stands, except for processes, containers and servers it found elsewhere on a machine for which `lists` holds. Pass the machines whose containers it listed in full.

`Intent::places` lists the machines and clusters that the definition allows for each workload, so you know which ones to observe. Leave an amount of `Limits` at `None` when you could not read it. Workloads that need a stated amount are then refused there.

Use `assigned` for a plan somebody reviewed, or for a release under repair. An assignment that no longer fits is refused for its app or service alone.

Mount targets of a hosted shared filesystem are hosts as well, under the address of the filesystem. Every program that mounts it needs a path there.

`Limits::availability` says what a machine takes:

| [INDEX] | [AVAILABILITY] | [MEANING]                                              | [NEW_COPIES] | [COUNTS_AS_COST] |
| :-----: | :------------- | :----------------------------------------------------- | :----------: | :--------------: |
|  [01]   | `Absent`       | No server, and none can be ordered                     |      No      |        No        |
|  [02]   | `Unordered`    | Placement may choose it, and you order it then         |     Yes      |        No        |
|  [03]   | `Ordered`      | On its way                                             |     Yes      |       Yes        |
|  [04]   | `Lost`         | Known to be off or gone. `each` counts without it      |      No      |       Yes        |
|  [05]   | `Unreachable`  | Did not answer, so nobody knows. This is the default   |      No      |       Yes        |
|  [06]   | `Cordoned`     | Keeps copies that fit nowhere else, and gets no others |      No      |       Yes        |
|  [07]   | `Retiring`     | Leaves, unless its pool needs it again                 |     Pool     |       Yes        |
|  [08]   | `Active`       | In service                                             |     Yes      |       Yes        |

Outside of a pool, a `Retiring` machine counts as `Cordoned`.

Use `Limits::incompatible` for restrictions specific to a machine. An app address excludes its processes. A resource address excludes its self-hosted server or the programs that need its hosted supplier. An instance address applies to every share.

Assignments must still meet current replica counts, machine restrictions and disk attachments. When copies have moved since a placement was solved, give `assigned` with their new places to `admit` and `surge`. Without it, both use the solved ones.

Placement charges `compute` per copy on that machine, subject to the declared limits and service defaults.

Count each active task in `running` under its process or container address on the machine where it started. One active invocation on the assigned machine uses the task's reservation. Overlapping invocations and those still running on other machines keep their own reservations.

In `Limits`, put other projects' full memory commitments in `reserved_bytes` and outside use beyond those commitments in `unreserved_bytes`. Admission subtracts both from `memory_bytes`. Give `listeners` the TCP sockets those programs use. Exclude the memory and sockets of your own workloads so each counts once.

Pass the names that servers and databases already have as `NativeNames`. The library derives missing names from addresses, so a renamed app would get a new, empty server while its data stays on the old one.

## [02]-[CHANGES]

Pass `schedule` the addresses you want to change, and `None` for the whole environment. An app brings its processes, tasks and routes, and the resources no other app uses. What it needs and `Evidence` does not list becomes part of the change as well.

`Placement::dependencies` holds a `Link` for each use, and its `Relation` says what follows from it:

| [INDEX] | [RELATION]   | [EXAMPLE]                                    | [WAITS] | [PRIVATE_PATH] |
| :-----: | :----------- | :------------------------------------------- | :-----: | :------------: |
|  [01]   | `Needs`      | App and its database, process and its volume |   Yes   |      Yes       |
|  [02]   | `Uses`       | Login of another request, called process     |   Yes   |      Yes       |
|  [03]   | `Reads`      | `existing` request and the one that owns it  |   No    |       No       |
|  [04]   | `Calls`      | `host`, `port` or `url` of a program         |   No    |      Yes       |
|  [05]   | `References` | `publicUrl` of a program, `url` of a route   |   No    |       No       |
|  [06]   | `Follows`    | `after`, and release tasks before a process  |   Yes   |       No       |
|  [07]   | `Configures` | Bucket server and the proxy in front of it   |   No    |       No       |
|  [08]   | `Serves`     | Process and the route that leads to it       |   No    |       No       |
|  [09]   | `Runs`       | App and its process                          |   No    |       No       |
|  [10]   | `RunsOn`     | Shared filesystem and the machine serving it |   No    |       No       |

- `Dependencies::awaited` returns what must be ready before a program starts, and `references` what it names without waiting
- `Dependencies::consumers` returns who depends on an address: the programs that connect to it or to what stands on it
- Ask it before you remove or restart something. A process has its callers, and a server, volume or shared filesystem the users of the data there

Programs behind a `Reads` can write data without owning it. `consumers` of the owner includes them, also before they are deployed, so that you can pause them during a recovery.

Read `Placement::selection` before you act. It gives each address one role, with the reasons:
- `Included` is created or changed
- `Required` has to be there and stays as it is
- `Affected` stays as well, but uses something that changes, such as another app on a server that restarts

Apps that only share a proxy or a relay with the change have no role.

## [03]-[RESULTS]

Chosen workloads get a machine by the [rules of placement](../../../docs/design/machines.md#06-placement). All others stay where they are.

| [INDEX] | [RESULT]                         | [MEANING]                                                              |
| :-----: | :------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `Placement::refused` has entries | Chosen addresses that got no machine, with reasons. Others are placed  |
|  [02]   | `PlanError::Conflicts`           | Nothing fits. `Joint` names workloads that fit alone and not together  |
|  [03]   | `PlanError::Refused`             | Definition cannot be placed, whatever the machines have                |
|  [04]   | `Placement::unmet` has entries   | Range got fewer copies than wanted. `limits` says why for each machine |
|  [05]   | `Placement::interruption` is set | Limit ended the search. Placement is valid, and a better one can exist |
|  [06]   | `PlanError::Interrupted`         | Limit ended the search before every workload had a machine             |

- Set `SearchLimits::time`, as the search blocks its thread and has no limit of its own
- `microlp` calculates in floating point. An amount counts as fitting up to a hundred-thousandth of the largest number in its limit
- Conflicts begin with what keeps a workload from every machine. What fails only because that workload is missing follows
- When ranges compete for room, the smallest part of a wanted count is raised first, then the number of copies
- Pools give the fewest members that the wanted copies need, and `spend` counts every member that costs already
- Members a pool keeps by its `min` are those it has, whatever this change asks about: first those in use, a leaving or lost one last
- One that has to be ordered counts as new, whatever its number
- Copies move to gain another failure domain or machine, never for balance
- Members above the `min` of their pool are no such gain, so they empty once the others have room
- New copies that need more than one of those still stand apart
- Servers with data on a lost machine stay in their instance, reserve nothing and get no other place. Those that never had data still get a machine
- Processes with `each` leave out a lost machine, and a cordoned one on which they have no copy. At least one copy has to run
- Releases count one set of copies. `Placement::surge` says how many of the next one fit beside it, by the placement's evidence or by newer evidence
- When `Placement::surge` answers without a place, one copy has to stop first
- Prices decide only among machines on which nothing else runs, and only when all of them have one in the same currency
- Each machine in service where a caller of another process may run gets a proxy, and has to hold its 64 MiB also without a copy
- Bucket servers and callers share one proxy per machine, which `Placement::allocations` lists like any other workload
- PostgreSQL divides spare memory after reservations for other programs. On a member of a cluster it gets its least, as the rest belongs to the pods
- Copies and standbys spread over each `Limits::failure_domain`, a site or a zone of a supplier. Machines without one add no further place
- Sleeping processes reserve nothing, and still need one machine or cluster from which they reach what they use
- `Run::on` lists that place with zero copies, also beside a volume. `admit` refuses the process once none is left
- Shared volumes stand on every machine in service where a program of theirs may run and reaches the files, whatever its copies
- Workloads outside the change stay on their machines or in their cluster, also when their rule has changed
- `connections` counts the copies of all apps that use the database at once, in clusters too, and those of a release beside the former ones
- `Placement::desired` is the wanted count of a process, also where fewer copies got a place
- `Placement::memory` has the budget of each server, by machine and address
- `Placement::reserved` has the CPU and memory of all that runs on a machine beside the pods of its cluster, for the scheduler there to hold back
- Ranges count there at their most copies, spread evenly over their machines, so copies that move change nothing. A member of a cluster takes no more
- `Unmet` and `PlacementConflict` are records you can store and read elsewhere, and `Display` gives their sentence
- `PlacementConflict::Machine` names a machine, and its `MachineConflict` what stands against it, such as `Capacity`
- `MachineConflict::Unsuitable` has an `UnsuitableReason`, such as `Cordoned`, or `Stored` with the machines that have the data

## [04]-[BEFORE_YOU_ACT]

Machines change between observing and acting. Read them again and call `Placement::admit` with the new `Evidence`. It returns the budget of each server by machine and address. `PlanError::Conflicts` means that a workload no longer fits or cannot reach what it uses, so solve again. `Topology::joined` of [`zirbana-reachability`](../../networking/reachability/README.md) tells from `Evidence::hosts` which machines reach each other now.

- Name a machine to admit it alone, as when you prepare one after another
- Admission of a single machine leaves out conflicts elsewhere and paths to machines that the evidence does not have yet
- Include running copies, retained volumes and container limits for workloads outside the change
- Include restarted servers in `running` even when `stored` names the machines of their volumes
- For a server removed from the definition, state `server` so admission can reserve its default memory
- On available machines, `admit` uses current limits
- Omitting an unchanged process or standalone container from `running` releases its reservation
- Give each required volume, daemon or continuous standalone container a single location, and an instance one for each of its servers
- `solve` also uses networks in which a machine has no address yet. `admit` counts observed addresses alone, so call it once the machines run
- Choosing only a route requires a running backend and available entrances that each reach every running copy
- PostgreSQL's share accounts for workload reservations and other projects' memory commitments
- Unreserved memory use can prevent placement without changing PostgreSQL settings

## [05]-[CONNECTIONS]

Each request of an app for a database, cache or bucket gets a server of its own, unless a declared `instance` or a hosted service takes it. `connection::Bindings` finds the server and the login behind each request, and `Bindings::connect` returns the environment variables of an app.

Tell it in `Servers` what the program reaches:
- `services` has a `Serving` for each server by name, with its `Endpoint` as reached from where the program runs, and its `credentials` by login
- `workloads` has the processes and containers the program can call
- `authorities` is the folder where the program finds certificate authorities. `Servers::certificates` returns the files it needs there, by path

`DatabaseEndpoint::alike` picks an endpoint for each server so that one `Transport` fits all, for clients that take a single one, such as a standby with more than one writer to follow.

`Instance::listener` says where a server you run answers for a `Binding`, with a name for each port. `Endpoint::new` takes these ports from `Listener::endpoints`, or from a `Path` of [`zirbana-reachability`](../../networking/reachability/README.md) to another machine.

- `Bindings::field` returns one field for a process, container or daemon. `None` is a field without a value, such as an unused certificate path
- `Bindings::get` returns the `Binding` of one request. `Endpoint` and `Granted` lead to servers elsewhere, and get no variables from here
- `ServiceBinding::login` is the login to rotate, and `principal` the address it belongs to
- `Serving::values` returns the fields you name for one login, without a definition
- `PlanError::Unissued` names the server and what it has yet to issue, its endpoint or a login. What a name decides resolves before that
- `Placement::runs_on` returns the processes on a machine with their copies, and `servers_on` its servers
- `Placement::machines` returns the machines on which a process, container or daemon may run
- `Placement::connections` lists the private links that carry these requests and the messages of queues between machines
- `Placement::relays` has the machines with the relay of each database that sends or stores messages
- Relays run on the machines of the sending server, or of the app's processes when a supplier runs that server
- `Placement::relays` has no machine for a database when all these processes run in a cluster
- Each machine with a relay needs a path to the servers of the receivers
- `Placement::relays_to` returns the machines whose relays deliver messages to a server
- `Dependencies::called_by` returns the processes a program calls, and `consumers` the programs that call a process
- Each machine of a caller gets a service proxy once the environment has a second machine or a cluster
- `scheduling::proxy` returns the address of such a proxy and `Placement::fronted` the processes behind it
- `Placement::dialed` returns those of them that daemons of the machine call

Direct queue senders have a login of their own on the receiving database. Senders with an outbox keep the login of their publishing database.

`Instance::hosting` says where a server runs:
- `Hosting::Machines` has its engine and every machine it runs on
- `Hosting::Provider` has the offering that supplies it
- `Hosting::Unserved` is an engine that no deployment can run, as Zitadel for `identity()`
- `Hosting::outside` has the servers that stay when the failure domain of one machine is lost
- `Hosting::exposed` lists the machines whose loss leaves fewer servers than you need
- `Placement::failure_domain` answers what both ask about a machine

Unserved engines get no machine, memory or port. Nothing that needs one is refused, so hold back the apps that use it.

`catalog::ServiceEngine` is the program of a server. `KeyValue` and `ObjectStorage` hold the engine type of [`zirbana-valkey`](../../databases/valkey) and [`zirbana-object-storage`](../../storage/object-storage). It has the image, major version, memory, port and administrator of each program.

Self-hosted servers run the images pinned in [`images.toml`](images.toml). `Instance::postgres_installation` collects the requested extensions. `catalog::postgres_image` picks its image, and `Installation::parameters` derives the required settings.

Set `memory`, `cpus`, `volume` and `settings` on the instance. A declared volume places all its users on one machine, unless a shared filesystem holds its files. CPU limits start at `0.01` and accept thousandths. Use PostgreSQL parameter names, Redis and Valkey option names without `--`, SeaweedFS `mini` flags without `-`, or RustFS environment variable names beginning with `RUSTFS_`. Redis and Valkey receive booleans as `yes` or `no`. Options reach the server as you write them, and the server says which ones it refuses. It does so once the former one has stopped, so a refused option keeps it down for up to a minute. The deployment owns credentials, ports and data paths.

## [06]-[ONE_COMPUTER]

`Intent::local` returns what a definition runs on a development computer: servers, containers, daemons, processes and their dependencies. It takes no evidence. `Intent::select` reduces it to what some targets need, and leaves the whole as it is.

```rust
use std::collections::BTreeSet;
use std::error::Error;
use std::fs;

use zirbana::Document;
use zirbana_placement::PlanError;
use zirbana_placement::placement::Intent;
use zirbana_placement::selection::Target;
use zirbana_placement::services::NativeNames;
use zirbana_service_manager::supervision::Manager;

fn main() -> Result<(), Box<dyn Error>> {
    let document = Document::decode(&fs::read("shop.json")?)?.compile()?;
    let whole = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?;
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
