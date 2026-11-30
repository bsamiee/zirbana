# [DOC_FAULTS]

Statements of `docs/BRIEF.md`, `docs/SHAPE.md`, `docs/DESIGN.md`, `README.md`, and `CLAUDE.md` that the owner's rulings of 2026-11-29, `docs/research/foundations.md`, the code, or another doc refute, each under the task of `docs/PLAN.md` that fixes it. Each entry reads `<location>: <fault> -> <fix>`, and a task's commit deletes its entries. Contradictions between docs sit under the task that writes the lower doc, and the higher doc's statement stands unless the owner rules otherwise.

Line numbers are those of `5f157c0`, which `docs/SHAPE.md`, `docs/DESIGN.md`, `README.md`, and `CLAUDE.md` still hold. Faults of ARCHITECTURE, STANDARD, and PLAN closed with `dbb274a`, `d92042e`, and PLAN's rebuild, and the BRIEF faults left are those `f802bc9` did not carry.

## [01]-[DESIGN_SPLIT]

`docs/DESIGN.md` becomes one file per subject under `docs/design/`, each named by its field's word:

| [INDEX] | [FILE]                  | [FROM_DESIGN]                                                  | [TASK] |
| :-----: | :---------------------- | :------------------------------------------------------------- | :----: |
|  [01]   | `document.md`           | 02.1-02.5                                                      |  DS1   |
|  [02]   | `declaring.md`          | 03.1-03.4, the attach protocol records of 20.5 and 21.5        |  DS1   |
|  [03]   | `backend.md`            | 04.1-04.5, the form order of 01.5                              |  DS1   |
|  [04]   | `apps.md`               | 04.6, 05.1-05.3, the property list of 01.5                     |  DS1   |
|  [05]   | `app-file.md`           | 05.4-05.6                                                      |  DS1   |
|  [06]   | `catalog.md`            | 06.1-06.6, 12.5                                                |  DS2   |
|  [07]   | `postgresql.md`         | 07.1-07.7                                                      |  DS2   |
|  [08]   | `valkey.md`             | 08.1-08.3                                                      |  DS2   |
|  [09]   | `object-storage.md`     | 09.1-09.6                                                      |  DS2   |
|  [10]   | `queues-and-streams.md` | 10.1-10.10                                                     |  DS3   |
|  [11]   | `worker.md`             | 11.1-11.8                                                      |  DS3   |
|  [12]   | `integrations.md`       | 12.2-12.3, mail, push, vendor events, credentials              |  DS4   |
|  [13]   | `observation.md`        | 13.1-13.12                                                     |  DS4   |
|  [14]   | `relay.md`              | 12.1, inbound verification, outbound signing, recovery         |  DS4   |
|  [15]   | `identity.md`           | 12.4, authorization, devices, machines, audit                  |  DS4   |
|  [16]   | `gateways.md`           | New: API keys, inference gateway, MQTT ingress                 |  DS4   |
|  [17]   | `hardening.md`          | New: firewall over routes, rate limits, bans, image scanning   |  DS4   |
|  [18]   | `vendors.md`            | 04.7-04.8 as conformance per kind, the matrix's vendor modules |  DS5   |
|  [19]   | `placement.md`          | 14.1-14.5                                                      |  DS5   |
|  [20]   | `network.md`            | 15.1-15.6                                                      |  DS5   |
|  [21]   | `machines.md`           | 16.1-16.3                                                      |  DS5   |
|  [22]   | `cluster.md`            | 16.4-16.5, the cluster rows of 14.4, 18.2, 18.3                |  DS5   |
|  [23]   | `regions.md`            | New: locations, cells per jurisdiction, sends, residency       |  DS5   |
|  [24]   | `models.md`             | New: GPU machines, `gpus` placement, model serving             |  DS5   |
|  [25]   | `docker.md`             | 17.1-17.9                                                      |  DS6   |
|  [26]   | `keep-and-lifetimes.md` | 18.1-18.6                                                      |  DS6   |
|  [27]   | `daemons.md`            | 19.1-19.6, `tend` and the engine folder                        |  DS6   |
|  [28]   | `local.md`              | 20.1-20.5                                                      |  DS6   |
|  [29]   | `fixtures.md`           | 21.1-21.5                                                      |  DS6   |
|  [30]   | `state.md`              | 22.1-22.4                                                      |  DS7   |
|  [31]   | `secrets.md`            | 22.5-22.6                                                      |  DS7   |
|  [32]   | `builds.md`             | 23.1-23.7, 24.8                                                |  DS7   |
|  [33]   | `delivery.md`           | 24.1-24.7                                                      |  DS7   |
|  [34]   | `data-movement.md`      | 25.1-25.7                                                      |  DS7   |
|  [35]   | `commands.md`           | 26.1-26.5                                                      |  DS7   |

Each shared term is defined in one file and used by the others:
- `model.md`: address, operation, action, cause, step, plan, journal entry, edge, endpoint, its bound, and the kinds as kinds
- `document.md`: refusal and its relations, `By`, identity `<kind>:<name>`, names, durations
- `declaring.md`: interface description, builder roles, attach protocol records
- `backend.md`: form, slot, `forms`, `members`, `scheduling`, `local` as an environment
- `apps.md`: connection properties and `ZIRBANA_` variables
- `catalog.md`: share procedure, spelling, category interface
- `vendors.md`: vendor module, vendor kind, credential variable, ownership mark, capability matrix row
- `queues-and-streams.md`: work schema, lease, delivery token, home, relay role
- `relay.md`: relay
- `integrations.md`: vendor event
- `placement.md`: placement record, memory budget, store filesystem, project limit
- `network.md`: tailnet, service address, route, edge form, certificate
- `keep-and-lifetimes.md`: `keep`, readiness, lifetime, deadline
- `docker.md`: labels `zirbana.*`, config hash
- `daemons.md`: supervisor, engine folder, `tend`
- `local.md`: session process, session label
- `state.md`: unit, manifest, lineage, serial, lock and takeover, unresolved outcome
- `data-movement.md`: window, move, cutover, restore
- `delivery.md`: release, release manifest, workflow file

## [02]-[FAULTS]

### [02.1]-[A6]

- `BRIEF.md:120`: "a cluster driver added late changes no shape" -> machines or a cluster belong to the model and the first release
- `BRIEF.md:132`: Dagger row takes "One schema as the generator's only input" -> one description as every generator's only input
- `BRIEF.md:144`: Compose row takes "Observed state, reconcile, and executor as stages" -> observed state reconciled into operations, each with a cause

### [02.2]-[B1]

- `SHAPE.md:51`: TypeScript, Python, and C# alone print one document -> TypeScript, Python, C#, and Rust print one identical document
- `SHAPE.md:953, 988-993`: definitions in TypeScript, Python, or C# alone -> the Rust definition's file, runner, and command, as A7 settles
- `SHAPE.md:999`: refusals name file and line for TypeScript and Python alone -> every declaring language names the file and line
- `SHAPE.md:115`: machine vendors are a closed list of five -> the capability matrix's machine vendors; Hetzner stays out (owner, 2026-11-25)
- `SHAPE.md:134`: credentials "under the variable names their provider reads" -> the one variable the vendor's own client or CLI reads
- `SHAPE.md:161-179`: environment table lacks `each`, which `:359-361` and `DESIGN.md:5052` use -> add `each: 'pull-request'`
- `SHAPE.md:256-273`: sources lack `test`, which `DESIGN.md:5085` gives every source -> add `test` to the source options
- `SHAPE.md:548-551`: the engine places what no row places under both `scheduling` values -> under `'cluster'` the scheduler places
  - Requests and constraints go to Kubernetes, stateful bindings keep their node, and the plan prints the node the scheduler chose
- `SHAPE.md:606-618`: commands lack `rollback` and `restore`, and `delete <instance>` meets `DESIGN.md:5368-5387`'s `delete <name>`
  - Fix: both commands join, and one argument word serves `delete`
- `SHAPE.md:622`: `--parallel` bounds every change by this computer's processors -> it bounds each Docker endpoint
  - Guests take one operation at a time, and a vendor account its stated rate
- `SHAPE.md:727`: sign-in clients add `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, where `DESIGN.md:197, 835` adds `SCOPES` -> one list
- `SHAPE.md:496`: `restart: 'never'` or `'on-failure'` and a `stop.signal` refused under `'cluster'` -> both held, as `cluster.md` states
  - Kubernetes 1.37.3 holds a Pod's `restartPolicy`, and `ContainerStopSignals` on at the API server and kubelet, which K3s's containerd honors
  - Counts of `attempts` stay refused under `'cluster'`, since no Kubernetes field counts restarts
- `SHAPE.md:503`: `ephemeral` and `expiring` refused under a cluster -> held by Pods with no controller and `tend`'s sweep, as `cluster.md` states
- SHAPE's environment table lacks `residency`, the jurisdiction `regions.md` binds every store to -> add it
- SHAPE's `forms` lack `bunny.cdn()` and `fastly.cdn()`, the CDN forms `network.md` and `vendors.md` state -> add them
- SHAPE's C# definition sketch lacks the `#!` first line that `declaring.md` requires, as CA2266 warns without it
- SHAPE's root key -> objects sealed by `age` to operator and CI keys, with no root key, as `state.md` states
- SHAPE's `backup` defaulting to none with a warning -> the default `state.md` and `data-movement.md` state
- SHAPE's refusal of `SOURCE` as a build variable name -> the build variables `builds.md` reserves
- SHAPE's credential variable names -> the one variable each vendor's own client reads, as `secrets.md` states
- SHAPE's `unlock` command -> `commands.md`'s form, as the lease takeover of `state.md` makes most manual unlocks needless

### [02.3]-[DS6]

- `DESIGN.md:3180, 3266, 3413`: "Docker driver" and "the planner" -> the `docker` crate judges its own reads, `plan` holds the diff
- `DESIGN.md:3217` against the old PLAN: `systemctl cat docker.socket` exits 1 with no unit -> a trial on a host booted without systemd
- `DESIGN.md:3232`: "`LIMA` of `crates/drivers/src/docker/guest.rs`" -> pinned by version and published SHA-256 in the engine
- `DESIGN.md:3235-3238`: fetch follows 10 redirects and writes by the store -> `reqwest`'s redirect policy, SHA-256, atomic replace
- `DESIGN.md:3410`: registry reads "on the engine's own `hyper` client" -> on the engine's `reqwest` client
- `DESIGN.md:3454-3461`: apply in four fixed stages at the processor count -> edges and a bound per endpoint
  - Pull before create, volume and network before container, a freed name before its create, network removal after its last container
- `DESIGN.md:3586`: the curl helper's digest "in `planner`'s probe module" -> in the `docker` crate's probe module
- `DESIGN.md:3612`: a daemon's `{ http }` probe "through `hyper`" -> an HTTP/1 `GET` through `reqwest`, redirects off
- `DESIGN.md:3669`: "`planner` takes it as an argument" -> the `docker` crate's deadline module, the instant still a value
- `DESIGN.md:3791`: "Supervisor driver finds an unqualified program" -> the `supervisor` crate reads it on the daemon's host
- `DESIGN.md:3805`: "absent through the resolver" -> absent through resolution
- `DESIGN.md:3808-3812`: property lists by `quick-xml`, `plist` refused for `time` -> `plist` from a typed record through `serde`
  - Byte rules stay only where `plist` leaves them to the engine, proven against `plutil -convert xml1`
- `DESIGN.md:3858-3864`: daemon plans with acts of their own -> one `Action` and `Cause` set, `launchctl` and `systemctl` as its apply
- `DESIGN.md:3867`: "a driver hands the planner the files" -> the `supervisor` crate reads both scopes' files under one address
- `DESIGN.md:3872-3873`: removals as a stage, a failed stage stops the rest -> edges; a failure blocks its dependents alone
- `DESIGN.md:3923, 3959-3971`: `tend` as a timer outside the daemon kind with plan lines of its own -> graph objects
  - Engine copy is a `file` object, the timer a supervisor object, with an edge copy -> timer
- DESIGN 19.6: deleting `/var/lib/zirbana` leaves the system timer running when the engine copy sits at `/usr/local/sbin/zirbana`
- DESIGN 19.3: `tend`'s property list holds no `RunAtLoad`, which the section states always true
- DESIGN 17.8: no line states `plan-placed`'s "running its base's entry continuously", `to container:search`, or its JSON nulls
- `DESIGN.md:4084-4099`: the store draws loopback ports -> the `docker` crate draws and checks them, the backend's record keeps them
- `DESIGN.md:4130-4133`: attach records kept by hand per language -> the attach records of the interface description, clients generated
- `DESIGN.md:4134-4135`: session logic "in `planner::session`" -> the `session` crate of `interface`, and the test-reach sentence goes
- `DESIGN.md:4221`: identity takes no fixture, and `kv`, `clickhouse`, `mail`, `flags` have none -> every request takes a fixture
- `DESIGN.md:4280`: names "from the planner's names" -> from the names the plan gives a part's objects, their `Address`

### [02.4]-[B4]

- `README.md:3`: "a whole backend" -> BRIEF's opening sentence: backend and infrastructure, one tool in place of those a company combines
- `README.md:3`: "background processes" -> daemons
- `README.md:5`: "`docs/ARCHITECTURE.md` section 06" -> the tree by its section title, and `docs/design/`
- `CLAUDE.md:31`: the `docs/DESIGN.md` row -> `docs/design/`, one file per subject at the same rank
