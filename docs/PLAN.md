# [PLAN]

Zirbana's phases, what each built, and the slices each open phase still owes.

## [01]-[PHASES]

Phases in build order, each Landed, Open with slices owed, or Ahead with no slice cut:

| [INDEX] | [PHASE]                   | [BUILDS]                                                                                   | [STANDING] |
| :-----: | :------------------------ | :----------------------------------------------------------------------------------------- | :--------: |
|  [01]   | [00] Tooling              | Toolchain, lints, bans, gate, metrics test                                                 |   Landed   |
|  [02]   | [01] Envelope             | Document envelope, names, refusal, decode refusing each field at its path                  |   Landed   |
|  [03]   | [02] Description          | Entry point, `emit`, `zirbana.schema.json`, TypeScript and Python builders                 |   Landed   |
|  [04]   | [03] Shapes               | Container, daemon, app, environment, and vendor shapes with ids and references             |   Landed   |
|  [05]   | [04] Catalog and resolver | Member interface, four members as data, form choice, placement, refusals                   |   Landed   |
|  [06]   | [05] This computer        | Docker driver, Lima guest, labels and hash, lifetimes, supervisor, session process, `tend` |   Landed   |
|  [07]   | [06] Parts                | PostgreSQL, Valkey, SeaweedFS, shares, `up`, `exec`, fixtures, each language's app file    |    Open    |
|  [08]   | [R] Reshape               | Backend `network` and `forms`, `place`, `label`, process fields, new requests, placement   |    Open    |
|  [09]   | [07] One machine          | Store bucket, SSH, baseline, images, registry, vendors, parts, proxy, releases, backups    |    Open    |
|  [10]   | [O] Observation           | Act records, Collector, telemetry stores, rules, dashboards, alerts, probes, reading       |    Open    |
|  [11]   | [08] Delivery             | Workflow file, releases, rollback, restore, previews, drift, cost, runner, own publish     |    Open    |
|  [12]   | [I] Integrations          | Relay, identity, mail, vendor events, outbound webhooks, push                              |    Open    |
|  [13]   | [09] Acts and MCP         | Sandbox, remaining acts, MCP tools                                                         |   Ahead    |
|  [14]   | [10] Breadth              | C# and Rust declaring, second members, hosted forms, major upgrades                        |   Ahead    |
|  [15]   | [11] Cluster              | K3s baseline, cluster driver, cluster form of each member                                  |   Ahead    |
|  [16]   | [12] Regions and cells    | One environment over locations, a cell per jurisdiction, sends between environments        |   Ahead    |
|  [17]   | [13] GPUs and models      | GPU machines, `gpus` placement, model serving, inference gateway                           |   Ahead    |
|  [18]   | [W1] Worker decisions     | Retry, lease schedule, dead-lettering, cron, shutdown order, message format                |   Landed   |
|  [19]   | [W2] Worker core          | Memory and PostgreSQL stores: work schema, leases, fences, steps, stream log, retention    |    Open    |
|  [20]   | [W3] Worker surfaces      | Rust API, C interface, Node, Python, and .NET bindings                                     |    Open    |

## [02]-[OWED]

Each open phase's owed slices in build order. A `[READS]` cell names a file of `docs/research` and its section. Research files and the lists below name decisions, drafted rows, and trials by the numbers of `docs/DESIGN.md` section 16 and `docs/ARCHITECTURE.md` section 09 as Git tag `design-log` holds them, and section [02.10] states each trial still owed.

### [02.1]-[PARTS]

Phase [06], whose PostgreSQL fixture and TypeScript fixture client landed:

| [INDEX] | [SLICE]            | [BUILDS]                                                                           | [READS]                  |
| :-----: | :----------------- | :--------------------------------------------------------------------------------- | :----------------------- |
|  [01]   | S8 bucket options  | Named bucket, `public`, `expire`, `lock`, one CORS rule, abort and lifecycle rules | `bucket-options.md` 08   |
|  [02]   | S10 public address | `PUBLIC_URL` in each language's record of a public bucket                          | `bucket-options.md` 08   |
|  [03]   | `kv()` server      | Valkey server per `kv()` request, `maxmemory` drawn from its machine's memory      | `work-model.md` 09       |
|  [04]   | Queue records      | `STORE`, `URL`, `NAME`, `RETENTION` of each queue and stream under `up` and `exec` | `work-model.md` 09       |
|  [05]   | Mover under `up`   | Mover as a derived process of `up`                                                 | `work-model.md` 09       |
|  [06]   | S12 other fixtures | Fixtures of every other category, a queue's naming its scope's database copy       | `phase-06-plan.md` 04.12 |
|  [07]   | S12 Python client  | Python client of the session process's fixtures                                    | `accessors-python.md` 08 |
|  [08]   | S12 C# client      | C# client of the session process's fixtures                                        | `accessors-csharp.md` 06 |
|  [09]   | S12 Rust client    | Rust client of the session process's fixtures                                      | `accessors-rust.md` 08   |

Before each slice:
- [01] -> `bucket-options.md` rows [new-1] to [new-9] written in place of decisions [466] and [468], and that file's SeaweedFS trials run
- [02] -> [01], whose bucket form its record reads
- [03] -> Phase [R] slice [02], whose recorded placement holds the machine's memory
- [04] -> Owner's choice of which database's address a sender holding several names for one queue receives
- [05] -> Phase [W2] slice [01], the mover's program it starts
- [06] -> [04], whose record values its queue and stream fixtures answer
- [08] -> Owner's choice of how a fixture finds its structure folder under `dotnet test`, which runs in its build output

### [02.2]-[RESHAPE]

Phase [R]:

| [INDEX] | [SLICE]             | [BUILDS]                                                                                  | [READS]               |
| :-----: | :------------------ | :---------------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | Resolver slots      | Slots, placement from recorded values, `main` as a derived instance's name, derived moves | `shape-whole.md` 08   |
|  [02]   | Derived placement   | Placement by stated resources and recorded state, replacing `Several` and `Copies`        | `growth.md` 03.1      |
|  [03]   | Read-only role      | Role of its own behind `READ_URL`, every transaction read-only                            | `shape-whole.md` 02.7 |
|  [04]   | Self-hosted secrets | Records in the state bucket sealed by age to each operator's key and CI's key             | `shape-whole.md` 03.1 |

### [02.3]-[ONE_MACHINE]

Phase [07]:

| [INDEX] | [SLICE]            | [BUILDS]                                                                              | [READS]                   |
| :-----: | :----------------- | :------------------------------------------------------------------------------------ | :------------------------ |
|  [01]   | S4 Capacity        | Rented machine by `tofu` from Terraform JSON, owned machine by `ssh`, DNS records     | `phase-07-plan.md` 04.4   |
|  [02]   | S5 Units and plan  | Units of a named environment, one plan over `tofu`, Docker, and supervisors           | `phase-07-plan.md` 04.5   |
|  [03]   | Operational values | Each part's operating limit as a stated field or a value the engine derives           | `connection-bounds.md` 07 |
|  [04]   | S18 Tailnet join   | Machines and their container subnets on the tailnet, its grants and SSH rules         | `phase-07-plan.md` 07     |
|  [05]   | S19 Names          | CoreDNS per machine for `<instance>.part.internal` and `<process>.<app>.internal`     | `phase-07-plan.md` 07     |
|  [06]   | S11 Machine parts  | Each member's machine form, shares through a forwarded channel, memory settings       | `phase-07-plan.md` 04.11  |
|  [07]   | S12 Routes         | Traefik on every machine over every replica, DNS-01 certificates, records per machine | `phase-07-plan.md` 04.12  |
|  [08]   | S14 Structure      | `structure` diffed and applied by pgschema, a change losing data only under `allow`   | `phase-07-plan.md` 04.14  |
|  [09]   | S15 Backups        | pgBackRest archive and timed base backups, Valkey and SeaweedFS copies, restore       | `phase-07-plan.md` 04.15  |
|  [10]   | S13 Release        | Start beside, gate, switch, drain, and stop per process, release record, `once` tasks | `phase-07-plan.md` 04.13  |
|  [11]   | Image removal      | Old release images removed by `tend` from `keep.json` of the last five releases       | `phase-07-plan.md` 04.10  |
|  [12]   | S16 Acts           | `logs`, `connect`, and `exec` on a machine, a part, an app, or a daemon by name       | `phase-07-plan.md` 04.16  |
|  [13]   | S20 Moves          | Moves between machines: PostgreSQL by physical standby, Valkey by failover            | `phase-07-plan.md` 07     |
|  [14]   | Build memory       | Live case of each base's peak build memory on the smallest machine                    | `phase-07-plan.md` 05.1   |

Before each slice:
- [01] -> Phase [R] slice [01], trial [05], and `phase-07-plan.md` rows [new-6] and [new-7] written
- [02] -> [01] and phase [R] slice [01]
- [03] -> `connection-bounds.md` section 07 written, and a decision for each other limit the owner refused as an engine constant
- [04] -> [01]'s backend unit, trial [19] of `phase-07-plan.md` section 05.1, and that file's row [new-8] written
- [05] -> Phase [R] slice [01], whose names each answer resolves
- [06] -> [03], [05], phase [R] slices [01] and [02], phase [O] slices [02] and [03], and `phase-07-plan.md` row [new-5] written
- [07] -> [01], [05], phase [R] slices [01] and [02], and trial [22]
- [08] -> A pgschema release that accepts PostgreSQL 19, and trials [10] and [11]
- [09] -> [06], trial [21] of `phase-07-plan.md` section 05.1, and `delivery.md` row [new-7] written
- [10] -> [06], [07], [08], trial [22], `phase-07-plan.md` row [new-4], and `delivery.md` rows [new-3] and [new-6] written
- [11] -> [10], whose release records it reads
- [12] -> [06] and phase [O] slice [03], whose logs store it reads
- [13] -> [06], [09], trial [20] of `phase-07-plan.md` section 05.1, and `growth.md` row [new-13] written
- [14] -> [01], whose smallest machine it runs on

### [02.4]-[OBSERVATION]

Phase [O], whose OpenTelemetry variables under `exec`, `json-file` logs, and `exec`'s terminals landed with phase [06]:

| [INDEX] | [SLICE]              | [BUILDS]                                                                             | [READS]               |
| :-----: | :------------------- | :----------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | O1 records           | Act records and `exec` output exported as OTLP log records                           | `observation.md` 05.1 |
|  [02]   | O1 Collector         | Built Collector, its configuration per machine and for `local`, endpoints at it      | `observation.md` 05.2 |
|  [03]   | O1 instance          | VictoriaMetrics, VictoriaLogs, and VictoriaTraces as one member on a loop filesystem | `observation.md` 05.3 |
|  [04]   | O2 parts             | Each member's own telemetry                                                          | `observation.md` 04.2 |
|  [05]   | O2 rules             | `alerts` in the document and builders, rendered to PromQL, evaluated by vmalert      | `observation.md` 05.5 |
|  [06]   | O2 dashboards        | Grafana with derived dashboards                                                      | `observation.md` 05.5 |
|  [07]   | O2 zero-code         | Zero-code instrumentation layer in each base and under `exec`                        | `observation.md` 08   |
|  [08]   | O3 alerts            | Alertmanager posting to the relay's issues, silences, inhibition, and a Watchdog     | `observation.md` 05.6 |
|  [09]   | O3 probes and errors | Route probes and error tracking from records                                         | `observation.md` 08   |
|  [10]   | O3 reading           | Observation interface, `logs`, and `connect telemetry`                               | `observation.md` 05.7 |

Before each slice:
- [02] -> Trial [U17] of `observation.md` section 05.10
- [04] -> Trial [U8] of `observation.md` section 05.10
- [05] -> [03], and trials [U15] and [U21] of `observation.md` section 05.10
- [06] -> [03]
- [07] -> Trials [U9] and [U19] of `observation.md` section 05.10
- [08] -> [05], phase [I] slice [02], `shape-whole.md` row [new-11] written, and trial [U20] of `observation.md` section 05.10
- [09] -> [08], phase [07] slice [07], and trial [U7] of `observation.md` section 05.10
- [10] -> [03] and phase [07] slice [12]

### [02.5]-[DELIVERY]

Phase [08]:

| [INDEX] | [SLICE]            | [BUILDS]                                                                                | [READS]                  |
| :-----: | :----------------- | :-------------------------------------------------------------------------------------- | :----------------------- |
|  [01]   | D1 `zirbana ci`    | Event and job from GitHub's variables, one plan comment per pull request, stale check   | `phase-08-plan.md` 04.1  |
|  [02]   | D2 Workflow        | Generated workflow file, each action pinned by commit                                   | `phase-08-plan.md` 04.2  |
|  [03]   | D3 Repository unit | Repository secrets, CI's credential per environment, settings through GitHub's provider | `phase-08-plan.md` 04.3  |
|  [04]   | D4 Artifacts       | Artifacts record per tree, each image's OCI archive in its environment's backup bucket  | `phase-08-plan.md` 04.4  |
|  [05]   | D5 Operations      | Release manifests, operation records, ancestor check, resume, lock takeover             | `phase-08-plan.md` 04.5  |
|  [06]   | D6 Tasks and watch | `once` tasks with receipts, each batch watched through vmalert's alerts                 | `phase-08-plan.md` 04.6  |
|  [07]   | D7 Rollback        | `zirbana rollback`, its pin, and its `workflow_dispatch` job                            | `delivery.md` 05.3       |
|  [08]   | D8 Tests and cache | `test` of a source in its build stage's container, build cache at the code host         | `phase-08-plan.md` 04.7  |
|  [09]   | D9 Restore         | Both restore acts, a staged restore with its cutover, recovery lines and age metrics    | `phase-08-plan.md` 04.8  |
|  [10]   | D10 Maintenance    | Drift issue, tried restores, expiry                                                     | `delivery.md` 05.7       |
|  [11]   | D11 Cost           | Committed and modeled cost from vendor sizes and dated data                             | `phase-08-plan.md` 04.9  |
|  [12]   | D12 Previews       | `each` copies with instances and buckets of their own, wildcard certificate             | `delivery.md` 05.6       |
|  [13]   | D13 Runner daemon  | `github.runner()` registered and kept as a daemon                                       | `phase-08-plan.md` 04.10 |
|  [14]   | D14 Own publish    | One version, platform builds, npm, PyPI, NuGet, and crates.io, member image signed      | `phase-08-plan.md` 04.11 |

Before each slice:
- [01] -> Phase [07] slice [02], and trial [07]
- [02] -> [01], [03], and trial [03] of `delivery.md` section 05.9
- [03] -> Phase [07] slice [01]
- [04] -> Phase [07] slice [10]
- [05] -> [04], `delivery.md` row [new-3] written, and trial [02] of `delivery.md` section 05.9
- [06] -> [05], phase [O] slice [05], and trial [22]
- [07] -> [04], [05], and `delivery.md` row [new-5] written
- [08] -> [01], and trials [25] and [30]
- [09] -> Phase [07] slice [09], phase [W2] slice [01], `delivery.md` rows [new-7] and [new-8] written, and its trial
- [10] -> [09], and `delivery.md` rows [new-10] and [new-12] and `growth.md` row [new-14] written
- [11] -> Phase [07] slice [01], and `delivery.md` row [new-13] written
- [12] -> [05], phase [07] slices [06] and [07], `delivery.md` row [new-11] and `shape-whole.md` row [new-16] written, and its trial
- [13] -> [02], [03], `shape-whole.md` row [new-18] written, and its trial
- [14] -> Owner's first push of the member image, the owner's claim of each package name on its registry, and trials [01] and [17]

[09]'s trial restores a share to a time while its queue goes to another app, [12]'s holds ten copies on one 4 GB machine, and [13]'s measures a runner's idle memory. [14] also runs a musl host, Bun, a build with a runtime identifier, and one prerelease publish to each registry.

### [02.6]-[INTEGRATIONS]

Phase [I], whose `identity` request and identity and mail records landed with phase [R]:

| [INDEX] | [SLICE]             | [BUILDS]                                                                                | [READS]                |
| :-----: | :------------------ | :-------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | I1 Requests         | `mail`, `webhooks`, `push`, and vendor events requests with `events`, golden documents  | `integrations.md` 02.2 |
|  [02]   | I2 Relay            | Relay instance, worker of send queues, source of event queues, dead record              | `integrations.md` 03.1 |
|  [03]   | I3 Inbound          | Five signature schemes against each vendor's test vectors, dedup by event id, `deliver` | `integrations.md` 04.3 |
|  [04]   | I4 Mail capture     | Mailpit as default member, relay's submission through its send API, `sent`              | `integrations.md` 04.2 |
|  [05]   | I5 Stripe           | Destination per account and mode, thin events, replay by list, polling under `local`    | `integrations.md` 04.4 |
|  [06]   | I6 Resend           | Domain, records, scoped key, webhook, outcomes, receiving                               | `integrations.md` 04.2 |
|  [07]   | I7 Zitadel          | Instance, login UI, route, projects, clients, machine users, events reader, `token`     | `integrations.md` 04.1 |
|  [08]   | I8 Svix             | Member with its Valkey, forward, read-back and resend, operational events               | `integrations.md` 04.3 |
|  [09]   | I9 Push             | VAPID pair, APNs host per token, FCM quota, gone tokens                                 | `integrations.md` 04.4 |
|  [10]   | I10 Partner senders | Senders stating `ca` on hosts of their own                                              | `integrations.md` 08   |

Before each slice:
- Every slice -> `integrations.md` rows [new-1] to [new-5] and [new-8] to [new-14] written, as decisions [625] and [626] amend them
- [02] -> Phase [W2] slice [01], and phase [07] slice [06]
- [03] -> [02]
- [04] -> [02]
- [05] -> [03], phase [07] slice [07], and trial [02] of `integrations.md` section 05.3
- [06] -> [03], [04], phase [07] slice [07], and trial [01] of `integrations.md` section 05.3
- [07] -> [02], [04], phase [07] slice [07], and trials [03] and [10] of `integrations.md` section 05.3
- [08] -> [02], and trials [04] and [09] of `integrations.md` section 05.3
- [09] -> [02], and trial [05] of `integrations.md` section 05.3
- [10] -> [03] and phase [07] slice [07]

### [02.7]-[WORKER_CORE]

Phase [W2]:

| [INDEX] | [SLICE]      | [BUILDS]                                                                              | [READS]                 |
| :-----: | :----------- | :------------------------------------------------------------------------------------ | :---------------------- |
|  [01]   | Mover's loop | Program moving each outbox to its homes, then acknowledging, retiring, and sweeping   | `work-model.md` 05.2    |
|  [02]   | Stream poll  | Rust poll of a stream source: windows, per-entry counts, retry holding position, park | `stream-outcomes.md` 04 |

Before each slice:
- [01] -> A decision replacing its window of 200,000 rows with a stated or derived value
- [02] -> `stream-outcomes.md` rows [new-1] to [new-5] written, replacing decision [314]'s envelope, and a decision on its read window of 500

### [02.8]-[WORKER_SURFACES]

Phase [W3]:

| [INDEX] | [SLICE]           | [BUILDS]                                                                                 | [READS]                 |
| :-----: | :---------------- | :--------------------------------------------------------------------------------------- | :---------------------- |
|  [01]   | R2 Calls          | Step, sleep, wait, emit, and key as messages, each store holding them                    | `phase-w3-plan.md` 04.2 |
|  [02]   | R3 Rust API       | `queue`, `stream`, `schedule`, `worker`, `run`, `send`, `emit`, `install`, typed context | `phase-w3-plan.md` 03   |
|  [03]   | R4 C interface    | `worker-c` functions over JSON with callbacks, and the C# file `csbindgen` writes        | `phase-w3-plan.md` 04.3 |
|  [04]   | R5 Node binding   | Node-API class over the worker's messages, its idiomatic layer, `.d.ts`                  | `phase-w3-plan.md` 04.3 |
|  [05]   | R6 Python binding | PyO3 class with async methods, its idiomatic layer, one `abi3t` wheel                    | `phase-w3-plan.md` 04.3 |
|  [06]   | R7 .NET binding   | `Zirbana.Worker` over the C interface, `Directory.Build.props` written from `VERSION`    | `phase-w3-plan.md` 04.3 |
|  [07]   | R8 Platforms      | Trials [08] and [09] as live cases, native packages per platform, two gnu targets        | `phase-w3-plan.md` 05.2 |

Before each slice:
- [02] -> [01], a decision placing a schedule's `cron` and a stream's `from` beside `source`, and phase [W2] slice [02] for `stream`
- [04] -> [01]
- [05] -> [01]
- [06] -> [01] and [03]
- [07] -> [04], [05], and [06]

### [02.9]-[AHEAD]

Phases with no slice cut:
- [09] Acts and MCP — Sandbox, remaining acts, MCP tools over the acts and observation's reading interface
- [10] Breadth — C# and Rust declaring, nginx, hosted forms, vendor moves, Tunnel edge, jurisdiction, major upgrades, flags, analytical, rotation
- [11] Cluster — K3s baseline, derived servers, embedded registry over kept archives, Pods under the engine's record, daemons per node
- [12] Regions and cells — One environment over locations, a cell per jurisdiction, a send between environments
- [13] GPUs and models — GPU machines with CDI devices, `gpus` placement, model serving, an inference gateway

### [02.10]-[TRIALS]

Each trial runs before the slice that rests on it, as a case of `live-tests` that stays:

| [INDEX] | [TRIES]                                                                          | [SETTLES]                                          |
| :-----: | :------------------------------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | DNS record and rented machine created, drifted, corrected from generated JSON    | Engine drives `tofu`, state encrypted by root key  |
|  [02]   | OpenTofu's S3 backend with conditional locks on the store's bucket, run killed   | Unit state persists mid-run, an interrupt resumes  |
|  [03]   | `tofu validate`, `tofu plan -refresh=false` over written state, Incus stand-in   | Vendor modules tried with no account               |
|  [04]   | Cloud-config booted byte for byte on a stand-in, a unit edited, a plan seeing it | One converge path for a rented machine             |
|  [05]   | CI job joined by Tailscale's workload identity, kernel `tailscaled`, a command   | CI reaches a machine by its Tailscale SSH rule     |
|  [06]   | Queue handler by Node-API, by PyO3 at `abi3t` on both CPython 3.15 builds, by C  | One Rust core binds into Node, Python, and .NET    |
|  [07]   | Handler in each base's image, glibc and musl, amd64 and arm64                    | Each base image loads the worker's native module   |
|  [08]   | Structure diff naming a change that loses data, backup verified and restored     | Structure and backup run on 19 with built tools    |
|  [09]   | Structure folder using syntax only PostgreSQL 19 has, diffed and applied         | Structure diffs of an existing 19 database         |
|  [10]   | App replaced under Traefik's file provider under load, start beside to stop      | Releases replace with no failed request            |
|  [11]   | Peak memory of one build per base on the smallest machine                        | Each base's build fits the smallest machine        |
|  [12]   | Cold and warm `Control.Solve` per base, `type=gha` and `mode=max`, hosted runner | Builds in CI are fast with the code host's cache   |
|  [13]   | App per base built from its closure's paths alone on a large workspace           | Each base's closure holds on a large workspace     |
|  [14]   | Snapshot built by a laptop's daemon and a CI runner's over one registry cache    | Second build's `COPY` steps are cached             |
|  [15]   | Builds of one tree twice, hashes compared, digests recorded                      | Identical input compares equal                     |
|  [16]   | App stating `build` and `cache` built twice, a change elsewhere in the snapshot  | No release when nothing a build reads changed      |
|  [17]   | `valkey-cli -e ping` under `-LOADING` and `-NOAUTH`, against plain `ping`        | Valkey's probe waits on a loading or locked server |
|  [18]   | SeaweedFS started under the member's flags, no request to its telemetry host     | SeaweedFS starts closed                            |
|  [19]   | Mac restarted, slept, and woken under the Lima guest's launchd agent             | Guest outlives its agent through power events      |
|  [20]   | Job in `user/<uid>` after a restart with no login, a calendar run missed         | Jobs kept as the supervisor driver expects         |

Notes:
- Trials [08] and [09] run against the pgschema the member image builds and pgBackRest 2.60.1, and wait on no pgschema release
- Trial [17] keeps the probe half of the Valkey trial: streams moved to a PostgreSQL log, and no store needs `IFEQ`, `DELEX`, or `XNACK`
- Trials [19] and [20] are manual steps no gate can run

Order between phases:
- Until the cluster phase, a plan refuses `scheduling: 'cluster'` by name, as it refuses any form a member lacks
- Cluster phase follows single hosts: the model holds `scheduling` and per-form resources from the start, and a late cluster driver is no refactor

## [03]-[OPEN]

Open work in built code that no owed slice holds: faults, untested behavior, untried facts, owner choices, and state outside the repository.

### [03.1]-[TYPES]

- `crates/types/src/tagged.rs`: `Object<T>` and `Word<T>` stand at about 57 field sites, where one `Strict<D>` deserializer serves them all
  - Fix: `Strict<D>` wraps the `Deserializer` in `document::read`, refusing a list for a record and `{"<word>": null}` for every type
  - A trial kept `zirbana.schema.json` and every generated builder unchanged, and 23 of 25 moved tests saw a refused path one segment deeper
  - `providers` then drops `serde_with`
- `Tagged` is written by hand, since serde's derived unit variant also reads `{"<word>": null}`; a derive replaces it once serde refuses that
- `By::Postgres` and `Field::Extension(String)` in `crates/types/src/refusal.rs` name one member and its option inside `types`
  - Fix: `Field::Option(&'static str)` and `By::Member(&'static str)`, so option types stay with their member and bucket fields need no `types` edit
- `types::Form` holds vendors and is imported as `Vendor` in `crates/resolver/src/secrets.rs`
  - Fix: name it `Vendor` with `#[schemars(rename = "Form")]`, and each provider file states its builder record once
- `Os` and `Supervisor` sit in `crates/types/src/refusal.rs`; fix: move both into a `host.rs` of `types`
- `Duplicate.by` in `crates/types/src/refusal.rs` and `DocumentError::Rules` in `crates/document/src/document.rs` join text by hand
  - Fix: `NonEmptyIterator::intersperse` and `Itertools::format(", ")` write each
- `zirbana.schema.json` holds no `pattern` for `Name`, `Key`, `ZoneId`, or `Id`, so an editor accepts what decode refuses
  - Fix: `#[schemars(regex(pattern = ...))]` on each; the description reader ignores `pattern`, so builders stay unchanged
- `#[nutype]` string types each take `#[schemars(with = "String")]` at every field that holds one
  - Fix: one `JsonSchema` impl per type; a `string_schema!` macro over the seven types left `zirbana.schema.json` unchanged
- `schemars` is an unconditional dependency of `crates/{types,providers,document,catalog}`
  - Fix: a `schema` feature that `xtask` alone enables
- `schemars` enables `derive` in `[workspace.dependencies]` of `Cargo.toml`, where each member states the features it reads
- `Form::Doppler` in `crates/types/src/refusal.rs` and `crates/cli/src/commands/plan.rs` take no slug and name the project after the backend; the design has `doppler.project(name)` take a slug by position
- `CAMEL` in `crates/types/src/identity.rs` lacks `MailValues` and `IdentityValues`, which the C# file declares
- `reserved` in `crates/types/src/identity.rs` refuses app `pg` at decode; the design refuses it at check
- `Rule::Key` in `crates/types/src/refusal.rs` prints "a letter", where the key rule is ASCII letters alone

### [03.2]-[PROVIDERS]

- `CREDENTIAL` in `crates/providers/src/cloudflare.rs` accepts a global key with its email or a user service key, from which no R2 key derives
  - `r2` in `crates/store/src/bucket.rs` derives its S3 key from an API token alone, so a plan with such a set never reaches its store
  - Fix: `CREDENTIAL` is `CLOUDFLARE_API_TOKEN` alone, and the Cloudflare rows of `tests/src/secrets.rs` change with it
- `SIZES` in `crates/providers/src/digitalocean.rs` came from the public slug page `slugs.do-api.dev`, not from DigitalOcean's API
  - The list leaves out 14 GPU sizes that name no regions; once a DigitalOcean token exists, read `GET /v2/sizes?per_page=200` and rewrite it

### [03.3]-[CATALOG]

- `extensions: Vec<String>` in `crates/catalog/src/relational_database/postgres.rs` accepts a name listed twice, which the design refuses
- `Built.dockerfile` in `crates/catalog/src/lib.rs` takes `#[serde(skip, default = "postgres_dockerfile")]`, PostgreSQL's file, for any built member
  - Fix: the PostgreSQL module fills the field, or `Pin::Built` holds the decoded pin apart from its member's Dockerfile
- `major` in `crates/catalog/src/lib.rs` turns the catalog's own pin failure, `MajorError`, into a writer's `By::Catalog` refusal at resolution
- `Machine { server, pooler }` in `crates/catalog/src/lib.rs` builds PostgreSQL's two containers into the member interface
  - `Steps::pooled` and `<instance>-pgbouncer` in `crates/planner/src/docker.rs` follow it
  - A second member of several units (`pgbouncer_exporter`, Valkey Sentinel) then edits engine code where a member's data is enough
- `crates/catalog/src`: PostgreSQL's files and items sit at the crate root (`postgres.*`, `creatable`, `MAX_IDENTIFIER_LENGTH`)
  - Fix: into `relational_database/`, `seaweedfs.pin` and `rustfs.pin` into `object_storage/`, and `traefik.pin` into a `reverse_proxy/`
- `include_str!` reads six member pins (`crates/catalog/src/*.pin`) and `crates/planner/src/probe.pin`, where every other pin is a typed constant
  - Fix: each becomes a typed constant of the member or probe module that reads it
- `crates/catalog/src/zitadel.pin` pins Zitadel's server alone; the login UI's image has no pin, needed before phase [I] slice I7
- `folder_or_structure` in `crates/catalog/src/relational_database/postgres.rs` omits `{"type":"null"}`, though decode takes a null
- `closure` in `crates/catalog/src/bases/closure.rs` reads a base's closure on every build, with no cache under its manifests' tree ids
  - `docs/ARCHITECTURE.md` and `docs/DESIGN.md` state that cache
- `rolled` in `crates/catalog/src/bases/dotnet.rs` takes the newest pinned SDK under `rollForward: patch`
  - `dotnet` uses the stated version where it is present, so a feature band with two pins builds the newer
- `crates/catalog/src/bases/node.rs`: no case holds pnpm switching itself to the version `packageManager` states, and no bases case runs on a machine
- `ports` in `crates/catalog/src/lib.rs` publishes RustFS's 9000 alone, and no row of `tests/src/catalog.rs` holds RustFS's port
  - Before RustFS gains a container form, read RustFS's `--console-enable` default to learn whether its console on 9001 needs publishing
- `crates/catalog/src/key_value/valkey.rs` fixes `--maxmemory 1gb`; the design draws it from the machine's memory under a container limit
- `crates/catalog/src/object_storage/seaweedfs.rs` holds no `-metricsPort` flag
- `instance` in `crates/catalog/src/lib.rs` names the derived PostgreSQL instance `postgres`; two decisions and SHAPE say `main` (owner choice still open)
- The PgBouncer ini in `crates/catalog/src/relational_database/postgres.rs` holds no `[users]` rows and no `max_client_conn`
- `crates/catalog/src/bases/node.rs`: the pnpm version is a pinned constant, where the design reads it from `packageManager`
- `crates/catalog/src/bases/recipe.rs`: Rust builds by `cargo install --path`, where the design builds by `cargo build --release --locked`
- `crates/catalog/src/bases/rust.rs`: Cargo members come from `members` globs of `Cargo.toml`, where the design reads `Cargo.lock`

### [03.4]-[DOCUMENT]

- `Queue` in `crates/document/src/app.rs` decodes through `Stated`, whose plain `Option` fields read `null` as absent, unlike its description
  - `"retention": null` reads as absent and takes 7 days, where the description refuses it
  - `{"queue":{}}` and `{"queue":{"name":null}}` are refused, where the description admits both and types `name` and `database` as nullable
  - Fix: `serde_with::rust::unwrap_or_skip` on each field of `Stated`, as `Probe` refuses `null`, `minProperties` 1, and `name` a `String` schema
- `Shared(#[schemars(with = "Queue")] Name)` in `crates/document/src/environment.rs` lets the schema admit a nameless queue in `serves`
  - Fix: a schema struct with `name` required and `retention` optional
- `Request` in `crates/document/src/app.rs` holds no form for another app's process, so no `needs` key names one
  - `needs` gives such a key `HOST` and `PORT` of `<process>.<app>.internal`, `127.0.0.1` under `local`, and no writer prints it
  - Needed before phase [07] slice S19 resolves `<process>.<app>.internal`
- `Upload` in `crates/document/src/local.rs` takes `binary: {}` and an extra key beside `file` with no case holding either
- `crates/document/src/document.rs` is a module named for its crate; fix: fold it into `lib.rs`
- `Scope` in `crates/document/src/local.rs` is the one item `drivers` reads from `document`; in `types` it drops that dependency
- `mail()` states no default From display name or Reply-To; phase [I]'s mail decisions set both
- `Serve` in `crates/document/src/environment.rs` names a type with a verb, and no field term for an instance's served thing is chosen
- `crates/document/src/slots.rs` holds `offered`, mapping form values to categories; the design makes that `providers` data, and `offered` lets `backblaze.b2` serve app object storage, where B2 is a form of a `backup` bucket alone
- `broken` in `crates/document/src/slots.rs` refuses two forms of one category at check; the design gives that refusal to the resolver
- `answered` and `broken` in `crates/document/src/environment.rs` let a route stating `/` stand beside one stating no path
- `given` in `crates/document/src/app.rs` gives a confidential client no `SCOPES`
- `crates/document/src/app.rs`: a `files` app's sign-in client gets no `CLIENT_SECRET`

### [03.5]-[RESOLVER]

- `crates/resolver/src/parts.rs` gives every part `Keep::default()`, so a self-hosted store stops within 10 s and a checkpoint can die mid-flush
  - Fix: a stop limit per member from `catalog`; a writer's `Instance.keep.ready` is neither refused nor read over the member's own probe
  - `local` returns `Resources<Option<Id<Machine>>, Member>`, where `Resources<(), Member>` holds that no machine exists there
- `forms: ["cloudflare.r2"]` with `members: ["rustfs"]` drops `rustfs` with no refusal, and no case holds it
  - Fix: refuse a stated member whose category resolves to a vendor form as `Unhonored` of `Field::Members` by `By::Form`
- `processes` in `crates/resolver/src/processes.rs` drops `Process.entry`, `once`, `gpus`, `memory`, and `cpus`, and no code reads `entry`
- `resolve` of an apps-only document has no case asserting the containers and daemons it gives
- `crates/resolver/src/environment.rs` refuses any `'cluster'` environment whole, so no test holds the cluster step's refusals
  - A daemon no `place` row places, an `ephemeral` or `expiring` lifetime, and a machine in two environments, each under `'cluster'`
  - Write their tests before phase [11]'s tests close
- `landed` in `crates/resolver/src/parts.rs` puts every `kv()` request on one Valkey server; the design gives each request its own
- `landing` and `landed_on` in `crates/resolver/src/lib.rs` refuse several machines or copies (`By::Several`, `By::Copies`); the design places them by capacity
- `crates/resolver/src/rules.rs` lacks the refusals of a system daemon's `limits.files`
- `crates/resolver/src/parts.rs` refuses `major` on a hosted form (`By::Form`), where the design admits it
- `proxies` in `crates/resolver/src/processes.rs` places a proxy on machines a routed thing lands on alone, where the design places one on every machine
- `collided` in `crates/resolver/src/parts.rs` refuses parts that share a member port, though each container holds an address of its own
- `unhonored_by` in `crates/resolver/src/local.rs` refuses neither an ephemeral container whose `restart` is not `'never'` nor an `{ exec }` `within` under 1 ms

### [03.6]-[CODEGEN]

- `Fixtures.<Key>` of the generated C# file holds the request alone, so a C# fixture cannot build the `ZIRBANA_<KEY>_` names it returns
- `CodegenError` in `crates/codegen/src/refusal.rs` mixes the config reader's variants with the generators'
  - `Unread`, `Config`, `Project`, `Package`, `Circular`, `Above`, and `Roots` belong to `path`; fix: an error type of the config reader alone
  - The file takes the name `types` gives document refusals; fix: rename it `error.rs`
- `path` in `crates/codegen/src/typescript/resources.rs` reads every `tsconfig*.json` of the app folder and refuses any root outside it
  - An app project beside a tooling project then fails with `CodegenError::Roots`
  - Fix: count only projects whose `include` or `files` hold the app's sources, refusing by name where two of those disagree
  - Test: a fixture of an app project and a tooling project with disjoint roots, checked by `tsc -p` of each
- `docs` in `crates/codegen/src/python/builders.rs` opens a docstring with a blank line for a builder with arguments and no doc
  - Fix: `doc.and(arguments.first()).map(|_| "")`; no generated module holds such a builder today
- `typescript::builders`: generated vendor modules fail `isolatedDeclarations` with TS9016 seven times, and `kernel.ts` with TS9010
  - `packages/javascript/zirbana/src/kernel.ts` holds `export const { version } = manifest;`
- `ruff` skips the generated Python module (`extend-exclude` in `packages/python/zirbana/pyproject.toml`)
  - Its `import a.b as b` form draws I001, PLR0402, and PYI030
- `Role` in `crates/codegen/src/schema.rs` checks none of the untyped `extend("x-zirbana" = ...)` literals in four crates
  - Fix: `Role` in `types` implementing `schemars::transform::Transform`, each site `#[schemars(transform = ...)]`, the schema unchanged
- `read` in `crates/codegen/src/description/read.rs` matches maps by address (`ptr::eq`), and each generator parses the description again
  - Fix: `xtask` parses `Description` once and hands it to every generator, keyed by `(shape, field)`
- `typescript::resources` and `python::resources`: the generated `cache` doc says nothing of pub/sub, which the share's ACL grants under `PREFIX`
- `tests/fixtures` holds no tagged kind inside a union, which once failed `tsc` with TS2571 and printed a whole record in Python
  - Builders call the kernel since; one case per language shows whether the fault stands
- `crates/codegen/src/typescript/resources.rs` reads every `tsconfig*.json`

### [03.7]-[STORE]

- `drawn` in `crates/store/src/record.rs` draws SeaweedFS's admin access key id from mixed-case `Alphanumeric`
  - The admin key id is 32 uppercase letters and digits; fix: draw it from `A-Z0-9`, which `crates/drivers/src/procedure.rs` then reads
- `released` in `crates/store/src/bucket.rs` deletes a unit's lock by a plain `DELETE`, so a run that lost its lock deletes the next holder's
  - Fix: `DELETE` under `If-Match` of the `ETag` the lock's write returned; R2 and SeaweedFS answer a stale `If-Match` on `DELETE` with 412
- `record::Instance.ports` is `BTreeMap<u16, u16>`, admitting 0, where `catalog` uses `NonZero<u16>`
  - `Share.secrets` is keyed by `String`, where `Instance.secrets` is keyed by `Generated`
- `structure_hash` in `crates/store/src/record.rs` and `crates/planner/src/share.rs` each write the same length-framed hash
  - Fix: one function in `planner`, which `store` calls
- `store/src/file.rs`, `drivers/src/fetch.rs`, and `drivers/src/supervisor.rs` each stage by `NamedTempFile` and `persist`
  - Fix: one atomic write serves all three
- `StoreError::Held` in `crates/store/src/file.rs` does not name `zirbana unlock <unit>`

### [03.8]-[PLANNER]

- `crates/planner/src/folder.rs` keys deadline files by container name, and `crates/cli/src/commands/tend.rs` renews them by name
  - A container made again under that name inherits the old expired file and is removed at the next sweep
  - A recreate's `carried` never reads the file, so it stamps the label from before the renewal
  - Fix: key by container ID, remove a dead file in the same sweep, and read it at a recreate
- `host.docker.internal:host-gateway` in `crates/planner/src/docker.rs` names both gateway families on Linux once the bridge has IPv6
  - A client that tries the first address then fails against an app `exec` runs on IPv4 `0.0.0.0`
- `Plan::Placed` in `crates/planner/src/plan.rs` drops `routes: _`, so `zirbana plan <env>` prints no route
- `renewing` in `crates/planner/src/tend.rs` keeps a container with no `zirbana.time` label, so `tend` reads one `docker stats` for it
  - Fix: filter on `label(TIME).is_some()` beside `RENEW`
- `timer` in `crates/planner/src/supervisor/launchd.rs` writes no `StandardErrorPath` or `StandardOutPath`
  - `tend` logs to stderr, so under launchd every failure of a sweep is lost, where systemd's journal keeps it
  - Fix: a log file in the engine's folder through both keys, and the timer's decision names where its output goes
- `crates/planner/src/docker.rs` meets five cases no decision decides
  - A `ready.within` under Docker's 1 ms floor, refused at create, and the `<id12>_<name>` container an interrupted recreate leaves
  - A deadline handed to a container that is not expiring, a deadline holding a fraction of a second, and the order of changes in one step
- `wanted` in `crates/planner/src/docker.rs` takes `base: ContainerCreateBody`, which every caller sends as `default()`
  - `crates/cli/Cargo.toml` names `bollard-stubs` for that parameter alone
- `Plan::Local` in `crates/planner/src/plan.rs` is a struct variant, so `crates/cli/src/commands/apply.rs` holds a dead `else`
- `start_period` in `crates/planner/src/probe.rs` is built by hand from seconds and nanoseconds
  - Fix: `i64::try_from(within.as_nanos()).unwrap_or(i64::MAX)`
- `split_once('@')` splits a digest off by hand at five sites; one `split_digest` serves them
  - `catalog/src/lib.rs` `major`, `drivers/src/docker.rs` twice, `drivers/src/docker/registry.rs`, `planner/src/docker.rs`
- `"zirbana."` is spelled in `planner/src/tend.rs` and `drivers/src/tend.rs` beside `OWN` of `planner/src/supervisor.rs`
- `access`, `deadline`, `guest`, and `probe` sit at the `planner` root, apart from `drivers/src/docker/`; fix: move them into `planner/src/docker/`
- `planner/src/deadline.rs`, `drivers/src/docker/deadline.rs`, and `drivers/src/docker/removal.rs` each hold code one reader calls
- `READ_URL`: `crates/planner/src/variables.rs` sets `default_transaction_read_only=on` on the app's own role; the design gives a read-only role of its own
- `trimmed` in `crates/planner/src/tend.rs` keeps a daemon's log while a file under `daemons/` names it, where the design keeps it for a file in the supervisor folders alone
- `crates/planner/src/share.rs` uses a fixed `replicas * 4 + 2` connection limit; the design takes a role's share of its instance's capacity, with `postgres({ connections })`
- `telemetry` in `crates/planner/src/variables.rs` sets no `OTEL_EXPORTER_OTLP_ENDPOINT`, `service.version`, or `zirbana.process`, and fixes `deployment.environment.name` to `local`
- `logs()` in `crates/planner/src/docker.rs` fixes 50 MB and 5 files, where the design makes them defaults of a container field
- `carried` in `crates/planner/src/docker.rs`: a recreate copies the old label, not the renewed deadline from its file
- `installing` in `crates/planner/src/access.rs` runs `usermod` for a root login

### [03.9]-[DRIVERS]

- `tend` fails every sweep once a crash leaves a staging file in `deadlines/`
  - `crates/drivers/src/tend.rs` keeps every regular file, and `renewed` in `docker/deadline.rs` stages its `NamedTempFile` in that folder
  - `held` refuses the stray bytes as `InvalidData` and `?` ends the sweep; fix: skip names that start with `.`
- `fetched` in `crates/drivers/src/fetch.rs` sets no connect or read timeout, so a stalled TCP or TLS exchange hangs the fetch
  - `Uri::try_from(location)` also refuses a relative `Location`; fix: join it onto the current URL with `url`, already in the lockfile
  - `fetched` builds a new HTTPS client on each call, two per `prepared` of the guest; fix: build one and hand it to each fetch
- `crates/drivers/src/supervisor.rs` and `docker/access.rs` prepend `sudo` even when the process is root, so a root machine with no `sudo` fails
  - Fix: escalate only where `rustix::process::getuid()` is not root
- `crates/drivers/src/ssh.rs` stages a machine's file at the fixed `{path}.tmp`, so a crashed write leaves it and two writers race
  - Fix: stage under a `mktemp` name with a leading dot, as `supervisor.rs` does
- `carried` in `crates/drivers/src/docker/guest.rs` writes the guest's file to stdin with `?` before `child.wait()`
  - Where `limactl` exits before reading its input, the broken pipe returns first and Lima's exit status is lost; fix: wait, then report it
- `downloaded` in `crates/drivers/src/secrets.rs` maps a `DOPPLER_TOKEN` no header holds through `hyper::http::Error`, exiting 70
  - Fix: a `Header { project, config, source: InvalidHeaderValue }` variant naming the variable, mapped to exit `Config`
  - Transparent variants of `Unread` print a failure with no project or config; fix: each holds `project` and `config`
  - `Query` goes once the query is built by `form_urlencoded`'s infallible `Serializer::finish`
- `observed` in `crates/drivers/src/docker.rs` inspects each labelled container in sequence
  - Fix: `buffer_unordered` under a `NonZero` bound its caller hands in
- `crates/drivers/src/supervisor.rs` spawns `plutil -extract ExitTimeOut` at each macOS reload or removal
  - `quick-xml` in `planner/src/supervisor/launchd.rs` reads the key; a binary `bplist00` list then reads as none and takes 10 s
- `spoken` in `crates/drivers/src/supervisor.rs` joins unquoted `display()` text; `shlex::bytes::try_join` writes it
- `crates/drivers/src/supervisor.rs` reads loaded units from `list-units --plain` split on whitespace
  - Fix: `--output=json`, which prints `unit` and `load`, decoded through `serde_path_to_error`
- `crates/drivers/Cargo.toml` describes a driver as one that "reads a live system, compares, and changes it", where comparing is `planner`'s
- `crates/drivers/src/supervisor.rs` holds both supervisors; fix: `supervisor/{launchd,systemd}.rs`, as `planner/src/supervisor/` holds
- `crates/drivers/src/tend.rs`, named after a command, holds the Docker sweep and the log trim
- `crates/drivers/src/{procedure,postgres,valkey,seaweedfs}.rs` hold one share procedure under three names for one role
  - Fix: `share.rs` with `share/{postgres,valkey,seaweedfs}.rs`, mirrored in `planner`, each with `Observed`, `planned`, and `carried`
- `fetch` and `probe` are public in `crates/drivers/src/lib.rs` and `docker.rs`, with no reader outside the crate
- `PgConnectOptions` in `crates/drivers/src/postgres.rs` sets no `application_name`
- `snapshot` in `crates/drivers/src/git.rs` serves no Jujutsu workspace and no folder outside a Git repository, which the documents promise
  - The folder case needs the engine's home in `snapshot`'s signature
- `snapshot` checks no nested submodule for a remote the builder reaches, and no case fetches a submodule over `https` with no session
- `warned` in `crates/drivers/src/docker/probe.rs` and `context.rs` is read from code alone, since no live case draws a create warning
- `crates/drivers` handles the guest's answer `port is already allocated` nowhere
  - On that answer the engine removes the container left created, draws a new port, and names the replaced port
  - `crates/cli/src/commands/up.rs` handles the store's bind-time `Replaced` alone
- `crates/drivers/src/tend.rs` lacks: a run that finds its folder gone boots out its job, and every command sweeps where no supervisor runs
- `accessed` in `crates/drivers/src/docker/access.rs` reruns Docker's install script when the socket is absent though the `docker.socket` unit is installed
- `ready` in `crates/drivers/src/docker/probe.rs`: a probed container that restarts during its gate reads as exited, where the design probes again

### [03.10]-[CLI]

- `docker` in `crates/cli/src/commands/plan.rs` appends `--home` and `--path` after the given arguments in its `sg` rerun
  - `exec` takes its command as `last = true` in `crates/cli/src/main.rs`, so on Linux the rerun hands both flags to the user's command
  - Fix: place both flags before the given arguments' `--`, or set `HOME` and `PATH` in the rerun's environment, which both read
- `emit` in `crates/cli/src/commands/emit.rs` runs `await import("zirbana/definition")`, resolved upward from the working folder
  - Under `npx`, `pnpm dlx`, or a folder with no ancestor `node_modules` it fails with `ERR_MODULE_NOT_FOUND`
  - Fix: `process.env.ZIRBANA_RUNNER ?? "zirbana/definition"`, which the npm `bin` launcher sets to its own `dist/definition.js`
- `emit` cuts off with no document a definition that throws from a timer after its module evaluated (`crates/cli/tests/emit.rs` holds today's form)
- `emit` cuts off a definition that writes megabytes through a handle of its own on descriptor 2, then throws
  - libuv keeps one watcher per descriptor, so `process.stderr` starves beside the definition's own handle on it
  - A raw descriptor write after `console` ran fails with `EAGAIN` under Node alone, and a synchronous report draining pending writes lost data
  - Fix: write the report past libuv, with a drain that sees pending writes on every handle
- `emit` leaves its `zirbana-` folder in the temporary folder when an interrupt ends it, since it holds no signal handler
- `tend` takes no lock, so two sweeps rotate one log at once
  - Fix: `File::try_lock` on `<folder>/tend.lock`, exiting 0 while another sweep holds it
- `doppler_token` in `crates/cli/src/main.rs` is `Option<String>`, wrapped by `SecretString::from` at its use
  - Fix: `Option<SecretString>`, which clap's value parser takes as `From<String> + Clone + Send + Sync`
- `crates/cli/src/main.rs` holds the error type and host access
  - Fix: `error.rs` and `host.rs`, so `session` and `tend` read neither `plan` nor `main`
- `main` of `crates/cli/src/main.rs` and `execute` of `xtask/src/main.rs` restate one exit form
- `crates/cli/src/commands/plan.rs` holds helpers other commands read, where `commands.rs` holds 9 lines
- `crates/cli/src/commands/session/fixture.rs` refuses cache, kv, bucket, queue, and stream fixtures as `Unfixed`, and builds templates with `work: &[]`, so they hold no work schema
- `crates/cli/src/commands/up.rs` installs neither the engine's own copy nor the `tend` timer; `apply` and `plan` alone call `install`
- `crates/cli/src/commands/exec.rs` passes the pseudo-terminal bytes through and exports no OTLP log record
- `crates/cli/src/main.rs`: `Verbosity<WarnLevel>` still logs errors under `-q` and is silent under `-qq` alone; the design has `-q` print nothing

### [03.11]-[SECRET_STORE]

- `secrets` in `crates/resolver/src/secrets.rs` lets an app's `secret()` named `rootKey` or `machine<Name>Key` take an engine key
  - Its variable equals `ZIRBANA_ROOT_KEY` or `ZIRBANA_MACHINE_<NAME>_KEY`, both spelled inline, and the check in `document` looks inside one app
  - Fix: `ROOT_KEY` and `machine_key` in `document` beside `variable`, and a check refusing a secret whose variable equals either
- `secrets` writes the bucket-to-credential map twice, in `bucket` and in `forms`
  - Fix: `impl From<&Bucket> for zirbana_types::Form` in `document`, one closure over it, read by `parts.rs` too
- `secrets` accepts `backblaze.b2` in the backend's `forms` and asks its credential, where B2 is a form of a `backup` bucket alone
  - `secrets` maps `Vendor::Backblaze` in `credentials`, and `tests/src/secrets.rs` holds `backblaze.b2` in two `forms` cases
- `Plan::Placed` has no test as JSON: `plan production --json` in `crates/cli/tests/plan.rs` asserts the token refusal alone
  - Fix: `live-tests/tests/plan_reads_the_secret_store.rs` also runs `plan production --json` with every secret held, asserting whole stderr

### [03.12]-[WORKER]

- `pool` in `crates/worker/src/postgres.rs` keeps in `POOLS` a pool made on the runtime current at its first open
  - A process that drops that runtime and opens again on another holds a pool bound to the dropped one
- `crates/worker/src/task.rs` answers a store failure it holds even after the store recovers
- `crates/worker/src/task.rs` loses work a reply dropped mid-send hands back, and no test interleaves that race
- `Lease` in `crates/worker/src/postgres.sql` reads `zirbana.job` by `visible_at` with no floor
  - Under a 140 s held snapshot pgmq's form fell to 35 batches a second, where a read from a floor at the first live id held 279 to 294
  - Phase [W2] decides whether the lease reads past a floor kept in a sequence
- `Open`, `Source`, `Message`, `Envelope`, `Poll`, and `Reason` sit in `crates/worker/src/decisions.rs`
  - Fix: split them into `messages.rs`, re-exported from `lib.rs` as before
- `crates/worker/tests/decisions.proptest-regressions` stays tracked, though `.cargo/config.toml` sets `PROPTEST_DISABLE_FAILURE_PERSISTENCE`
  - Its seed is a pinned case already; fix: delete the file
- `crates/worker/src/postgres.sql`, `zirbana.send` and `zirbana.emit`: the outbox digest covers message, key, and headers; the design digests the message alone
- `crates/worker/src/memory.rs`: dead work stays in a list with no retention; the design keeps it dead for its queue's `retention` in every store
- `crates/worker/src/memory.rs`: `enqueued` keeps nanoseconds; every store keeps microseconds
- `crates/worker/src/decisions.rs`, `Cron::from_str`: `0,,5` reads as `0,5` where the design refuses it

### [03.13]-[ERROR_TYPES]

- `docs/ARCHITECTURE.md` gives each crate one error type, and four crates hold several
  - `drivers`: `DriverError`, `Unread`, `MachineError`, `ShareError`, `Unbuilt`, `Unsnapped`, `Unmet`, `JobError`, `Unfetched`, `Unready`
  - `planner`: `Unplanned`, `RenewalError`, `ParseStatusError`, `HeldError`, `PartError`, `Unregrouped`
  - `catalog`: `MajorError` and `ClosureError`, read outside by `live-tests/tests/bases_build_an_app.rs`
  - `io::Error` is fabricated in `planner/src/guest.rs`, `supervisor.rs` twice, and `supervisor/systemd.rs`
  - Fix: one enum per crate in its `error.rs`, forwarding variants gone, the exit map of `crates/cli/src/main.rs` shrunk with it
- `#[error]` strings call `fmt::from_fn` closures where `thiserror`'s `#[error(fmt = <path>)]` calls a function with the fields
  - `types/src/refusal.rs`, `store/src/file.rs`, `cli/src/main.rs` twice, `document/src/document.rs`, `planner/src/docker.rs`, `xtask/src/lib.rs`

### [03.14]-[DECLARING_PACKAGES]

- `app` in the generated TypeScript builders attaches process references once the app is built
  - Two modules importing each other's app fail with `ReferenceError`, where a reference's identity must not depend on its target being built
- `Row` in `packages/python/zirbana/python/zirbana/_kernel.py`, a plain `dict`, drops a process row's call site
  - `app` wraps each process row in `Row`, and `site` sits on `_Written` alone, so a refusal names no line of a process row in Python
  - TypeScript keeps the site, since the spread in `attach` of `kernel.ts` copies the `[called]` symbol; fix: `Row` keeps the row's `site`
- `python/zirbana/definition.py` reads `sys.argv[1]` unguarded, so no file named raises `IndexError`
  - Fix: exit with a sentence naming the missing definition, as `packages/javascript/zirbana/src/definition.ts` does
- `placed` in `packages/javascript/zirbana/src/definition.ts` takes a frame at line `0`, and `emit` then drops the whole map
  - `emit` logs the unreadable map at debug level and uses none, so the refusal names no line; fix: the `find` takes a line above `0` alone
- `pytest` builds the maturin binary only to read `metadata.version` in `_kernel.py`
  - Fix: `xtask` writes `_generated/_version.py`, `pythonpath = ["python"]`, and the gate runs `uv run --only-group dev`
  - `cache-keys` on `../../../Cargo.toml` in `pyproject.toml` then goes
- `fixture` in `packages/javascript/zirbana/src/test.ts` returns `AsyncDisposable` alone
  - No decision states whether `zirbana/test` exports a helper for Vitest 5's `test.extend` with a scope; decide it with the S12 client tests
- `pnpm-workspace.yaml` holds `minimumReleaseAgeExclude` `@types/node@26.6.7`, which goes once `pnpm install` stops adding it back

### [03.15]-[TESTS]

- `tests/fixtures/environment-production` gives `instance:jobs` a `serves` naming queue `uploads`, which resolution refuses by `By::Homed`
  - A queue's home is its receiving app's database; `tests/src/placement.rs` strips that entry from the golden by `.replace`
  - Fix: drop the queue from the golden, and give the placement test a fixture document of its own
- `crates/cli/tests/emit.rs` sets `ZIRBANA_JOBS_URL` to database `/queue`, where a queue's home is its receiving app's database
- `crates/codegen/tests/builders.rs`, `xtask/tests/check.rs`, and `mod tests` of `xtask/src/main.rs` sit outside `tests/src`
  - Fix: `builders.rs` into `tests/src/builders.rs`, and `execute` into the xtask library with its tests in `tests/src/xtask.rs`
  - `crates/cli/tests` builds five test binaries: `emit`, `exec`, `plan`, `session`, and `tend`
- `tests/fixtures/{app,portfolio}` name app files two ways: `resources.ts` and `resources.py` beside `Zirbana.g.cs` and `backend/mod.rs`
  - Fix: `resources.cs` and `resources.rs` in `tests/fixtures/{app,portfolio}`, `resources-*.cs`, and the readers in `tests/src/resources.rs`
- `tests/fixtures` mixes case folders with flat `bases-*`, `store-*.json`, and `resources-secret.*` files
  - Fix: `definitions/<case>/`, `bases/`, `resources/<case>/`, and `store/`, with discovery in `crates/cli/tests/emit.rs` and `test_fixtures.py`
- `packages/python/zirbana/tests/test_fixtures.py` runs `ty` inside pytest, where TypeScript's check is a gate line
  - Fix: `ty` as a gate line configured through `[tool.ty.src]`, and that test deleted
  - `mise.toml`'s comment says pytest runs each fixture definition against its golden; `crates/cli/tests/emit.rs` does that
  - `crates/codegen/tests/builders.rs` starts Python through `uv run` and `python -m ty`, where `test_fixtures.py` calls the `ty` binary
- `ran` in `tests/src/resources.rs` ignores Node's exit status and prints a throw as output
  - A case whose wanted text equals a thrown message holds either way; fix: return the status and tell a throw from a return
- `portfolio` in `tests/src/resources.rs` takes each need's properties from `interface(category)`, the code under test
  - Fix: spell each category's properties in the test, and give `portfolio/server.ts` cases for a wrong `store` literal and `Process` fields
- `tests/src/store.rs` holds no case that `drawn` draws nothing from the random source for secrets already held
  - Fix: compare the source after `drawn` of a full record against a control generator, as the refusal case does
- `structure_hash` has no case moving bytes across the boundary between two files' contents, only from a name into its file
- `ported` in `crates/store/src/record.rs` keeps its listeners bound until every port is drawn, and no case holds it
- `every_container_resolves_alike_on_a_mac_and_on_linux` in `tests/src/resolver.rs` holds for a constant resolver
  - Fix: check each case against an expected placement built from the decisions
- `request_is_identified_by_its_owner` in `tests/src/catalog.rs` calls no catalog or resolver code; fix: move it beside the identity tests
- `tests/src/catalog.rs` filters property inputs by `.prop_filter`, where generated inputs build only valid values
- `planned_sync` in `tests/src/supervisor.rs` filters `Status::Unloaded` out, so no case hands `plan` an unloaded unit inside the loaded map
- `tests/src/tend.rs` lacks a label past by 1 ns, a listing with no `created`, and one holding `RENEW="none"`
  - Repeated `[X-Zirbana]` sections and `LogsMaxSize=0` beside a positive limit have no case either
- `idle` in `crates/cli/src/commands/session.rs` holds `at <= now`, and the true cases of `tests/src/session.rs` read the quiet instant alone
  - Fix: a true case one nanosecond past the quiet instant
- `MetricsError::Parse` of `tests/src/metrics.rs` has no case: a walk refusing an unparsable `.rs` file
  - Fix: a walk over a temporary crate holding an unparsable file, matching `MetricsError::Parse` at its path
- `counted` in `tests/src/metrics.rs` counts with `str::lines`, and no case counts a last line with no newline or a file of blank lines alone
- `crates_reach_no_crate_their_direction_refuses` in `tests/src/metrics.rs` runs on the live graph alone
  - Fix: a fixture graph whose normal and build edges are followed and dev edge skipped, and one where `resolver` links a driver crate
- `tests/src/metrics.rs` tests its own helpers (`walk_reaches_each_crate_linked_from_its_root`, `walk_refuses_an_ignore_file_it_cannot_read`)
  - `const HELD` and the top-level `reached` serve those tests alone
  - The file holds the metrics snapshot and the purity and direction rules together
- `tests/src/metrics.rs` leaves out of its I/O list `flate2`, `rusty-s3`, and `tracing`
- `docker` in `tests/src/guest.rs` maps `Some(0)` to `None` by `NonZero::new`
  - Fix: the helper takes `Option<NonZero<_>>`, so a zero is a value the case writes or a compile error
- `xtask/tests/check.rs` compares the schema file to `schema_for!` of the code under test, and checks builders by `.contains`
  - Fix: goldens for both files
- `xtask` run with no subcommand, which exits `ExitCode::Usage`, has no case
- `crates/cli/tests/emit.rs` holds about 50 cases of five behaviors in one test, and checks every fixture's golden in one test
  - Fix: one function per behavior, and one case per fixture folder through rstest `#[files]`
  - `printed` reads undecodable stdout as `None` by `.ok()`
- `crates/cli/tests/session.rs` waits on real time: a 200 ms sleep, and waits of 2 s and 10 s
  - `.config/nextest.toml` lets the binary run 12 s; fix: a grace the test states, read by the session in place of the fixed wait
- `tests/src/supervisor.rs` reads `fixtures/daemon-*` through `#[files(...)]`, a glob expanded when the file compiles
  - A new fixture folder is missed until `supervisor.rs` recompiles; fix: read the folders at run time, as `crates/cli/tests/emit.rs` does
- `proptest!` blocks in 18 test files hold functions the census counts nowhere
  - Fix: `"attr-macro"` in `proptest`'s features in `Cargo.toml`, and each block as `#[proptest]` functions
- `tests/src` and `crates/*/tests` hold cases of crate behavior in place of the engine's; fix: delete them
  - JCS UTF-16 rows and the sha2 and hex property of `tests/src/docker.rs`, croner's cron property and `IllegalCharacters` row in `worker/tests`
  - `quick-xml` escape rows of `tests/src/supervisor.rs`, `jiff` grammar rows of `tests/src/local.rs`, clap's `mistyped_command` of `emit.rs`
- `tests/src` and `live-tests/tests` repeat helpers across files
  - `fn holding` in `tests/src/docker.rs` and `tests/src/parts.rs`; `PASSWORD` in `tests/src/members.rs` and `tests/src/parts.rs`
  - 14 files of `live-tests/tests` spell the busybox pin, which `live-tests/tests/support.rs` does not hold
  - `TEND_AGENT` sits inline in a test body of `tests/src/supervisor.rs`
  - The domain rule is tested in both `tests/src/vendors.rs` and `tests/src/environments.rs`
- `uploads` in `crates/planner/src/docker.rs` hashes uid and gid, and every upload is 999 and 999, so a swap of the two goes unseen
  - Fix: a case of `tests/src/docker.rs` with an upload whose uid and gid differ
- `planner` and `drivers` hold these daemon behaviors with no case
  - Drift compared by length, only the first stray file removed, a held file dropped when also loaded, a signalled job reloaded
  - Every manual rule under systemd, refusals of `status` and `unit_status` past one row, reordered unit lines, a missing final newline
  - `RenewalError::Time`, renamed deadline-file keys, a null at `command[2]`, coerced `env` numbers, `limits.cpus` of 0 or a fraction

### [03.16]-[LIVE_CASES]

- `live-tests/Cargo.toml` holds `autotests = false` and nine `[[test]]` targets beside `live`, each restating helpers
  - Fix: one `tests/live/main.rs` with each case a module, helpers from `support.rs`, and nextest filters as `test(/^<module>::/)`
- `bases_build_an_app/`, `engine_binary_arrives/`, and `systemd_keeps_a_unit/` fixture trees sit in `live-tests/tests/`
  - Fix: move them to `live-tests/fixtures/<case>/`, with the `CARGO_MANIFEST_DIR` joins, `.gitignore`, and `tombi.toml` changed
- `live-tests/support.rs` builds the engine with `cargo build` and parses `cargo_metadata::Message` for three cases
  - Cargo's nightly `bindeps` with `artifact = "bin:zirbana"` gives `CARGO_BIN_FILE_ZIRBANA_CLI_zirbana`, and the crate ledger row changes
  - `cargo shear` flags an `artifact` dependency, and `cargo dylint` has never run under `bindeps`
- `apply_brings_docker_to_local.rs`, `plan_sees_a_hand_change.rs`, and `traffic_renews_a_deadline.rs` compose the CLI's plan by hand
  - Fix: each drives the built engine's `plan` and `apply`, so a change of the CLI's composition reaches them
- `local_runs_unchanged.rs` is ignored: its `apply` loads a job in the user's own launchd domain, and its plans predate the daemons rows
  - It must run before any live case of `apply` runs on a Mac
- `lima_alone_runs_docker.rs`: `two_starts_at_once_…` and `an_agent_of_plain_starts_…` fail now and then, cause unknown
  - A failing run waits out its timeout on `IncompleteMessage` at the Mac's socket after an unclean end of the guest, or Docker gives no answer
- `engine_binary_arrives.rs`: a break renaming `os` and `cpu` in the per-platform manifests leaves the pnpm half green
- `systemd_keeps_a_unit.rs` builds for this Mac's architecture alone, so no systemd case runs on x86_64
- `systemd_keeps_a_unit/` gives `zirbana-trial` `NOPASSWD: ALL`, so no live case drives `sudo -n` with no NOPASSWD rule
- `live-tests` runs the daemons side on no Linux host without systemd
- `store` tests never ran on a Linux host with IPv6 off, where a computer with no IPv6 loopback holds nothing there
  - Run `cargo nextest run -p zirbana-tests -E 'test(/^store::/)'` in a Linux guest booted with `ipv6.disable=1`
- `updated` in `crates/store/src/file.rs` syncs its staged file, its folder, and each new parent, and no test holds it
  - Fix: a case in a Linux guest under LazyFS, whose `lazyfs::clear-cache` after the rename drops what was never synced
  - First read LazyFS's README on whether it shows a lost folder sync as it shows a lost file sync

### [03.17]-[DAEMONS]

- `apply` waits on a daemon it loads, and nothing promises a daemon's readiness after launchd or systemd restarts it
  - Fix: a systemd `ExecStartPost=` that runs a hidden `probe` command of the engine's own copy
- `daemons` folder of the engine keeps a daemon's uploaded copy after it moves from `file(...)` to a present binary, until its row goes
- `launchd` system job whose file a person deleted after its row moved to user scope shows in no listing
  - A user's `launchctl print system/<label>` exits 0 for a loaded job and 113 for an absent one, and reads no more without root
- `tend` never rotates or removes a system-scope daemon's log on this computer, since `tend` runs as the user and reads user scope
  - Fix: the system timer of `tend` rotates it
- `launchd` second-run behavior is shown for the engine's copy alone, never for a daemon
- `planner/src/supervisor` rests on untried facts:
  - Whether `EnvironmentFile=` reads `\n` and `\r` inside double quotes
  - Whether `%` or a space in `WorkingDirectory=`, `EnvironmentFile=`, or `StandardOutput=append:` expands
  - What `systemctl disable --now` exits on a unit never started, and whether `bootstrap` with no `enable` loads a manual job after `bootout`
  - Whether a non-interactive SSH command gets `/run/user/<uid>/systemd/private` on each of the six distributions
  - Whether a launchd job whose `cwd` or log sits under a TCC folder (`~/Documents`) fails to start
  - Whether Background Task Management records a job bootstrapped from outside `~/Library/LaunchAgents`
  - What `bootstrap` exits with for an agent a person turned off under Login Items
  - Whether `reset-failed` exits 0 on an `Exited` unit nothing references, and whether `serve`'s waits count time asleep
  - Whether a launchd job can boot itself out, which the timer's folder-gone rule needs

### [03.18]-[LIMA_GUEST]

- `crates/planner/src/guest.rs` acts on Lima listing a guest `Broken` from a stale host agent, a fact read from Lima's source alone
  - Try it: rewrite a trial guest's `ha.pid`, run `limactl list --json`, then check `limactl start` recovers it
- Lima's port forward of an ended part holds its port on the Mac until its next 3 s poll, so a start in that window gets a new port
  - The live case waits it out on a bind; a case on the engine's own guest closes it

### [03.19]-[TRIALS]

- `cargo deny check` has never run with `instant-acme` 0.8.5 under `aws-lc-rs` and its deny rows
  - Rows to try: `time` wrapped by `rcgen` and `yasna`, a `skip` for `untrusted@0.7`, and `base64` 0.22 beside 0.23 through `pem` 4
- BuildKit has never served a `Control.Session` with `Auth` or a build secret over the Docker socket's h2c
  - A registry cache and a push that asks credentials need it
- `pg_upgrade --swap --jobs` with the old major mounted by `image-subpath` has never run, only `--link`
  - `docs/DESIGN.md` states `--swap`; run it and its recovery before the upgrade slice
- pgschema's handling of `COMMENT ON DATABASE`, which holds a database's structure hash, is unread
  - Read pgschema's source for `COMMENT ON DATABASE`, then diff one database holding a comment, before phase [07] slice S14
- `tofu` was never interrupted between a vendor resource's create and its state upload, then reconciled from another runner
- SeaweedFS: no run restored an object's earlier version from the backup bucket alone after its source deleted or replaced it
- `s3.lifecycle.run-shard`'s exit status on a failed run is unread, and the engine's lifecycle runs must detect a failure
  - Run `printf 's3.lifecycle.run-shard -shards 0-15\n' | docker exec -i <container> weed shell; echo $?` on a failing bucket
- SeaweedFS: what it answers `OPTIONS /` with an empty `-s3.allowedOrigins=`, a preflight to the service with no bucket, is unread
- Hetzner Object Storage was never tried for enforcing `If-Match` on `DELETE` and `PUT`
- R2 serving a public bucket on a custom domain the engine attaches by API alone, with no dashboard step, has never been tried
- A Doppler service token scoped to one config has never read through `project` and `config` as the CLI token does
  - CI takes one such token per environment's config; run `doppler configs tokens create`, then `plan_reads_the_secret_store.rs` with it
- C#: a method group converting to a generated builder parameter of type `Delegate`, as `Route(Identity, ...)` needs, is untried
  - Compile one file-based program on .NET 11 that hands `Identity` uncalled to such a parameter
- `tsc`'s reading of `"rootDir": ""` in a base config, by which `path` of `typescript/resources.rs` places the app's file, is untried
  - Run `tsc --showConfig` on a base stating `""`, and add a case of `tests/src/resources.rs` for what it shows
- `path` refusing an `extends` into a package is untried against `tsc`
  - Run `npx tsc --showConfig -p <app>` over a `tsconfig.json` holding `${configDir}` and a package `extends`, read against `path`
- VS Code, C# Dev Kit, Rider, and VS Code with Pylance or ty sending a file event for an app's file folder whose `.gitignore` is `*` is untried
  - TypeScript 7.1's server, Roslyn's, `ty`, Pyright, and basedpyright reread a rewrite only after `workspace/didChangeWatchedFiles`
  - rust-analyzer walks its roots regardless of `.gitignore`; the check is a manual step of phase [06] slice S10
- PostgreSQL 18 subscribing to a 19 publisher has never run, and moves take sequences by `setval` on it, needed before phase [10]'s hosted moves
- CloudNativePG: how a move from a machine into a K3s cluster imports into it is unread at the newest tag, needed before phase [11]
- `filer.sync` resolving two writes to one path under active-active is untried; a two-filer run decides it
- Traefik's per-service proxy settings still failed 5 of 400 requests when a machine was lost, cause unknown, needed before phase [07] S12
- CoreDNS: whether a plugin answers from Docker's health with no process watching is untried
- `Socket.ConnectAsync(string, int)` of .NET: whether it takes the path that tries several addresses is untried
- Azure and Google Cloud: their machine mechanisms are unread, and both modules are owed
  - Google's Debian 13 images run Google's guest environment, not cloud-init; read both before the `azure` and `google` modules of phase [10]

### [03.20]-[GATE]

- `mise.toml` runs the gate as one serial `run` array, where a `depends` graph runs its steps at once, its speedup unmeasured
- `zirbana-worker` states no `rust-version`, and the gate runs `cargo +stable check` of it in place of `nextest run`
  - `std::fs::rename_noreplace` in `clippy.toml` lacks `allow-invalid`, so stable warns on it
  - `cargo +stable clippy` stays blocked while the workspace lints name `deprecated_attributes_without_note`
- `mise.toml` gate hands no `--locked` to `cargo` or `uv run`
- `noUncheckedIndexedAccess` is set in `tests/fixtures/tsconfig.json` alone, and no JavaScript linter runs
- Clippy's `filetype_is_file` and `rest_pattern_accessible_field` are off in `Cargo.toml`
- `clippy.toml` bans `try_buffer_unordered` and `try_buffered` as "Drops other results on first error"
  - Both yield every outcome, and only `try_collect` or `try_for_each` over them stop at the first error; fix: state the true reason or drop both
- `.github` and the repository configure no dependency update bot and no Git hook manager
- `xtask` holds no command that bumps a catalog pin by reading both platforms' digests from each registry the pin names and refusing a difference
  - Needed before phase [08]'s first release

### [03.21]-[OWNER_CHOICES]

- `dotnet test` runs from the build output, so how a fixture finds its structure folder decides the C# client of phase [06] slice S12
  - The folder resolves against the test's working directory, as today: it holds for Node and pytest alone
  - The client sends the app's folder: each language client then knows its app's root
  - The app's file holds the folder resolved: the writer bakes a path into a file every build copies
- `URL` of a queue: which database it names for a sender holding several PostgreSQL requests, before phase [06]'s queue record values
  - `crates/planner/src/variables.rs` returns no value for a queue or a stream yet
  - A key on the sender's link naming its request, as a private queue's `database` does: one more key a consumer writes
  - A database the engine picks: no key, and a send from any other database loses its transaction, since app code sends through its own
- `clickhouse()`: where a consumer names the analytical table a stream is moved into, decided before phase [10]
  - On the app's `clickhouse()` request: either form changes what a consumer writes
  - On the stream request: the table's columns follow the entry's JSON either way, with views in the app's ClickHouse structure
- `zone`: the edge default where an environment spans regions, decided before phase [12]
  - DNS only: A and AAAA per machine, the client's own failover, no location preference, and Chrome stalls on a dead address
  - `cloudflare.zone(name, { proxy: true })`: the nearest connector, then others, and it needs the zone at Cloudflare
- `window`: whether an environment states one for every step that pauses writes
  - `window` on the environment: one weekly UTC range for a move's cutover, a `major` upgrade, a restart a setting needs; a new field
  - No `window`, as today: a cutover runs over the applies after the merge, and a write pause falls whenever that apply runs
- `place`: whether placement counts disk and volume capacity
  - Count it: things state storage, and placement takes a machine's disk less the baseline; a new field on every stateful thing
  - Leave it out, as today: placement counts memory, CPUs, and GPUs; a machine whose disk fills shows only at run time
- `each: 'pull-request'`: which address a copy of such an environment sends mail from
  - Its environment's own mail domain: no domain per copy, and a preview's mail shares production's sending reputation
  - `mail-pr-<number>.<zone>` per copy: one domain, its DKIM and `send.` records registered at the vendor and removed with each copy
- `crates/drivers/src/docker.rs`: whether image pulls send registry credentials
  - Anonymous, as `crates/drivers/src/docker.rs` pulls today: a Docker Hub pull counts against each machine's address, 100 an hour
  - A Docker Hub credential from the secret store: a consumer states one more secret, and pulls count against its account's 200
- `Outcome::Retry`: `crates/worker/src/decisions.rs` refuses a binding's `"0s"`, while a Rust caller's `Duration::ZERO` retries at once
  - Refuse zero everywhere, with `Outcome::Retry`'s delay a nonzero type: no caller can ask for retry at once
  - Take zero everywhere as retry at once: a time's "above zero" rule gains an exception for a retry's delay, and a binding reads `"0s"`
- `fetched`: the bound a stalled fetch takes, an engine constant unless the owner names a field
  - `tokio::time::timeout` around the request and each `body.frame()`: no new crate, one bound for every stage
  - `hyper-timeout` 0.5.2 around `HttpsConnector`: one new lockfile row, and connect, read, and write bounds apart
- `Objects` and `Queue` in `crates/document/src/app.rs` sit in `document`, above `catalog` and `providers`
  - Keep in `document`: a document's vendor and member enums sit there, and both are a category's options
  - Move to `catalog` and re-export: `seaweedfs` and vendor files take `Objects` typed and own each form's rules
- `processes: {}` decodes as the implied `web` process, the same as no `processes`
  - Empty means none: an app with no process states it, and a map's absence and its emptiness differ
  - Empty means absent, as today: no writer can state an app that runs nothing
- `route` with no `path` and one with `path: "/"` under one zone and subdomain differ, as do two nested zones spelling one name
  - One address each, refused as `Duplicate`: a writer loses the second spelling
  - Distinct, as today: two routes reach one address with no refusal
- `Program::from_str` in `crates/document/src/local.rs` checks a leading `/` alone, so programs systemd refuses fail at the supervisor
  - Refused forms: control characters, quotes, `\`, `*?[`, a trailing `/`, and an empty `cwd`
  - Refuse at decode under `Rule::Program`: `plan` refuses what `apply` would, and launchd's own limits differ from systemd's
  - Leave to the supervisor, as today: a plan holds that `apply` fails on
- `backblaze::B2` and `cloudflare::R2` in `crates/providers` are one shape twice
  - Merge them: the generated `BackblazeB2` and `CloudflareR2` names change
  - Keep two, one vendor-named type per vendor file
- `nutype` stays at `derive_unchecked` in `Cargo.toml`, costing six lockfile crates and a `convert_case` skip row
  - Keep `nutype`, as the crate ledger states: its seven types keep their `schemars(with)` overrides
  - A `checked_string!` macro of `types` in its place: every test held, schema and builders unchanged
- `rclone`: a bucket move copies through an `rclone` container for unversioned buckets and a Rust loop for versioned ones
  - Keep `rclone`: its `--update` compares size and time, missing a same-size change inside its tolerance and every delete
  - One transfer loop over `rusty-s3` and `hyper` for both: no image pin or second S3 client, and the engine writes the copy itself

### [03.22]-[OUTSIDE]

- This Mac: launchd's override database of `gui/<uid>` holds six entries live cases left, which `launchctl print-disabled gui/$(id -u)` lists
  - Disabled: `zirbana.zirbana-trial-supervisor.local.idler` and `zirbana.zirbana-trial-supervisor-manual.local.idler`
  - Enabled: `zirbana-trial-manual`, `….supervisor-orphan.local.stray`, `….supervisor.local.sleeper`, `zirbana.zirbana-trial-local.local.sleeper`
  - They load nothing, and no `launchctl` subcommand removes an entry: each stays until the owner clears launchd's override file
- This Mac: `grpcurl`, installed by Homebrew for a build trial; remove it with `brew uninstall grpcurl`
- This Mac: Lima's cache `~/Library/Caches/lima` holds 4.9 GB, Debian 13's image among it
- This Mac: Colima's stopped `default` profile can hold image `ghcr.io/valkey-io/valkey:9.2.0` and empty folders of `/private/tmp` bind mounts
  - Start it, then `docker image rm` the image and look under `/private/tmp` inside the VM
- Machine `lucky`: Docker holds 553.1 MB of build cache from the engine's image cases, 124 entries with none active
  - `docker builder prune` removes it
- Backblaze B2: bucket `trial-gen-fd6e2042` remains on the owner's account, its lock ended and its key deleted
  - Delete the bucket with a new key, then delete that key
- DigitalOcean and AWS trial accounts do not exist yet
  - DigitalOcean stopped at its captcha after a Google sign-in: solve the security check, and add the card where onboarding asks
  - AWS (`trials`, "Sign up for AWS (advanced)") stopped at "Create your password": root password, contact details, card, phone, Free plan
  - Then a `trials` DigitalOcean token and a `trials` IAM user in 1Password and Doppler, a zero-spend budget, and root MFA
  - 1Password holds only the item "DigitalOcean" with the Google sign-in; no Doppler config holds both vendors' credentials yet
- npm, PyPI, crates.io, and NuGet: claim `@zirbana` with `zirbana`, `zirbana` and `zirbana-worker`, and `Zirbana` and `Zirbana.Worker`
  - npm answers 404 for `@zirbana/worker` and `zirbana`, and 403 on the organization page with no login; needed before a first release
- Rasm: `.config/clippy.toml` gives the same false reason for banning `try_buffer_unordered` and `try_buffered`
- Rasm: `manual_default_field_values` and `manual_deref_pattern` prescribe nightly features in the worker, which builds on stable
  - `crates/worker/src/decisions.rs` holds an `expect` for each; the fix belongs to Rasm's lints
