# [PLACEMENT]

Instances an environment derives, the `place` rows that constrain them, and the placement model that filters machines, ranks them, and records each choice, with the disk each placed thing holds.

## [01]-[INSTANCES]

Apps request a share of an instance (a database on a server, a bucket in a store, a key prefix in a cache), never a server:
- Environments own instances, and an instance outlives every app that takes a share of it
- First request for a category in an environment derives one instance per category and member there, shared by every app, and no row states it
- `kv()` requests take a Valkey server of their own, which no other request shares, while every app's `cache()` shares one server
- Queue homes and stream logs are databases on the environment's PostgreSQL instance, and neither has a server of its own
- Queues where no app requests a database still derive that PostgreSQL instance, their home a database of the queue's own
- Directory, relay, gateway, authorization store, and device authority each hold a PostgreSQL instance of their own, named `<holder>-<derived name>`
- Those are `identity-main`, `relay-main`, `gateway-main`, `authorization-main`, and `devices-main`, beside the `main` serving apps

Derived instances are named by their category alone, so a member or form the catalog adds renames no running instance or volume:

| [INDEX] | [CATEGORY]          | [INSTANCE]                                 |
| :-----: | :------------------ | :----------------------------------------- |
|  [01]   | Relational database | `main`, homes and logs among its databases |
|  [02]   | Object storage      | `object-storage`                           |
|  [03]   | Cache               | `cache`                                    |
|  [04]   | Key-value           | `<app>-<key>` of each `kv()`, kebab case   |
|  [05]   | Reverse proxy       | `reverse-proxy`                            |
|  [06]   | Identity            | `identity`                                 |

- Every other category's instance takes its category's word, since one environment holds one member of a category
- Each `kv()` request names its own server, as a bucket names its own, so separate requests never resolve to one container, volume, or address
- Derived names that 2 requests, or a request and a stated instance, spell alike are refused at check as `Duplicate`, naming both
- Under `local` an instance's kept volume takes its container's name, `zirbana.<backend>.local.<instance>`, which a second `up` finds again

Instances a writer states replace the derived one for their member in that environment:
- `instance(part, name, {...})` names its part by a request builder passed uncalled, printed as that builder's word (`postgres`, `cache`)
- It serves that category with the member `members` names, or the catalog's default
- Category word keeps Valkey's cache and key-value instances apart, and no member builder takes the name `postgres`
- App rows state no instance class: a dedicated instance is a second instance of one member whose `serves` names that app
- Check refuses one instance identity stated twice in an environment

## [02]-[SERVES]

Only a second instance of one member states `serves`, which takes the shares it holds from the first:
- `serves` holds each app as its identity and each named request as the value `needs` prints for it, since a named request has no identity
- `serves` naming a queue is refused at check as `Unhonored` by `By::Home`, since a queue's home follows the app that receives it and is no placement
- Second instances of one member that state no `serves` are refused at planning, naming the instance and `serves`
- Shares that more than one instance's `serves` take alike are refused as `Duplicate` of that share by each, since each has no one instance to land on
- Instances naming a shared request take it before one naming an app that passes it
- `serves` entries naming an app that `apps` leaves out of their environment are refused at check

## [03]-[PLACE_ROWS]

`place(thing, { on, replicas })` is the one placement word, for every thing an environment runs:
- `thing` is a process, a container, a daemon, an instance value, or a part's builder passed uncalled for the environment's derived instance
- Named requests, the values `needs` holds, place the instance each alone derives, so each `kv()` of an app takes a row of its own
- `postgres` passed uncalled places `main`, and each holder's own PostgreSQL instance, `identity-main` among them, takes its own row
- `on` is a hard constraint: a machine, a list of machines, or a hosted form value of the thing's category
- `replicas` is the total copies of its thing, placed over the machines `on` names, or over every machine of its environment where it names none
- `replicas` of a stateful instance is its primary and its standbys, of one replication its member's form states, and never separate stores under one name
- Each member form states how a standby is made, follows, is verified, takes over, and rejoins, its hosts keeping the instance's identity
- Copies of one stateful instance take separate machines, spread over locations before machines, so no 2 copies share a disk or a failure
- Fewer feasible machines than its `replicas` refuse the plan at planning, naming the instance and each machine with what it lacks
- Hosted forms hold `replicas` as copies their vendor keeps in separate zones, each vendor module mapping the count onto the vendor's own setting
- Azure Managed Redis holds a primary and one replica under high availability and no other count, so its module maps `replicas` of 1 or 2 alone
- Counts a vendor's setting cannot hold refuse its `on` at planning, naming the counts that vendor holds
- Rows stating neither `on` nor `replicas` run one copy on every machine of their environment, so a machine row adds a copy with no edit
- Rows stating `on` alone run one copy on each machine they name, so `on` narrows the machines that count
- Apps name no machine, and only a row of their environment places their process, which prints as its app's identity and its name

Counts beside a list made a fourth machine edit both `machines` and `replicas`, where Uncloud runs a `global` service once on each eligible machine and Kamal a role once on each host its `servers` lists. A row that places nothing would be a placement no writer sees, as Nomad's `distinct_hosts` fails one.

Check refuses each of these at its row:

| [INDEX] | [REFUSED]                                                  | [AS]               |
| :-----: | :--------------------------------------------------------- | :----------------- |
|  [01]   | `on` naming a machine outside its environment's `machines` | Unresolved machine |
|  [02]   | `on` naming a form outside its thing's category            | Unhonored `on`     |
|  [03]   | Thing its environment does not hold                        | Unresolved thing   |
|  [04]   | More than one row placing one thing                        | Duplicate row      |

- `on` is a hard constraint under both values of `scheduling`
- `on` is never a preference, since a plan cannot say whether reality matches one
- Every peer with placement uses a hard constraint: Incus `--target`, Uncloud's machine list, and CloudNativePG's node selector
- Form values under `on` move one instance, so moving one database can be told from moving every instance of its category
- Changing the machine or form of a stateful instance is a move the plan derives, shows, and carries out after the merge

## [04]-[MODEL]

Placement is one requirements model of filter, rank, and record, Nomad's feasibility then ranking with its outcome recorded, under `'machine'`:
1. Filter keeps each machine that can hold the thing: its `on`, its allocatable capacity, and its stateful binding
2. Rank orders the feasible machines by the rules below, and the first takes the thing
3. Record writes the choice into the environment unit's last-applied record at the apply that makes it, read back as a value at every later plan

Requirements each machine holds:
- Allocatable memory, CPUs, and GPUs are a machine's size's, less the measured baseline
- Vendor sizes come from each compute vendor's size table, which `cargo xtask bump` writes through its generated client, GPU count and model included
- Sizes outside that table are read from the vendor's size list at planning, as an owned machine's capacity is read
- Owned machines take their capacity from a `Read` of the host before their first placement, and their disk from a `Read` at each apply
- Allocatable disk is the root volume's observed size, less the measured baseline and its root filesystem's keep
- DigitalOcean's size fixes a Droplet's root disk, and AWS, Azure, and Google Cloud take a boot volume the engine sizes at create to that keep
- Sizes' published disk can be scratch or attached storage apart from the boot volume, so no size table states root capacity
- Machines with a volume take stateful needs on it, which grows, so their root disk holds images, logs, and writes alone
- Things count what they state: a process's `memory`, `cpus`, and `gpus`, and a member's own limits
- Things stating no memory, CPUs, or GPUs count zero of each, as Kubernetes counts a pod with no request
- Disk is never stated, and counts the need its thing's disk row derives

Filter:
- `on` keeps the machines it names, or the hosted form it names, and nothing else
- Machines hold a thing when their free memory, CPUs, GPUs, and disk each hold its count
- Stateful instances keep their volume's machine alone, so a recorded placement never moves by ranking
- No feasible machine refuses the plan at planning as `Unhonored`, naming the thing, each count it needs, and each machine with what it lacks
- Environments can hold no machine, and each app process or self-hosted part placed there is refused the same way, naming `machines`
- Ingress machines hold the edge proxy, its certificates, and egress alone, so filtering keeps no other thing on them and no `place` row names one

Rank:
- New stateful instances take the machine with most free memory, then the first by name
- Process replicas stay where they run, and spread over locations before machines
- New replicas take the machine with fewest of that process, then fewest things in all, then the first by name
- Lowered counts remove the replica of the machine holding most of that process, then the last by name
- Removed machines release their replicas, which take the new-replica order

Record:
- Placement records belong to their environment unit and hold each thing's machine and what it reserves there
- Recorded placements stay, so a later machine or engine release moves nothing running
- Each record enters the plan's basis, so an apply over a placement another run replaced is refused as stale
- Nomad's plan applier refuses a plan made against changed state the same way
- Changed records come from a `place` row, a removed machine, or a lowered count alone, and `plan` prints each

Memory budget:
- Placement records what each thing reserves of its machine, and a part's memory budget is its share of what remains
- Each part's operating limits derive from its memory budget, so placement's record sizes them on every form the engine runs
- Under `local` this computer is the one machine, its allocatable memory the `MemTotal` its Docker endpoint reports

Under `'cluster'` the same requirements render into each pod, the scheduler filters and ranks, and the record is the node it chose, read back as observed. Stateful bindings stay constraints under both values.

Swarm filters by resources, then orders by tasks of the service and tasks in all, and Uncloud prefers machines already running a replica with no shuffle, since a plan is compared. Every scheduler peer pins state to its volume: Uncloud's `VolumesConstraint`, Nomad host volumes, K3s `local-path` node affinity.

## [05]-[DISK]

Each machine holds one store filesystem, and each stateful instance on it keeps its data in a folder of its own under a project limit:
- Store filesystem is XFS on one LVM logical volume over the machine's volumes where its vendor sells block storage, at every machine vendor
- Each machine starts with one volume, and takes another once one reaches its vendor's largest size, 16 TiB for a DigitalOcean volume
- LVM extends the logical volume over it and `xfs_growfs` grows the filesystem, so one store filesystem outgrows any one volume
- Owned machines, Incus machines, and the engine's guest hold it in a file allocated whole on their root disk, on a loop device with direct I/O
- Volumes are per machine, never per instance, since vendors cap a machine's attached volumes, as Azure's smallest sizes hold 2 data disks
- It is mounted at `/var/lib/zirbana/store` with `prjquota`
- Each instance's folder is `/var/lib/zirbana/store/<backend>.<environment>.<instance>`, its project id recorded at its first apply
- Backend and environment in the name keep 2 backends on one computer or owned machine, each with a `main`, apart
- XFS reports a folder's project limit as the size and free space of its filesystem, and refuses a write past it with `ENOSPC` to every user, root included
- Root filesystems take project quotas only by the boot option `rootflags=pquota` and a reboot, on XFS alone
- Store filesystems on a root disk are so a file on it, whose filesystem and quota options are the engine's own
- PostgreSQL's `stat --file-system`, SeaweedFS's `-volume.max=0`, and each Victoria store's floor read their own project's limit
- Instances at their limit refuse their own writes alone
- PostgreSQL at its limit stops with a `PANIC` on its WAL, and starts again with every committed row once its limit rises

Disk each thing needs, none of it stated:

| [INDEX] | [THING]                                     | [NEEDS]                                                                                    |
| :-----: | :------------------------------------------ | :----------------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL instance                         | Its use, and `max_wal_size`                                                                |
|  [02]   | Object storage instance                     | Its use, and one SeaweedFS volume of `-master.volumeSizeLimitMB`                           |
|  [03]   | Key-value Valkey                            | Its `maxmemory` times 3: a base, growth to `auto-aof-rewrite-percentage` 100, a new base   |
|  [04]   | Cache Valkey                                | Its ACL file                                                                               |
|  [05]   | Telemetry instance                          | Quarter of its machine's disk and at least 4 GiB, all of a machine that holds nothing else |
|  [06]   | Process replica                             | Its image where its machine lacks it, and its process's measured writes                    |
|  [07]   | Container                                   | Its image, its log's `maxSize` times `maxFiles`, and its measured writes                   |
|  [08]   | ClickHouse, SQLite, or composed part volume | Its use, and an SQLite or composed volume's use again in its backup's staging project      |

- Root filesystem keeps the measured baseline, the images of the releases housekeeping keeps, and each Collector's queue share
- It keeps each container's log bound and measured writes too
- BuildKit's cache keeps its own policy, which prunes to hold a fifth of its disk free
- New stateful instances need their fixed need free beyond the root filesystem's keep and every project's use and headroom
- Moved instances need their source's use and headroom on their target

Housekeeping holds each limit at each run:
- It reads each project's use and keeps the readings of 3 days
- Growing instances' headroom is their fixed need and the largest rise of their use between consecutive runs in those days
- Fixed instances' limit is their need
- Limits only rise: each run raises a growing instance's limit to its use and headroom, taken from the store's unallocated space
- Usable space is the filesystem's size less XFS's own metadata and the workspace of each composed part's snapshot
- Limits so never sum past the usable space, and no write meets a limit lowered under it between a reading and a change
- It grows the store filesystem online before a raise the unallocated space cannot hold, and never shrinks it
- Each run takes its machine unit's lock and journals each change, so a resize serializes with attachment and replacement of that machine's volumes
- Every apply writes the machine vendor's credential and the state bucket's into each rented machine's marked root file, whatever its edge form
- It exports each project's use and limit to its machine's Collector
- Derived rules fire when a machine's disk left holds fewer than 3 days of its instances' measured growth
- `plan` prints each instance's use, limit, and days left, and refuses by name a machine whose disk cannot hold its keep and its fixed needs

Volumes grow by their vendor's resize, their size observed and never managed:
- Each growth adds a quarter of the volume's size, at least its instances' headroom, so AWS's 4 changes per 24 hours outlast any growth a run sees
- Each waits for its vendor's resize to end, AWS's `optimizing` included, and reads the device's size before `pvresize`, `lvextend`, and `xfs_growfs`
- Azure's new size reaches Linux only after a rescan of its device, written to `/sys/class/block/<device>/device/rescan`
- Volume kinds are those each vendor grows online at every size: DigitalOcean volumes, EBS `gp3`, Azure Premium SSD v2, and Google Cloud Hyperdisk Balanced
- Azure's Standard and Premium SSD need a deallocated machine to cross 4 TiB, where Premium SSD v2 grows online past it
- Files grow by `fallocate`, `losetup -c`, and `xfs_growfs`, never into the root filesystem's keep

Hosted forms hold no project, and `plan` prints the size their vendor reports. The engine's guest on a Mac, and a Linux computer through `sudo` at its first `up`, hold a store filesystem as a machine does, each development part's kept volume a project of it, and fixtures keep anonymous volumes on its root filesystem.

RDS grows a database's storage when a tenth is free for five minutes, CloudNativePG and every volume claim state a size, and Docker bounds a container's writes only on XFS with `pquota`. A store sharing one disk with another fails with it, and a size per instance is a guess every company would rewrite as it grows.
