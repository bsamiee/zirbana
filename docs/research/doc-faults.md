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
|  [12]   | `integrations.md`       | 12.1-12.4                                                      |  DS4   |
|  [13]   | `observation.md`        | 13.1-13.12                                                     |  DS4   |
|  [14]   | `hardening.md`          | New: firewall over routes, rate limits, bans, image scanning   |  DS4   |
|  [15]   | `vendors.md`            | 04.7-04.8 as conformance per kind, the matrix's vendor modules |  DS5   |
|  [16]   | `placement.md`          | 14.1-14.5                                                      |  DS5   |
|  [17]   | `network.md`            | 15.1-15.6                                                      |  DS5   |
|  [18]   | `machines.md`           | 16.1-16.3                                                      |  DS5   |
|  [19]   | `cluster.md`            | 16.4-16.5, the cluster rows of 14.4, 18.2, 18.3                |  DS5   |
|  [20]   | `regions.md`            | New: locations, cells per jurisdiction, sends, residency       |  DS5   |
|  [21]   | `models.md`             | New: GPU machines, `gpus` placement, model serving, gateway    |  DS5   |
|  [22]   | `docker.md`             | 17.1-17.9                                                      |  DS6   |
|  [23]   | `keep-and-lifetimes.md` | 18.1-18.6                                                      |  DS6   |
|  [24]   | `daemons.md`            | 19.1-19.6, `tend` and the engine folder                        |  DS6   |
|  [25]   | `local.md`              | 20.1-20.5                                                      |  DS6   |
|  [26]   | `fixtures.md`           | 21.1-21.5                                                      |  DS6   |
|  [27]   | `state.md`              | 22.1-22.4                                                      |  DS7   |
|  [28]   | `secrets.md`            | 22.5-22.6                                                      |  DS7   |
|  [29]   | `builds.md`             | 23.1-23.7, 24.8                                                |  DS7   |
|  [30]   | `delivery.md`           | 24.1-24.7                                                      |  DS7   |
|  [31]   | `data-movement.md`      | 25.1-25.7                                                      |  DS7   |
|  [32]   | `commands.md`           | 26.1-26.5                                                      |  DS7   |

Each shared term is defined in one file and used by the others:
- `model.md`: address, operation, action, cause, step, plan, journal entry, edge, endpoint, its bound, and the kinds as kinds
- `document.md`: refusal and its relations, `By`, identity `<kind>:<name>`, names, durations
- `declaring.md`: interface description, builder roles, attach protocol records
- `backend.md`: form, slot, `forms`, `members`, `scheduling`, `local` as an environment
- `apps.md`: connection properties and `ZIRBANA_` variables
- `catalog.md`: share procedure, spelling, category interface
- `vendors.md`: vendor module, vendor kind, credential variable, ownership mark, capability matrix row
- `queues-and-streams.md`: work schema, lease, delivery token, home, relay role
- `integrations.md`: relay, vendor event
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
- `SHAPE.md:115`: machine vendors are a closed list of five -> the capability matrix's machine vendors, Hetzner among them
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
- `SHAPE.md:496` against `DESIGN.md:3538, 3560-3567`: SHAPE stands unless DS5's Kubernetes 1.37 read shows the cluster holds the values

### [02.3]-[DS1]

- `DESIGN.md:99-105, 611-616`: an app's rows in its own folder with one root line, stated twice -> one value in any module, stated once
- `DESIGN.md:169, 371`: refusals name a source line for TypeScript and Python alone -> every declaring language names its site
- `DESIGN.md:171`: "no raw provider setting passes through" -> no raw vendor API field passes through
- `DESIGN.md:187-198` against `:825-836`: the property table sits twice, and 01.5's bucket lacks `PUBLIC_URL` -> one table in `apps.md`
- `DESIGN.md:196-197, 835`: `SCOPES` beside SHAPE's list without it -> one list, with B1
- `DESIGN.md:221-222`: slots and option types "in `catalog` or `providers`" -> each vendor's and member's module of `document`
- `DESIGN.md:306`: spellings name "a pgmq queue", where `:1837` says no queue uses pgmq -> the work schema's own queue names
- `DESIGN.md:364`: `Form` and `Category` "sit in `types`" -> `Form`, `Category`, and `By` in `document`
- `DESIGN.md:388`: declaring built "TypeScript first, then Python and C#, then Rust" -> delete; the four languages are equal targets
- `DESIGN.md:398`: `zirbana.schema.json` as "the description every generator reads" -> the in-process `schemars` bind; the file serves editors
- `DESIGN.md:400-409, 497, 503`: roles as `x-zirbana` JSON naming fields as text -> typed annotations at the field or variant
  - Positional fields take ordinals, and `key` and `attach` take compiler-checked member references
- `DESIGN.md:419-434`: the reader's refusal list holds what the bind re-infers -> duplicate positions, missing references, spelling collisions
- `DESIGN.md:513-517`: the definition-run table holds no Rust row -> the Rust definition's file, runner, and command, as A7 settles
- `DESIGN.md:636`: credentials "under the variable names their provider reads" -> one typed name per vendor module, its client's own
- `DESIGN.md:641-642`: repository merge flags "under `ignore_changes`" and import read "from the provider" -> GitHub's generated client
  - Zirbana's diff leaves unstated fields untouched, import reads live values, and no `ignore_changes` exists
- `DESIGN.md:708`: "building its driver later is not" a refactor -> `'cluster'` belongs to the schema and engine of the first release
- `DESIGN.md:880` against `:3966`: commands writing app files record roots in the engine folder, while `emit` reads none -> one rule, with DS6
- `DESIGN.md:1041`: `zirbana` "names the development crate of fixtures" -> `zirbana` names the Rust declaring package, which holds fixtures
- `DESIGN.md:1051, 1059`: `codegen` names `types` and `catalog` -> `codegen` names `document`, whose catalog modules state the types
- DESIGN 05.5 row [03]: the Python build backends and where each places its app file -> one form per backend, by DS1's pair

### [02.4]-[DS2]

- `DESIGN.md:1069-1088`: 17 categories, missing flags, vector, authorization, sandboxes, gateways, audit, search, rotation, egress
  - Also time series, API gateway, change capture, MQTT ingress -> a row per BRIEF [07] category, or the request that covers it
- `DESIGN.md:1092`: "Search is no category" -> search is a category, PostgreSQL with `pg_textsearch` its default
- `DESIGN.md:1125-1129`: `interface` names `types` traits drivers implement -> owners of the settled tree
  - Backup, restore, and upgrade are typed operations of the form's contract in `plan`, carried out by the system crate
- `DESIGN.md:1162, 1168`: form data and credentials "of `providers`" -> the vendor module of `integrations/vendors`, no "provider"
- `DESIGN.md:1172-1182, 1622-1623`: five hosted forms, every other category refused -> hosted forms as capability matrix rows
  - Refusals hold only where no matrix vendor serves the category's contract, and it names that fact
- `DESIGN.md:1211-1212`: `spelled(owner, category)` of `resolver` -> the spelling function's owner in the settled tree
- `DESIGN.md:1229`: the share procedure as a `match` of `drivers::share` -> a share is a resource kind of the graph
  - Its procedure sits with its member in `reconciliation/shares`
- `DESIGN.md:1237, 1762-1772`: S3 calls through `hyper` presigned by `rusty-s3`, `aws-sigv4` refused -> `aws-sdk-s3`
  - SeaweedFS IAM goes through SDK request customization, and the `rusty-s3`, `hyper`, and `md-5` reasoning leaves
- `DESIGN.md:1277, 1307, 1506-1507, 1584, 1659, 1671`: roles of planner and drivers -> `plan` decides, the system crate acts
- `DESIGN.md:1530-1533`: keeps the patched pgschema build until a release maps PostgreSQL 19, which stands
- `DESIGN.md:1773, 1781-1783`: R2 options named by Terraform resource types -> the Cloudflare API operations of its generated client

### [02.5]-[DS3]

- `DESIGN.md:1870-1886`: the work schema read by `include_str!` with no crate edge, versioned by `postgres.version` -> SQLx migrations
  - Worker's one installer runs them on a direct connection, the engine calls it through a crate edge, `DriverError` leaves
- `DESIGN.md:1882, 2247`: compatibility from `zirbana.self`'s version -> from the migrator's applied versions, checked again on reconnect
- `DESIGN.md:2010, 2027-2028, 2034`: a `conflict` row retired like a duplicate -> a parked outcome that stays unacknowledged and alerts
  - Sends are fingerprinted by PostgreSQL's digest over normalized values, and transfer waits while a restore runs
- `DESIGN.md:2056, 2062-2081`: the group's token is every entry's delivery -> a delivery token per entry attempt under the group lease
- `DESIGN.md:2131`: "Outside the first spec" -> outside the scope
- `DESIGN.md:2181, 2221-2225`: worker messages "refuse no list in their place" beside STANDARD's `Strict` -> one strict decode boundary
- `DESIGN.md:2229, 2240, 2256`: one open poll, one store call at a time -> batched conditional renew and complete statements
  - Each returns a per-delivery outcome under a bounded wait, and the poll reserves capacity until the handler settles
- `DESIGN.md:2237`: a `ZW001` answer leaves the handler running -> a lost lease cancels it and refuses later context calls
- `DESIGN.md:2316`: Node and .NET leave a suspended handler pending forever -> each language's structured cancellation unwinds it

### [02.6]-[DS4]

- `DESIGN.md:2443` against `:3348`: the telemetry instance with and without a network of its own -> one statement, the code's
- `DESIGN.md:2600-2605`: engine records post OTLP over `hyper` -> `opentelemetry-proto` log messages through `reqwest`
- `DESIGN.md:2605`: no span until `opentelemetry_sdk` takes `rand` 0.10 -> the span form decided now, with its ledger row
- `DESIGN.md:4061`: "the engine's own OTLP encoder" -> the crate that encodes and sends OTLP log records, with its ledger row

### [02.7]-[DS5]

- `DESIGN.md:726-735`: ten vendor-module rows -> the capability matrix's vendor modules, each with its builders
- `DESIGN.md:741-742`: known names "data of its file in `providers`" -> data of the vendor's module, refreshed by `cargo xtask bump`
- `DESIGN.md:746-747`: `server` maps to `digitalocean_droplet` -> the Droplet create request of DigitalOcean's generated client
- `DESIGN.md:755`: first-boot fields "under `ignore_changes`" -> `user_data` is creation-only lifecycle data of the Droplet kind
- `DESIGN.md:761-762`: Hostinger's provider facts -> its API facts (no delete, prepaid create) as the reason it is an owned machine
- `DESIGN.md:763`: `ZoneId` "in `types`" -> `ZoneId` in `document`
- `DESIGN.md:764-765`: accounts "through `cloudflare_accounts`" -> the Cloudflare client's account list
- `DESIGN.md:774-785`: vendor trials on `tofu validate` and `tofu plan` -> one kind end to end per lifecycle source
  - Create, `NoOp`, drift, replace, import, delete, interrupted create, matrix-filtered generation, `cargo deny`, both musl links
- `DESIGN.md:2696`: "the resolver refuses" -> the refusal named by the rule's owner
- `DESIGN.md:2698-2706`: under `'cluster'` the engine writes placement for the scheduler -> one requirements model
  - Kubernetes places, stateful bindings keep their node selector, and the engine records the node as observed
- `DESIGN.md:2760`: "no Tailscale resource creates a tailnet" -> Tailscale's API creates no tailnet
- `DESIGN.md:2789`: "`tailscale_acl` does not enter" -> delete; `:2784-2788` state the policy write
- `DESIGN.md:2855`: `responseCache` "outside the first build" -> in scope, its form per member
- `DESIGN.md:2920`: `hooks` "which Stripe alone reads" -> hosts only vendors read are derived, `hooks` for the relay
- `DESIGN.md:2959-2965`: self-hosted edge and `cloudflare.tunnel()` alone -> a row per hosted edge form the matrix names
- `DESIGN.md:3024`: rented machines "through their vendor's provider" -> vendor resource kinds of the graph over the vendor's client
- `DESIGN.md:3031`: jurisdiction mapping "in `providers`" -> the mapping its vendor module holds
- `DESIGN.md:3042`: firewall "a resource of its vendor's provider" -> a firewall kind of the vendor module in the machine's chain
- `DESIGN.md:3046-3048`: `ForceNew` and `ignore_changes` as sources -> create-only inputs, DigitalOcean's own API behavior as the fact
- `DESIGN.md:3135, 3142`: "the cluster driver's record", one field manager -> the `kubernetes` crate's record
  - Server-side apply runs under Zirbana's stable field manager without forced ownership, with dry-run and preconditions
- `DESIGN.md:3538` against `SHAPE.md:496`: `attempts` under a cluster -> SHAPE's refusal joins 18.3, and 18.2 row [12] leaves
- `DESIGN.md:3560-3567` against `SHAPE.md:496`: `restart` and `stop.signal` under `'cluster'` -> one form read from Kubernetes 1.37
- `ready-probes.md` 04.8: the kubelet probe mapping (`httpGet` 200 to 399, startup timing, `ContainersReady`) -> `cluster.md`

### [02.8]-[DS6]

- `DESIGN.md:3180, 3266, 3413`: "Docker driver" and "the planner" -> the `docker` crate judges its own reads, `plan` holds the diff
- `DESIGN.md:3217` against the old PLAN: `systemctl cat docker.socket` exits 1 with no unit -> a trial on a host booted without systemd
- `DESIGN.md:3232`: "`LIMA` of `crates/drivers/src/docker/guest.rs`" -> pinned by version and published SHA-256 in the engine
- `DESIGN.md:3235-3238`: fetch follows 10 redirects and writes by the store -> `reqwest`'s redirect policy, SHA-256, atomic replace
- `DESIGN.md:3348`: the telemetry instance's network, with DS4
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
- `DESIGN.md:3966` against `:880`: the engine folder and `emit`, with DS1
- DESIGN 19.6: deleting `/var/lib/zirbana` leaves the system timer running when the engine copy sits at `/usr/local/sbin/zirbana`
- DESIGN 19.3: `tend`'s property list holds no `RunAtLoad`, which the section states always true
- DESIGN 17.8: no line states `plan-placed`'s "running its base's entry continuously", `to container:search`, or its JSON nulls
- `DESIGN.md:4084-4099`: the store draws loopback ports -> the `docker` crate draws and checks them, the backend's record keeps them
- `DESIGN.md:4130-4133, 4323-4329`: attach records kept by hand per language -> records of the interface description, clients generated
- `DESIGN.md:4134-4135`: session logic "in `planner::session`" -> the `session` crate of `interface`, and the test-reach sentence goes
- `DESIGN.md:4221`: identity takes no fixture, and `kv`, `clickhouse`, `mail`, `flags` have none -> every request takes a fixture
- `DESIGN.md:4280`: names "from the planner's names" -> from the names the plan gives a part's objects, their `Address`

### [02.9]-[DS7]

- `DESIGN.md:4354`: the state bucket made outside every unit -> a stable identity, recovery by the vendor's documented operation
- `DESIGN.md:4361`: stored row [01] "OpenTofu state of each unit" -> each vendor object's record
  - Physical identity, ownership claim, last-applied fields or fingerprint, and dependency edges, removed objects included
- `DESIGN.md:4368`: Docker objects, daemons, shares, cluster objects never stored -> minimal last-applied fields, with no full mirror
- `DESIGN.md:4375-4380` against `:4520, 4962, 4978`: a "repository unit" no table holds -> `repository` joins the units and `:4442`
- `DESIGN.md:4383-4388`: OpenTofu's backend, `tainted`, and its key provider -> the unit journal, sealing by `age` alone
  - One manifest per unit holds holder, generation, journal head, checkpoint, and each entry its request identity and outcome
- `DESIGN.md:4393-4396`: the file-form record holds loopback port draws -> they leave for the `docker` crate's kept draw
- `DESIGN.md:4407-4413`: `state.age` as OpenTofu state, no manifest or journal -> one object table under each unit, `releases/` included
- `DESIGN.md:4429, 5173`: "the backend's unit" -> `account`
- `DESIGN.md:4444, 4994`: lock takeover stated twice -> once in 22.4, raising the generation and treating open entries as unresolved
- `DESIGN.md:4450`: a lost response unresolved by no rule -> unresolved, never failed; a retry only on the vendor's recovery evidence
- `DESIGN.md:4455`: `Generated` "in `types`" -> in `state`
- `DESIGN.md:4485, 4536, 4546`: credentials under "the variable names its provider reads" -> one name, the vendor client's own
- `DESIGN.md:4519-4522, 4962, 4969-4972`: `doppler_service_token`, `github_actions_secret` -> Zirbana's own clients, stated once in 24.3
  - GitHub's client seals each secret with the repository's public key, and the Doppler client makes each service token
- `DESIGN.md:4521-4522, 4971-4972`: choices argued from free plan tiers -> each form argued on its merits
- `DESIGN.md:4541, 4543`: alternative variable sets for DigitalOcean and for Tailscale -> one credential form per vendor
- `DESIGN.md:4549-4550, 4983-4985`: the GitHub App manifest flow stated twice -> once, in 24.3
- `DESIGN.md:4570, 4757-4799, 4805, 4863`: Dockerfile text sent to `dockerfile.v0` -> a typed build plan written as LLB
- `DESIGN.md:4855-4859, 5089-5090`: the CI build cache stated in 23.5 and 24.8 -> once, in 23.5
- `DESIGN.md:4888`: "`planner` builds and plans it" -> the tunnelled registry is a container object owned by `docker`
- `DESIGN.md:4911`: units applied in a fixed order -> one operation graph across units, the `account` lock taken first
- `DESIGN.md:4913`: a failed apply stops its unit -> a failed operation blocks its dependents alone, and every failure is reported
- `DESIGN.md:4924`: drift read from "vendor resources in state" -> live configuration through each client against last-applied values
- `DESIGN.md:4953`: `crates/catalog/src/actions.pin`, which the tree lacks -> the action pins as work of the workflow writer
- `DESIGN.md:4989-4994`: release operations as a second journal -> operations of the plan graph, journaled once
- `DESIGN.md:5026, 5300`: archives and transfers through `rusty-s3` and `hyper` -> `aws-sdk-s3` with typed conditional calls
- `DESIGN.md:5080`: drift issue from `tofu plan -json` -> each object whose cause is `Drifted`, with its paths
- `DESIGN.md:5113`: served majors "through its provider" -> from the vendor's API through its generated client
- `DESIGN.md:5199, 5215, 5217`: "Supervisor driver", "each member's driver" -> the owning system crate or member module
- `DESIGN.md:5368-5387` against `SHAPE.md:606-618`: `delete <name>` and `delete <instance>` -> one argument word, with B1
- `DESIGN.md:5376` against `SHAPE.md:613`: `generate` writes the workflow file alone -> the workflow file and `actions.lock`
- `DESIGN.md:5404-5420`: plan rows as Docker and daemon acts -> each object's `Address`, `Action`, and `Cause`, vendor objects included
- `DESIGN.md:5434-5436`: one global `--parallel` of `available_parallelism` -> a bound per endpoint, a vendor's rate apart
- `DESIGN.md:5451-5463`: no exit for an unresolved vendor operation -> a stop naming the address and its evidence, with its code

### [02.10]-[B4]

- `README.md:3`: "a whole backend" -> BRIEF's opening sentence: backend and infrastructure, one tool in place of those a company combines
- `README.md:3`: "background processes" -> daemons
- `README.md:5`: "`docs/ARCHITECTURE.md` section 06" -> the tree by its section title, and `docs/design/`
- `CLAUDE.md:31`: the `docs/DESIGN.md` row -> `docs/design/`, one file per subject at the same rank
