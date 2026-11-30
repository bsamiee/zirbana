# [PHASES_AFTER_07]

Plan of the phases after phase [07] of `STANDARD.md` section 06, answering open rows [193] and [194]: each category `BRIEF.md` decisions [69] to [72] bring inside, and each line of `coverage.md` section 05 where growth moves a consumer's code, placed in the phase that builds it with what that phase reads and the decision or trial it still needs. Specs, research, and code were read at `BASE` `a014a77` on 2026-11-25 through `git show`; the topic files `observation.md`, `integrations.md`, `growth.md`, `work-model.md`, and `shape-whole.md` hold every form placed here, and this file repeats none of their rows, citing them as `observation [new-3]` or `growth 03.7`. Releases were read that day through one GitHub GraphQL batch over 23 repositories, the MCP specification at its tag `2026-07-28`, and `rmcp` 3.11.0 and `kube` 5.2.0 in source under `~/.cargo/registry/src`; 2 scratch crates ran `cargo deny check` against `deny.toml` at `BASE`. Rows of section 08 use `[new-N]`, and this file decides nothing.

## [01]-[CONTRADICTIONS]

Each line a fact read today makes false or stale, with its right text:
- `research/shape-whole.md:711`:
  - Stale because phase [07]'s front began with phase [R] unwritten:
    - S2, S3, S7, and S8 landed, and S2 reads `account.secrets` (`crates/resolver/src/secrets.rs`)
    - `Account`, `on`, `hosting`, `servers`, and `Process.replicas` stand at `BASE` (`crates/document/src/account.rs:19-31`, `environment.rs:38-47`, `app.rs:192`)
  - Right text, as 2 clauses joined by a semicolon:
    - "Phase [R] runs beside phase [07], and lands before S1, S4, S5, S11, S12, and S18 to S20 write code that reads `account`, `on`, `hosting`, `servers`, or a process's `replicas`"
    - "S2 takes its secrets from the backend's `forms` there"
- `research/shape-whole.md:561-562`:
  - Stale because rows [193] and [194] read as closed, while:
    - No row of `shape-whole.md`, `growth.md`, `observation.md`, or `integrations.md` is in `DESIGN.md` section 16 (decisions end at [578], and [559] to [575] are `work-model.md`'s)
    - `behind/answers.md` section 04 sends questions [01] to [05] out again
  - Right text: "Rows [193] and [194] are placed by `research/phases-after-07.md`, and each leaves as the decisions it names enter `DESIGN.md`"
- `research/phase-07-plan.md:255`, `research/integrations.md:515`:
  - Stale because: Observation's O3 alerts wait on the relay's first slice (`observation.md:630`), and phase [I] is placed after [07] whole
  - Right text, as 2 clauses joined by a semicolon:
    - "Slice [I2], the relay, runs beside phase [07] from S11 on, so O3 follows it before [07] closes"
    - "the rest of phase [I] runs beside [08]"
- `ARCHITECTURE.md:604`:
  - Stale because: Python declaring landed in phase [02] (`STANDARD.md:172`) with the engine starting a Python definition, and `packages` holds `javascript` and `python` alone
  - Right text: "C# declaring, nginx and other second members, hosted forms, major upgrades, Rust declaring"
- `research/shape-whole.md:32`, `:98`, `:123`, sections 04.3:
  - Stale because: Decision [552] removes Hetzner's module and names DigitalOcean first, so every `hetzner.server` and every CPX22 price is stale
  - Right text: `digitalocean.server({ size, region })`, priced from DigitalOcean's own lists
- `STANDARD.md:91`, ledger row [27]:
  - Stale because: MCP revision `2026-07-28`, released on that date, makes the protocol stateless (no `initialize`, `server/discover`, no `Mcp-Session-Id`), and `rmcp` 3.11.0 sets `ProtocolVersion::LATEST` to it (`src/model.rs:169-176`)
  - Right text: Decision [655]
- `STANDARD.md:92`, ledger row [28]:
  - Stale because: `kube` 5.2.0 of 2026-11-24 is newest, and its `runtime` feature names `backon`, which `deny.toml:62` refuses (run of section 05)
  - Right text: Decision [656]
- `research/integrations.md:263`, `shape-whole.md:428`:
  - Stale because: Zitadel v4.20.6 was released on 2026-11-25
  - Right text: "v4.20.6, 2026-11-25"

- `open-telemetry/opentelemetry-rust#3808`, which gives `opentelemetry_sdk` `rand` 0.10, is still open on 2026-11-25, so decision [590]'s rule of no engine span stands
- Every other release `observation.md`, `integrations.md`, and `growth.md` name is still newest that day:
  - Collector v0.166.0, VictoriaMetrics v1.157.0, VictoriaLogs v1.54.0, VictoriaTraces v0.13.0, Alertmanager v0.35.1, Grafana v13.3.2
  - Traefik v3.8.0, cloudflared 2026.11.2, Tailscale v1.104.7, CoreDNS v1.15.0, K3s v1.37.2+k3s1
  - Mailpit v1.34.0, pgBackRest 2.60.1, OpenTofu v1.13.10, ClickHouse v26.11.1.2942, flagd v0.19.0, and `instant-acme` 0.8.5

## [02]-[STANDING]

What the phases after [07] stand on at `BASE`:
- Decided:
  - Background work on PostgreSQL alone (decisions [559] to [575])
  - Relay's outbox (decision [573])
  - Machine vendors (decisions [552], [553])
  - Named plan's secrets from Doppler (decision [577])
  - Docker on a machine through `dial-stdio` (decision [576])
  - Observation (decisions [579] to [595])
  - Mail (decisions [596] and [597])
  - Reshaped root with no `account`, `hosting`, or `servers`, `place`, the network, routes, and moves (decisions [620] to [638])
  - Worker's bindings (decisions [639] to [643])
  - Delivery's pieces (decisions [644] to [654])
  - MCP server, the cluster driver, and flags (decisions [655] to [657])
- Drafted and undecided, standing on each reader's own source or the owner's words:
  - Each row of the five topic files no decision names
  - Each row of `phase-07-plan.md` section 09
  - Answers of `behind/answers.md` sections 01 and 02
- Owner's words that bind a phase:
  - Moves derived with no migration file and stated where a consumer wants one (`behind/answers.md` 02 [06])
  - DigitalOcean first with every other vendor built (02 [22])
  - Tailscale on its personal plan as a full plan (`growth.md` 02)

## [03]-[PHASES]

Rows for `STANDARD.md` section 06 and steps of `ARCHITECTURE.md` section 08, in build order, where [R], [O], [I], [12], and [13] are new:

```mermaid
flowchart LR
    reshape["R Reshape"] --> seven["07 One machine"]
    seven --> o1["O1 Records, Collector, stores"]
    o1 --> o2["O2 Parts, rules, dashboards"]
    seven --> relay["I2 Relay"]
    relay --> o3["O3 Alerts, probes, errors"]
    o2 --> o3
    seven --> eight["08 Delivery"]
    relay --> integrations["I Integrations"]
    eight --> nine["09 Acts and MCP"]
    o3 --> nine
    integrations --> ten["10 Breadth"]
    nine --> ten
    ten --> eleven["11 Cluster"]
    eleven --> twelve["12 Regions and cells"]
    eleven --> thirteen["13 GPUs and models"]
```

- Phase [R] Reshape:
  - Builds: `network` and `forms` of the backend, `place`, `label`, environment and process fields, the new requests' types, placement from recorded state
  - Reads: `shape-whole.md` 08 slices [01] to [04], `growth.md` 08 [01], [02]
  - Waits on: Decisions [620] to [631], written
- Phase [O] Observation:
  - Builds: O1 to O3 of `observation.md` 08, O1 beside [07] S1 to S8, O2 before S13, O3 after [I2]
  - Reads: Decisions [579] to [595]; [07] S6, S8, S11, S12, S16
  - Waits on: Open row [198]
- Phase [08] Delivery:
  - Builds: D1 to D14 of `phase-08-plan.md` 03, and S14 people and grants
  - Reads: Decisions [644] to [654], decision [622], `shape-whole [new-11]`, `[new-16]`, `[new-18]`
  - Waits on: [07] S1, S5, S9, S13, S15
- Phase [I] Integrations:
  - Builds: [I1] to [I10] of `integrations.md` 08, [I2] beside [07] from S11 on
  - Reads: `integrations [new-1]` to `[new-14]`, decision [573]
  - Waits on: [R] slice [01], [07] S12, [W2] slices [01], [03]
- Phase [09] Acts and MCP:
  - Builds: Sandbox, remaining acts, MCP tools over the acts and decision [591]
  - Reads: [07] S16, O3 reading, decision [655]
  - Waits on: [08], O3
- Phase [10] Breadth:
  - Builds:
    - C# and Rust declaring, nginx, hosted forms, moves to a vendor, edge by Tunnel, jurisdiction
    - Major upgrades, flags, analytical, rotation, Forgejo and GitLab
  - Reads: Decision [636], `growth [new-11]`, `[new-13]`, `[new-14]`; `integrations` [I11]; `observation` slice [12]
  - Waits on: [08], [I]
- Phase [11] Cluster:
  - Builds: K3s baseline, servers, embedded registry over archives, Pods under the engine's record, daemons per node, moves between scheduling values
  - Reads: Decision [637], `growth [new-8]` to `[new-10]`, decision [656]; decision [123]'s rules (open row [123])
  - Waits on: [10]
- Phase [12] Regions, cells:
  - Builds: One environment over locations, a cell per jurisdiction, a send between environments
  - Reads: `growth [new-14]`, `shape-whole.md` 05.3 [05]
  - Waits on: [11], the cells question
- Phase [13] GPUs, models:
  - Builds: GPU machines and CDI devices, `gpus` placement, model serving, an inference gateway
  - Reads: Decision [629]'s `gpus`, `coverage.md` 04.1 [24] to [26]
  - Waits on: [11]

- `BRIEF.md` decision [71] builds observation with the first machine, so [O] is no later phase but a track beside [07], as the worker's [W] tracks are
- `BRIEF.md:182` places regions and GPU machines after the cluster step, which [12] and [13] carry
- Worker track [W3] keeps `work-model.md` 09 slice [07], and [W2] holds every slice of background work

## [04]-[CATEGORIES]

Open row [193]: each category of `coverage.md` sections 02 and 04 that no phase of section 06 builds, placed. `Decision` names the drafted rows a phase needs decided before its tests, `trial` the run before its slice:
- Collector, logs, metrics, traces:
  - Phase: O1, O2
  - Reads: Decisions [579] to [585], [592] to [595]
  - Owed: Trials [U8], [U15], [U19]; engine spans wait on `opentelemetry-rust#3808`
- Dashboards:
  - Phase: O2
  - Reads: Decision [585]
  - Owed: None
- Alerts:
  - Phase: O3
  - Reads: Decisions [586], [589], `shape-whole [new-11]`
  - Owed: Decision of `shape-whole [new-11]`; trials `shape-whole.md` 05.3 [01] and [03], [U20]
- Uptime:
  - Phase: O3
  - Reads: Decision [587]
  - Owed: Trial [U7]
- Error tracking:
  - Phase: O3
  - Reads: Decision [588]
  - Owed: [V5] as a live case
- `OTEL_*` beside `ZIRBANA_`:
  - Phase: O1
  - Reads: Decision [580], amending decision [45]
  - Owed: None
- Another app's process, cluster and hosted:
  - Phase: [R], [07] S19, [11]
  - Reads: Decisions [533] and [634]
  - Owed: No form for a hosted process, a gap `growth.md` 03.3 states
- Balancing across machines:
  - Phase: [07] S12
  - Reads: Decision [635]
  - Owed: Trials [22] and `growth.md` 05 [09]
- Private network join:
  - Phase: [07] S18
  - Reads: Decisions [621], [632], [633]
  - Owed: Trials `growth.md` 05 [01] and [09], `phase-07-plan.md` 05.1 [19]
- User identity provider:
  - Phase: [I7]
  - Reads: `integrations [new-2]` to `[new-5]` as decisions [620], [625], and [626] amend them, `behind/answers.md` 01 [20]
  - Owed: Decision; whether `zitadel.cloud()` exists as a first form; trials `integrations.md` 05.3 [03], [10]
- Inbound webhooks, vendor events:
  - Phase: [I3], [I5], [I10]
  - Reads: `integrations [new-8]`, `[new-9]`
  - Owed: Decision; trial 05.3 [02]
- Outbound webhooks:
  - Phase: [I8], [10] for Svix Cloud
  - Reads: `integrations [new-10]`
  - Owed: Decision; trials 05.3 [04], [09]
- Mail:
  - Phase: [I4], [I6]
  - Reads: Decisions [596] and [597]
  - Owed: Trial 05.3 [01]
- Push:
  - Phase: [I9]
  - Reads: `integrations [new-11]`
  - Owed: Decision; trial 05.3 [05]
- Rollback, restore:
  - Phase: [08] S6, S8, S9
  - Reads: Decisions [569] and [651]
  - Owed: Decision; S8's trial of a share restored with a queue to another app
- Data migrations:
  - Phase: [07] S13
  - Owed: Decision
- Previews:
  - Phase: [08] S11
  - Reads: `shape-whole [new-16]`
  - Owed: Decision; ten copies on one 4 GB stand-in
- Operator access:
  - Phase: [07] S18, [08] S14
  - Reads: Decision [621]'s SSH rules, [622]'s people and `access`
  - Owed: Trial `shape-whole.md` 05.3 [15]; no delivery slice names `access`, so S14 enters
- Machine identity:
  - Phase: [07] S18
  - Reads: Decision [621]'s `WhoIs`
  - Owed: None
- Secret store, self-hosted:
  - Phase: [R], [07] S1
  - Reads: Decision [622]
  - Owed: `age` passing the bans (ledger row [25]), which S1 waits on too
- Secret rotation:
  - Phase: [10]
  - Reads: `integrations [new-12]`
  - Owed: Decision; no slice names it, so [10] takes one
- Cost:
  - Phase: [08] S10
  - Owed: Decision
- Process limits, realtime:
  - Phase: [R], [07] S13
  - Reads: Decision [629], `growth.md` 03.3
  - Owed: Trial [U22]; a websocket's drain on release has no form (`shape-whole.md` 05.4 [01])
- Standbys:
  - Phase: [10]
  - Reads: Decision [628], `growth 03.7` row [01]
  - Owed: Inventory: a standby's placement and failover of a primary have no drafted row (`growth.md` 03.11 [09])
- Feature flags:
  - Phase: [10]
  - Reads: Decision [657]
  - Owed: Trial: flagd's memory and the time a change takes to reach an app
- Analytical:
  - Phase: [10]
  - Reads: `DESIGN.md:231`, `observation.md` 05.3
  - Owed: Inventory: ClickHouse as an app's request alone, idling at 721 MiB in its default configuration ([T3])
- Egress:
  - Phase: [10]
  - Reads: `shape-whole.md` 05.3 [12]
  - Owed: Inventory and trial: an exit node's address read from a joined machine
- Exports, change capture:
  - Phase: [10]
  - Reads: `coverage.md` 04.1 [27]
  - Owed: Inventory
- Audit:
  - Phase: O1, [08] S4
  - Reads: Decision [590]
  - Owed: Decision; who read a secret stays outside by the owner's rule
- Search, TCP and MQTT, API limits, status page:
  - Phase: [10]
  - Reads: `coverage.md` 04.1 [22], [28]; `observation.md` 05.8
  - Owed: Inventory each
- Edge and CDN:
  - Phase: [07] DNS only, [10] Tunnel
  - Reads: Decision [636]
  - Owed: Default of an environment spanning regions, the owner's
- Residency, multi-region:
  - Phase: [10] jurisdiction, [12] cells
  - Reads: `growth [new-14]`, `shape-whole.md` 05.3 [05], [11]
  - Owed: Decision; the cells question
- GPUs, model serving, inference gateway:
  - Phase: [13]
  - Reads: `coverage.md` 04.1 [24] to [26]
  - Owed: Inventory

- Every category `coverage.md` section 02 counts in seven or more first years has a phase and a drafted form
- Standbys, analytical, egress, and exports have a phase and no form, which `research.md` takes as questions for [10]
- Kept KV, cache, queue, stream, schedules, and durable steps leave the row: phase [06] S8 and [W2] build them under decisions [559] to [575]
- Time series stays refused (`DESIGN.md:409`) and profiles stay out, met by none of the ten in a first year
- Traefik's entrypoint `transport.lifeCycle` holds `requestAcceptGraceTimeout` and `graceTimeOut`, which keep open connections through a stop
- Traefik's TCP routers serve `tls.passthrough` for MQTT or SNI, and a passthrough route takes no `clientAuth` and no middleware
- Traefik's `ForwardAuth` and `RateLimit` middlewares serve an API gateway, and open-source `RateLimit` counts per instance, never across machines
- Hardening's open-source products: OWASP Core Rule Set for a firewall, CrowdSec (MIT), Falco (Apache-2.0), gVisor, and Kata Containers
- `flagd` needs no database and reads a flags file from a bucket through its `s3` sync, which polls every 5 s
- OpenFeature's SDK holds providers in JavaScript, Python, .NET, and Rust, so an app reads one OFREP address in each language
- Moving flags to a hosted vendor with no code change holds only where that vendor serves OFREP

## [05]-[GROWTH]

Open row [194]: each line of `coverage.md` section 05, with the phase that meets it and its decision:

| [INDEX] | [LINE]                                  | [PHASE]        | [DECISION]                                                                    |
| :-----: | :-------------------------------------- | :------------- | :---------------------------------------------------------------------------- |
|  [01]   | More than one machine: `on` required    | [R]            | Decisions [623] and [630]                                                     |
|  [02]   | `network` of `account`                  | [R]            | Decisions [620] and [621]                                                     |
|  [03]   | Routed replicas on 2 machines refused   | [07] S12       | Decision [635]                                                                |
|  [04]   | One record per machine's proxy          | [07] S12, [10] | Decision [636]                                                                |
|  [05]   | Stated move on a changed `on`           | [07] S20       | Decision [624]                                                                |
|  [06]   | Second stream instance                  | Closed         | Decisions [568] and [572]: a `kv()` server of its own, streams on PostgreSQL  |
|  [07]   | Cluster: `on` removed                   | [R]            | Decision [623]                                                                |
|  [08]   | `servers`                               | [11]           | Decision [637]                                                                |
|  [09]   | `registry` of `account`                 | [11]           | `growth [new-8]`                                                              |
|  [10]   | `ephemeral` and `expiring` rewritten    | [11]           | `growth [new-9]`; trial `growth.md` 05 [04]                                   |
|  [11]   | `on` of each daemon                     | [R], [11]      | `growth [new-10]`                                                             |
|  [12]   | `keep` rewritten                        | [R], [11]      | Decision [629], `growth [new-9]`                                              |
|  [13]   | `on` and `place` as node constraints    | [R], [11]      | Decision [630]                                                                |
|  [14]   | Stated move into the cluster form       | [11]           | Decision [624], `growth.md` 08 [11]                                           |
|  [15]   | Hosted relational, cache, queue refused | [10]           | `growth [new-11]`; trial `growth.md` 05 [08]                                  |
|  [16]   | Hosted `kv()` refused                   | [10]           | `growth [new-11]`; trial `growth.md` 05 [07]                                  |
|  [17]   | Request field a hosted form lacks       | [10]           | Decisions [531], [542]; the bucket's words; open row [192]                    |
|  [18]   | `keep` of an instance turning hosted    | [R]            | Decisions [629] and [638]                                                     |
|  [19]   | `forms` per category                    | [R]            | Decisions [620] and [631]                                                     |
|  [20]   | Stated move to a vendor                 | [10]           | Decision [624], with `owner-picks` F2's firewall opening for Neon             |
|  [21]   | `host.docker.internal` under `local`    | Closed         | `local` runs apps through `exec` (`SHAPE:405`)                                |
|  [22]   | Webhook verification in app code        | [I3]           | `integrations [new-8]`, `[new-9]`                                             |
|  [23]   | SMTP settings per app                   | [I4]           | Decision [596], replacing decision [481]                                      |
|  [24]   | Durable steps in app code               | Closed         | Decision [565], [W2] slice [04]                                               |
|  [25]   | Exporter address per app                | O1             | Decision [580]                                                                |
|  [26]   | Another app's address as a setting      | [R], [07] S19  | Decisions [533] and [634]                                                     |
|  [27]   | One domain over cells                   | [12]           | Cells question (`shape-whole.md` 05.3 [05], `integrations [new-8]`'s refusal) |

- Line [16]: `growth [new-11]` keeps the refusal by vendor fact, a self-hosted server moving no code
- Line [17]: the bucket's words are `behind/answers.md` 03 [07]
- Lines [01], [02], [07], [08], [13], and [19] are decided by decisions [620] to [637], so phase [R] opens its tests from them
- `growth.md:408`'s drafted text for row [194] stands as that row's answer once lines [01] to [20] are decided, and line [27] stays with the cells question

## [06]-[LEDGER]

Crates the phases after [07] first call, each tried against `deny.toml` at `BASE` in a scratch crate of its own, so a duplicate of the workspace's graph can differ:
- `rmcp` at `server`, `transport-io`:
  - Phase: [09]
  - Release: 3.11.0, 2026-11-17
  - Under the bans: Fails on `chrono` 0.4.45 alone: its manifest names `chrono` with no `optional` on every non-wasm target (`Cargo.toml:1070`), and `server` turns on `schemars`' `chrono04`
- `kube` at `client`, `rustls-tls`, `runtime`:
  - Phase: [11]
  - Release: 5.2.0, 2026-11-24
  - Under the bans: Fails on `backon` 1.6.0 through `kube-runtime`, and on `base64` 0.22.1 beside 0.23.1, both of which the workspace's lock already holds
- `kube` at `client`, `rustls-tls`:
  - Phase: [11]
  - Release: 5.2.0
  - Under the bans: Fails on that `base64` pair alone, `k8s-openapi` 0.29.0 and `tower-http` 0.7.1 naming 0.22 and `kube-client` 0.23
- `opentelemetry-proto` at `gen-tonic-messages`, `logs`:
  - Phase: O1
  - Release: 0.33.1
  - Under the bans: Passes with decision [595]'s row ([V7])
- `instant-acme` at `aws-lc-rs`:
  - Phase: [07] S12
  - Release: 0.8.5, 2026-02-24
  - Under the bans: 3 rows of `deny.toml` (`behind/answers.md` 01 [16]), untried over the workspace

- MCP `2026-07-28` removes `initialize`, sessions, and `Mcp-Session-Id` (`docs/specification/2026-07-28/changelog.mdx` at that tag):
  - Every request carries its version and capabilities in `_meta`
  - MCP server over standard input is therefore plain JSON-RPC per request, the protocol the session process already speaks through `jsonrpsee-types` (ledger row [17])
- `rmcp` 3.11.0 serves `2026-07-28` statelessly and keeps `LATEST_WITH_INITIALIZE` at `2025-11-25` for older clients (`src/model.rs:169-201`)
- Reconciliation by `kube-runtime` is a controller loop, which `STANDARD.md` section 02 rule [08] refuses inside the planner, so the cluster driver needs `kube`'s client alone

## [07]-[UNVERIFIED]

- Unverified: `rmcp` under a `chrono` wrappers row over the workspace's graph, settled by `check.sh <name> -p zirbana-cli` with `rmcp` named and decision [655]'s edit
- Unverified: whether the workspace's graph refuses `kube`'s `base64` pair as the scratch crate did, settled by `cargo deny check bans` over an export naming `kube`
- Unverified: whether `zitadel.cloud()` exists as a first form, settled by Zitadel's pricing page signed in (`behind/answers.md` 01 [20])
- Unverified: flagd's memory and change latency, settled by one flagd v0.19.0 container under a changed flag file read by an OFREP client
- Unverified: a standby's failover, analytical's member form, egress, and exports, each a question for `research.md` before phase [10]

## [08]-[DRAFTED_DECISIONS]

Row [new-1] became rows [R], [O], [I], [12], and [13] of `STANDARD.md` section 06 and steps [09] and [10] of `ARCHITECTURE.md` section 08, and rows [new-2] to [new-5] became decisions [624] and [655] to [657] of `DESIGN.md` section 16 on 2026-11-25.
