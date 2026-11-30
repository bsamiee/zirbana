# [DOC_FAULTS]

Statements of `docs/BRIEF.md`, `docs/SHAPE.md`, `docs/design/`, `README.md`, and `CLAUDE.md` that the owner's rulings of 2026-11-29, `docs/research/foundations.md`, the code, or another doc refute, each under the task of `docs/PLAN.md` that fixes it. Each entry reads `<location>: <fault> -> <fix>`, and a task's commit deletes its entries. Contradictions between docs sit under the task that writes the lower doc, and the higher doc's statement stands unless the owner rules otherwise.

Line numbers are those of `5f157c0`, which `docs/SHAPE.md`, `README.md`, and `CLAUDE.md` still hold. Faults of ARCHITECTURE, STANDARD, and PLAN closed with `dbb274a`, `d92042e`, and PLAN's rebuild, and the BRIEF faults left are those `f802bc9` did not carry.

## [01]-[SHARED_TERMS]

B4 checks that each shared term is defined in one file of `docs/design/` and used by the others:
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
- `daemons.md`: supervisor, engine folder, housekeeping
- `local.md`: session process, session label
- `state.md`: unit, manifest, lineage, serial, lock and takeover, unresolved outcome
- `data-movement.md`: window, move, cutover, restore
- `delivery.md`: release, release manifest, workflow file

## [02]-[FAULTS]

### [02.1]-[A6]

- `BRIEF.md:120`: "a cluster driver added late changes no shape" -> machines or a cluster belong to the model and the first release
- `BRIEF.md:132`: Dagger row takes "One schema as the generator's only input" -> one description as every generator's only input
- `BRIEF.md:144`: Compose row takes "Observed state, reconcile, and executor as stages" -> observed state reconciled into operations, each with a cause
- BRIEF's category table: signed playback, SMS, connection drain, metered usage, over-the-air updates, and Regions stand uncommitted
  - Fix: committed with the other A6 entries under the owner's approval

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
- `SHAPE.md:496`: `restart: 'never'` or `'on-failure'`, an `attempts` count, and a `stop.signal` refused under `'cluster'` -> all held, as `cluster.md` states
  - Kubernetes 1.37.3 holds a Pod's `restartPolicy`, and `ContainerStopSignals` on at the API server and kubelet, which K3s's containerd honors
  - Counts of `attempts` are held too, as a Job's `backoffLimit` under `restartPolicy: OnFailure`
- `SHAPE.md:503`: `ephemeral` and `expiring` refused under a cluster -> held by Pods with no controller and housekeeping, as `cluster.md` states
- SHAPE's environment table lacks `residency`, the jurisdiction `regions.md` binds every store to -> add it
- SHAPE's `forms` lack `bunny.cdn()` and `fastly.cdn()`, the CDN forms `network.md` and `vendors.md` state -> add them
- SHAPE's C# definition sketch lacks the `#!` first line that `declaring.md` requires, as CA2266 warns without it
- SHAPE's root key -> objects sealed by `age` to operator and CI keys, with no root key, as `state.md` states
- SHAPE's `backup` defaulting to none with a warning -> the default `state.md` and `data-movement.md` state
- SHAPE's refusal of `SOURCE` as a build variable name -> the build variables `builds.md` reserves
- SHAPE's credential variable names -> the one variable each vendor's own client reads, as `secrets.md` states
- SHAPE's `unlock` command -> `commands.md`'s form, as the lease takeover of `state.md` makes most manual unlocks needless
- SHAPE holds no request for the kinds `capability-matrix.md` [15.4] lists, SQLite's embedded database among them -> each takes the request its design subject states

### [02.3]-[DS8]

- `delivery.md:34`: `cargo xtask bump` reads each action's commit through GitHub's client, where `xtask` names no generated client -> action pins through `vendors`' `bump` binary
- `valkey.md:17-18`: kept requests share one server and refuse each other's writes once one fills its memory -> a Valkey server per `kv()` request
- `data-movement.md` [03]: where `backup` names no vendor and the state vendor is R2, backups sit in an unversioned bucket no lock holds -> one stated default target
- Vendor-only categories (payment events, push, vendor models, DNS zones) state no form for a request naming no vendor -> one default rule
- BRIEF categories with no design section: SMS, signed playback, over-the-air updates, standbys, change capture, exports
  - Fix: a section each in `integrations.md`, `network.md`, `gateways.md`, `postgresql.md`, `catalog.md`, and `analytical.md`

### [02.4]-[B4]

- `README.md:3`: "a whole backend" -> BRIEF's opening sentence: backend and infrastructure, one tool in place of those a company combines
- `README.md:3`: "background processes" -> daemons
- `README.md:5`: "`docs/ARCHITECTURE.md` section 06" -> the tree by its section title, and `docs/design/`
- `CLAUDE.md:31`: the `docs/DESIGN.md` row -> `docs/design/`, one file per subject at the same rank
