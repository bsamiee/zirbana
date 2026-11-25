BASE: fcb727a

> Note: `write_file` to `SCRATCH/agents/investigate-product/report.md` is blocked by the session's deny rule, so the complete report is returned here.

## Standing `docs/research/behind/` Product Findings Unlanded at `fcb727a`

None repeated below:
- `docs/research/behind/stores.md`: `F1` (SeaweedFS lifecycle timer unbuilt; decision [265] amended), `F2` (SeaweedFS IAM share procedure unbuilt; `-s3.iam.readOnly=false` landed at `crates/catalog/src/object_storage/seaweedfs.rs:19`), `F4` (`crates/catalog/src/postgres.pin:1` still stock `postgres:19`), `P3` (SeaweedFS `-metricsPort` absent), `D1` (`Request::Stream` lacks `retention`, open row [189]), `D2` (B2 `If-None-Match` trial), `D4` (RustFS `RUSTFS_CHECK_UPDATE` when RustFS form enters), `O1` (R2 `public`/`versions` refusal, open rows [191]-[192]). Landed since `stores.md`: `F3` (Garage removed), `D3` (`WEED_S3_SSE_KEK`), `O1` (`Objects` in `document`), `O2` (`pg_textsearch` in `postgres.Dockerfile:26` and `postgres.rs:86`).
- `docs/research/behind/decisions-to-write.md`: sections 08-12 unmerged into `docs/DESIGN.md`, including section 12 `creatable(name)` over `postgres.extensions` replacing `UNINSTALLABLE` (`crates/catalog/src/lib.rs:107`, `crates/resolver/src/parts.rs:207`); note line 13 (`Instance.keep` ambiguity) is already landed via `Option<Keep>` at `crates/document/src/environment.rs:154`.
- `docs/research/behind/dangling.md`: product-relevant rows still open at `fcb727a`: `5.01`, `5.07`, `5.12`, `5.14`, `5.15`, `7.01`, `7.03`, `12.03`; note `6.01` (local container clash) and `6.02` (session volume label) are now handled in `crates/planner/src/docker.rs:199-202,318`.
- `docs/research/behind/open-rows-7.md`: decisions [527]-[535] merged into `docs/DESIGN.md`, unimplemented in Rust (`replicas` spread [527], host-port collision [528], R2 option refusal [531], `needs` process reference [533], worker open/shutdown JSON [535]).
- `docs/research/behind/structure.md`: structural findings `F1`-`F15` stand unlanded and are omitted here.

## 1. Findings (Ranked by What Each Removes or Completes)

### `F1` — `fault` — `crates/document/src/environment.rs:158-169`, `crates/resolver/src/parts.rs:133-138`, `crates/catalog/src/lib.rs:33,73,156`
`document::Part` omits `Kv` while `document::Request::Kv` (`crates/document/src/app.rs:106`) and `catalog::Category::KeyValue` (`crates/catalog/src/lib.rs:33,73,156`) exist as their own Valkey instance under decision [484], so no writer can declare `instance(kv, 'sessions', { on, major, serves, keep })` against `docs/SHAPE.md:149-150,226-227` and `docs/BRIEF.md:304` decision [70].
Change: add `Kv` to `Part` in `crates/document/src/environment.rs:160-169` and map it in `crates/resolver/src/parts.rs:133-138`, then regenerate `zirbana.schema.json` and both declaring packages via `cargo xtask generate`:
```rust
// crates/document/src/environment.rs:160-169
pub enum Part { Postgres, Bucket, Cache, Kv, Stream }
// crates/resolver/src/parts.rs:133-138
let part = |part: Part| match part {
    Part::Postgres => Category::RelationalDatabase,
    Part::Bucket => Category::ObjectStorage,
    Part::Cache => Category::Cache,
    Part::Kv => Category::KeyValue,
    Part::Stream => Category::Stream,
};
```

### `F2` — `fault` — `crates/resolver/src/parts.rs:35-45,189-195`, `crates/resolver/src/processes.rs:16-20,62-75`
`resolver` drops typed options `document` already decoded and validated — `Postgres.structure`, `Objects.{public, cors, expire, versions}`, `Queue.retention` (`crates/document/src/app.rs:97-148`), and `Process.{entry, port, replicas}` (`crates/document/src/app.rs:186-197`) — and conflates `Cache` and `Kv` into `ShareKind::Prefix`, preventing downstream planners from honoring bucket policies, queue retention, structure hashes, R2 refusals (decision [531], extending open rows [191]-[192]), and replica spreading (decision [527]).
Change: preserve every decoded option across the `document -> resolver` join and check `replicas` and `Objects` against form/placement in `resolver`:
```rust
// crates/resolver/src/parts.rs:35-45
pub enum ShareKind {
    Database { extensions: BTreeSet<String>, structure: Option<zirbana_catalog::Structure> },
    Bucket(zirbana_document::Objects),
    Cache,
    KeyValue,
    Queue { retention: zirbana_types::Duration },
    Stream,
}
// crates/resolver/src/processes.rs:16-20
pub struct Run {
    pub process: ProcessReference,
    pub entry: Option<String>,
    pub port: Option<NonZero<u16>>,
    pub on: BTreeMap<Id<{ Kind::Machine }>, NonZero<u16>>, // machine -> replica count per [527]
    pub keep: Keep,
}
```

### `F3` — `fault` — `crates/catalog/src/lib.rs:58-78`, `crates/resolver/src/parts.rs:20-24`, `crates/planner/src/plan.rs:171`, `crates/planner/src/docker.rs:196`, `crates/store/src/record.rs:26,66`
Derived instance names have no single source of truth: decision [270] (`docs/DESIGN.md:1501`) names `postgres`, `seaweedfs`, `valkey-cache`, `valkey-stream` (omitting `valkey-kv` after decision [484]), `resolver::Instance` carries no derived `Name`, `crates/planner/src/plan.rs:171` prints `instance.category.to_string()` (`relational-database`, `key-value`), `docs/research/shape-whole.md:828` uses `main`, and `docs/research/work-model.md:349` makes `kv()`/`stream()` per-app.
Change: define one canonical name function in `crates/catalog/src/lib.rs`, store `pub name: Name` on `resolver::Instance`, and read `instance.name` in `planner::plan::Plan::Placed`, `planner::docker::part`, and `store::Part`:
```rust
// crates/catalog/src/lib.rs
pub const fn derived_name(category: Category, member: Member) -> &'static str {
    match (category, member) {
        (Category::RelationalDatabase | Category::Queue, Member::Postgres) => "postgres",
        (Category::ObjectStorage, Member::Seaweedfs) => "seaweedfs",
        (Category::ObjectStorage, Member::Rustfs) => "rustfs",
        (Category::Cache, Member::Valkey) => "valkey-cache",
        (Category::KeyValue, Member::Valkey) => "valkey-kv",
        (Category::Stream, Member::Valkey) => "valkey-stream",
        _ => unreachable!(),
    }
}
```
(Update to per-app `<app>-valkey-{kv,stream}` if `work-model.md` [new-10] is accepted.)

### `F4` — `fault` — `crates/planner/src/docker.rs:44,198,206-218,247-250,318`, `crates/catalog/src/lib.rs:121-147`
Beyond open row [197]'s dropped `uploads: _`, four join faults sit between `catalog::Machine` and `planner::docker::part`: (1) `config_hash` (`docker.rs:247-250`) hashes `ContainerCreateBody` alone, so changing an uploaded `pgbouncer.ini`, `userlist.txt`, or `users.acl` yields `Change::Unchanged` and skips recreate; (2) `docker.rs:218` writes `value.expose_secret()` into `ContainerCreateBody.env`, and `Wanted` derives `Debug` (`docker.rs:44`), printing `POSTGRES_PASSWORD`, `VALKEYCLI_AUTH`, `AWS_SECRET_ACCESS_KEY`, and `WEED_S3_SSE_KEK` in cleartext against `catalog/src/lib.rs:121`; (3) `docker.rs:198` constructs `{instance}-pgbouncer` via `Name::try_new`, failing late in `planner` on valid 54-63-char PostgreSQL instance names (`types/src/identity.rs:29`); (4) `docker.rs:208,318` labels part containers and volumes `zirbana.name = container:<instance>` while `PartError` (`docker.rs:200`) calls them `Kind::Instance`, violating decision [212] (`docs/DESIGN.md:1443`).
Change: hash `(upload.path, upload.uid, upload.gid, Sha256(upload.bytes))` inside `config_hash(&body, &uploads)`; hold secret env pairs as `Vec<(&'static str, SecretString)>` on `Wanted` (or implement manual `Debug` redacting `body.env`); expose `pub const MAX_INSTANCE_NAME: usize = 63 - "-pgbouncer".len();` in `catalog` and enforce it in `resolver::parts::landed`; stamp `Subject::Thing { kind: Kind::Instance, name: alias }` onto `zirbana.name` for part containers and volumes.

### `F5` — `fault` — `crates/planner/src/tend.rs:133-141`, `crates/planner/src/supervisor/systemd.rs:43,115`, `crates/planner/src/supervisor/launchd.rs:123`
`tend::trimmed` (`crates/planner/src/tend.rs:138-141`) checks whether supervisor files retain an engine copy by scanning `jobs.values()` for raw `copy.as_os_str().as_encoded_bytes()`, whereas `systemd::timer` (`systemd.rs:115`) quotes spaces and doubles `%` and `launchd::plist` (`launchd.rs:123`) XML-escapes `&`, `<`, and `>`, so any `$HOME` holding a space, `%`, `&`, `<`, or `>` causes `tend` to classify the active engine binary as unused and delete `~/.zirbana/engine/<version>/zirbana`.
Change: compare against the supervisor-escaped path in `crates/planner/src/tend.rs:138-141` (reusing `systemd::word(path, false)` on Linux and launchd XML entity escaping on macOS, or extracting `ProgramArguments[0]` / `ExecStart=` via the parser `supervisor::limit` already runs):
```rust
let encoded = |copy: &Path| match os {
    Os::Linux => crate::supervisor::systemd::word(copy.to_str()?, false),
    Os::Macos => copy.to_str()?.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"),
};
let named = |copy: &PathBuf| encoded(copy).is_some_and(|needle| {
    jobs.values().any(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
});
```

### `F6` — `fault` — `crates/document/src/account.rs:119-123`, `crates/resolver/src/lib.rs:51-62`, `crates/resolver/src/parts.rs:78-84,132-139`, `crates/resolver/Cargo.toml:8-13`, `crates/catalog/src/lib.rs:153-159`
Three `document`/`providers`/`catalog`/`resolver` contract breaks: (1) `resolver` accepts `members: [rustfs()]` without refusal even though `catalog::FORMS` (`catalog/src/lib.rs:153-159`) has no `Rustfs` entry and `catalog::secrets`/`machine` return `None` silently (new consequence past open row [188]); (2) `resolver/src/parts.rs:78-84` collects backend vendors from only 4 of 7 vendor slots (`store`, `zones`, `backup`, `forms`), omitting `account.repository`, `account.network`, `account.secrets`, and `environments[*].machines`, violating decision [170] (`docs/DESIGN.md:1401`); (3) `resolver/Cargo.toml` omits `zirbana-providers` against `docs/ARCHITECTURE.md:470` and hand-maps `offered()` and `membered()` in `resolver/src/lib.rs:51-62` against decision [168] (`docs/DESIGN.md:1399`).
Change: add `zirbana-providers.workspace = true` to `crates/resolver/Cargo.toml`; expose `providers::Vendor` + `offers(vendor) -> &'static [Category]` in `providers` and `catalog::member_category(member)` in `catalog`; add `Document::vendors()` covering all 7 slots; refuse any `(category, member)` where `catalog::secrets(category, member).is_none()` in `resolver::parts::instances` (as `By::Cluster` refuses unbuilt cluster scheduling).

### `F7` — `fault` — `crates/planner/src/plan.rs:62-72,165-186`, `crates/store/src/record.rs:38,49,82-83`, `crates/cli/src/commands/emit.rs:52-60`, `crates/cli/src/commands/plan.rs:104`
Three cross-crate join omissions: (1) `Plan::Placed` (`planner/src/plan.rs:165`) discards `routes: _`, omitting every stated and derived route from `zirbana plan <env>` text and JSON; (2) `store::record::Instance.ports` and `Replaced.{port, was}` (`store/src/record.rs:38,82-83`) accept `u16` (including `0`) where `catalog::Server.port` and `document` use `NonZero<u16>`, and `Share.secrets` (`record.rs:49`) is untyped `BTreeMap<String, SecretString>` where `Instance.secrets` (`record.rs:36`) uses `Generated`; (3) `cli::commands::emit` (`emit.rs:58`) and `plan.rs:104` return `written: None` for every `DocumentError::Rules` and resolver refusal, contradicting decision [451] (`docs/DESIGN.md:1682`).
Change: add `Thing::Route` to `planner/src/plan.rs:62-72` and emit each `Route` in `Plan::Placed`; change `store::record` port maps to `BTreeMap<NonZero<u16>, NonZero<u16>>` and `Share.secrets` keys to `Generated` (adding share credential variants as needed); return the parsed `written.json` table alongside `Document` from `emitted()` and map `Refusal`'s `Subject` to its JSON path so check and resolver refusals cite source file and line.

### `F8` — `fault` — `crates/catalog/src/lib.rs:66-76`, `crates/document/src/app.rs:38,127-137,192`, `crates/document/src/environment.rs:361-362`, `crates/resolver/src/parts.rs:88-90,101-102`, `crates/resolver/src/environment.rs:39-40,68-70`, `crates/resolver/src/processes.rs:70-71`, `crates/planner/src/docker.rs:172-175`
Concrete landed code barriers against `docs/BRIEF.md:304` decision [70] (extending open row [194] with four missed code sites): (1) `catalog::interface` (`catalog/src/lib.rs:66-76`) omits `TLS` and `READ_URL`, forcing app code edits when switching to hosted TLS or adding a standby; (2) `document::app::Process.replicas` (`app.rs:192`) sits on the app row instead of `environment.place`; (3) `document/src/environment.rs:361-362` (`By::Unclustered`), `resolver/src/parts.rs:101-102` (`By::Hosted`), and decision [531]'s app-row refusal of R2 bucket options force editing unchanged declarations when toggling `scheduling` or `hosting`; (4) `document::app::App.needs` (`app.rs:38`) lacks `ProcessReference` (decision [533] unbuilt) and `planner/src/docker.rs:172-175` relies on `host.docker.internal` (absent on machines/clusters).
Change: add `TLS` to every `catalog::interface` property slice and `READ_URL` to `DATABASE`; move `replicas` to `environment.place` (keeping `place(process, machine)` as shorthand); keep `servers`, `keep`, `on`, and `major` inert with a plan note when toggled across `scheduling`/`hosting`, and anchor unsupported-option refusals (R2 `public`/`versions`) on `environment.forms` rather than the app row; add `Request::Process(ProcessReference)` to `App.needs`; remove the `By::Several`, `By::NoNetwork`, and `By::Routed` refusals per `growth.md` [new-1]-[new-6].

### `F9` — `owner` — `docs/research/shape-whole.md:791,793,795,807` vs `docs/research/growth.md:405,409,429,486,491`
Two 2026-11-24 design docs contradict each other across four root-surface decisions before row [193] lands them into `docs/DESIGN.md`: (1) `shape-whole.md:795` `[new-3]` makes self-hosted WireGuard the default private network, directly contradicting the owner's 2026-11-24 ruling in `growth.md:491` keeping Tailscale as the one member; (2) `shape-whole.md:807` `[new-9]` makes data moves derived from diff, contradicting `docs/BRIEF.md` section 05 and `growth.md:429,486` `[new-14]` (`moves: [move(postgres)]`); (3) `shape-whole.md:791` `[new-1]` deletes `account` for `vendors: [...]` + per-env `zone`, while `growth.md`, `integrations.md`, `delivery.md`, and `observation.md` keep `account`; (4) `shape-whole.md:793` `[new-2]` deletes `on` from environment/instance/container/daemon in favor of `place(...)` alone, while `growth.md:405` `[new-2]` keeps `on` as an optional hard constraint.
Options & cost:
- Items (1)-(2): adopt `growth.md` `[new-4]` (Tailscale, owner-ruled) and `[new-14]` (stated `moves`, zero silent data moves; 1 env line per move).
- Item (3): Option A (Recommended) keep `account` (0 rework to landed `document`, `tests/src/vendors.rs`, `growth`/`integrations`/`delivery`); Option B adopt `vendors` (removes 5 account slot names, rewrites `document::Account`, `resolver`, `codegen`, and 4 research docs).
- Item (4): Option A (Recommended) keep optional `on` beside `place` (`growth.md` `[new-2]`, 0 rewrite of landed `Instance.on`/`Container.on`/`Daemon.on`); Option B remove `on` for `place(...)` alone (removes 4 duplicate fields, rewrites `document::environment`, `resolver`, and `tests`).

### `F10` — `decision` — `docs/research/shape-whole.md:719,758,779,797,811` vs `docs/research/growth.md:415,421` and `docs/research/delivery.md:474,478,482`
Five mechanism contradictions between `shape-whole.md` and the trial-backed `growth.md`/`delivery.md` docs (categories [07], [19], [23], [30], [48]): (1) cluster registry: `shape-whole.md:797` runs a Zot container backed by the state bucket, whereas `growth.md:421` proved K3s `--embedded-registry` (Spegel) pulls an image tar dropped into `agent/images/` in 263 ms with zero Zot container; (2) one-off release tasks: `shape-whole.md:719,780` adds `Process.command` beside `entry`, whereas `delivery.md:474` widens `entry` to an argument list alone (removing a second field); (3) backup default: `delivery.md:482` requires explicit `backup` targets where target 1 receives live backups, whereas `shape-whole.md:779` derives target 1 from the state bucket; (4) route certs: `growth.md:415` uses Cloudflare Origin CA on proxied zones and DNS-01 elsewhere, whereas `shape-whole.md:758` uses DNS-01 everywhere; (5) preview hostnames: `delivery.md:478` uses `pr-<n>[-<subdomain>].<zone>` under one wildcard cert, whereas `shape-whole.md:811` uses `<subdomain>-pr-<n>.<zone>`.
New decision text: adopt the trial-backed mechanisms of `growth.md` `[new-7]` (Origin CA + DNS-01), `[new-10]` (K3s embedded Spegel, removing Zot), and `delivery.md` `[new-8]` (single `entry` arg list, no `command` field), `[new-10]` (`pr-<n>[-<subdomain>]`), and `[new-12]` (explicit `backup` list), superseding the conflicting lines of `shape-whole.md`.

### `F11` — `decision` — `docs/research/shape-whole.md:729-732,817,821` vs `docs/research/work-model.md:331-335,343` and `docs/research/integrations.md:348-358`, `crates/catalog/src/postgres.Dockerfile:6-7,23,41-43`, `crates/catalog/src/relational_database/postgres.rs:86-90`
Four request-contract contradictions between `shape-whole.md` and the two-round `work-model.md`/`integrations.md` docs (categories [03], [12], [27], [34], [37]): (1) queues: `shape-whole.md:821` uses need references (`api.needs.jobs`), whereas `work-model.md:331-335` preserves `SHAPE.md:171-177` shared `queue('uploads')` with `SENDERS` and replaces `pgmq` + `pg_partman` (`work-model.md:343`, removing `postgres.Dockerfile:6-7,23,41-43` and `postgres.rs:86-90` preload); (2) identity: `integrations.md:348-352` uses `identity({ callback, native, events })` emitting 7 variables (`ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, `AUDIENCE`), whereas `shape-whole.md:730` takes positional `name` and omits `DISCOVERY_URL` and `CALLBACK`; (3) payments webhooks: `integrations.md:358` uses thin-event `stripe.events([...], { connect })` with no version pin, whereas `shape-whole.md:817` uses `stripe.payments({ events, version })`; (4) mail: `integrations.md:354` emits 6 variables (`URL`, `HOST`, `PORT`, `USER`, `PASSWORD`, `FROM`) plus `receive`, whereas `shape-whole.md:729` emits only `SMTP_URL` and `FROM`.
New decision text: adopt `work-model.md` `[new-1]`-`[new-12]` and `integrations.md` `[new-1]`-`[new-14]` as the canonical request shapes, removing `pgmq` and `pg_partman` from `postgres.Dockerfile` and `postgres.rs:86-90`, and rewrite `shape-whole.md` §08 to match.

### `F12` — `reduction` — `docs/research/coverage.md:273,284,298,329,338,352`, `docs/research/shape-whole.md:809`, `docs/research/growth.md:409,491`
Categories [24] (Operator access), [35] (Egress), and [49] (Machine identity) propose `step-ca v0.30.2` + OpenSSH certificates (`coverage.md:329`), GitHub SSH key syncing (`shape-whole.md:809`), NAT machines (`coverage.md:338`), and SPIRE (`coverage.md:352`), even though Tailscale v1.104.7 (`tailscale/tailscale@fb7712ece2`) is already mandated on every machine by owner ruling (`growth.md:409,491`) and its policy is already managed by `tailscale_acl` (`tailscale/terraform-provider-tailscale@v0.30.0:tailscale/resource_acl.go:28-58`).
Change: extend the already-picked Tailscale member to eliminate `step-ca` and static operator SSH keys: enable `--ssh` on each machine (`tailscale/tailscale@fb7712ece2:ssh/tailssh/tailssh.go:165,909-957`), emit `"ssh"` rules in the same `tailscale_acl` resource (using `"action": "accept"` for `tag:ci` and `"check"` for interactive `root`), use `tailscaled` peer identity (`whois`) for machine identity on plain machines, and use `--advertise-exit-node` for fixed egress (`[35]`). Precedents: Tailscale SSH (`tailscale/tailscale@fb7712ece2`) and Coder (WireGuard peer auth replacing per-host SSH keys/CAs). Caveat: `"action": "check"` requires interactive browser auth and must not apply to `tag:ci` automation.

### `F13` — `depth` — `crates/catalog/src/postgres.Dockerfile:22-29`, `docs/research/coverage.md:288-289,304,349`, `docs/DESIGN.md:231,249`
Categories [40] (Audit, 5/10), [39] (Exports, 5/10), and [55] (Change capture, 1/10) sit "Nowhere" or propose separate Sequin/Debezium servers (`coverage.md:349`), even though PGDG `trixie-pgdg/main` ships `postgresql-19-pgaudit=19.0-2.pgdg13+1` (`pgaudit/pgaudit@ee057ae20e`, PostgreSQL License) for both `amd64` and `arm64` (verified live from `apt.postgresql.org`), SeaweedFS 4.55 already supports Object Lock (`behind/stores.md` T3), and DuckDB (`docs/DESIGN.md:231,249`, `duckdb/duckdb-postgres@c045f6cb5b`) plus PG 19 logical replication (`growth.md:429`) already cover exports without a CDC daemon.
Change: add `postgresql-19-pgaudit=19.0-2.pgdg13+1` to `crates/catalog/src/postgres.Dockerfile:22-29` (opt-in `pgaudit` extension + stderr -> Collector -> VictoriaLogs + WORM bucket backup for [40]), and serve [39]/[55] exports via a scheduled `once` task using DuckDB's `postgres` scanner to Parquet in the app's bucket (keeping Sequin/Debezium for streaming CDC only). Precedents: CloudNativePG (`cloudnative-pg/cloudnative-pg@v1.30.2:pkg/postgres/configuration.go:326,461-463`) and Supabase (`supabase/postgres@develop:ansible/files/postgresql_config/postgresql.conf.j2:695`) both ship `pgaudit` in their PostgreSQL image.

### `F14` — `depth` — `docs/research/coverage.md:294,303,306,350`, `docs/research/integrations.md:422`
Categories [45] (Realtime/WebSockets drain, 4/10), [54] (API gateway, 1/10), and [57] (TCP/mTLS/MQTT ingress, 1/10) — plus Ledger's mTLS partner webhook marked unserved in `integrations.md:422` — need no second proxy or gateway because Traefik v3.8.0 (`traefik/traefik@fa947e6bbf`) is already picked on every routed machine (`growth.md:413`).
Change: wire Traefik v3.8.0's built-in primitives from existing declarations: (1) map `keep.stop.within` onto `entryPoints` `transport.lifeCycle.{requestAcceptGraceTimeout, graceTimeOut}` (`traefik/traefik@fa947e6bbf:pkg/config/static/static_config.go:229-237`) for WebSocket/SSE release drain ([45]); (2) expose `protocol: 'tcp'` and `clientCa` on `route(...)` over `tcp.routers` (`pkg/config/dynamic/tcp_config.go:16,74-92`, `tls.passthrough: true` for L4 MQTT/SNI, or `passthrough: false` with `tls.options.clientAuth` for mTLS termination); (3) wire `ForwardAuth` and per-instance `RateLimit` (`pkg/config/dynamic/middlewares.go:308,631`) for [54]. Precedents: Coolify (`coolify-docs@7e97a72`) and Kamal (`kamal-proxy@v0.10.3`) handle TLS termination and WebSocket drain in their single edge proxy. Caveat: `tls.passthrough: true` bypasses Traefik decryption and cannot combine with `clientAuth` or middlewares, and stock OSS Traefik `RateLimit` is per-instance (distributed multi-machine limits need app-side Valkey Lua or a plugin).

### `F15` — `decision` — `docs/DESIGN.md:230-232,239,249-252,1262`, `docs/research/observation.md:566`, `docs/research/shape-whole.md:18`, `docs/STANDARD.md:247`
Three catalog/observation disagreements: (1) `docs/DESIGN.md:230-232,239,249-252,1262` (decision [31]) still list ClickHouse as telemetry storage and SQLite/DuckDB/ClickHouse as catalog members with no owning phase in `STANDARD.md` section 06, while `observation.md` replaces ClickHouse with VictoriaMetrics/Logs/Traces + Grafana (400 MiB vs 721 MiB idle) and `shape-whole.md:18` defaults day one to Grafana Cloud; (2) open row [198] (`observation.md:566` [U14]) runs two alert evaluators (`vmalert` on `local`, Grafana Alerting on machines), duplicating rule compilation and semantics; (3) VictoriaMetrics v1.157.0 (`VictoriaMetrics/VictoriaMetrics@b3de77e8e2`, Apache-2.0, ~50 MiB idle) is already pinned in every environment and can also serve category [53] (Time series, where `behind/stores.md` R1 refused TimescaleDB on PG 19) as a dedicated instance with zero new catalog image.
New decision text: replace decision [31] with `observation.md` self-hosted Victoria + Grafana as default (with `grafana.cloud()` as hosted form) and mark `SQLite`/`DuckDB`/`ClickHouse` deferred outside the first build; run `vmalert` (`VictoriaMetrics/VictoriaMetrics@b3de77e8e2:app/vmalert/main.go:17-40`) as the single rule evaluator on both `local` and machines (firing into Grafana's Alertmanager / webhook), eliminating Grafana's separate rule-evaluation engine (settling open row [198] item [U14], subject to `Unverified:` 1 below); reuse the pinned VictoriaMetrics image when `timeseries()` enters.

### `F16` — `owner` — `docs/research/coverage.md:287,340`
Category [38] (Feature flags, 6/10 companies) proposes `flagd` (OpenFeature v0.9.0) as a new daemon (`coverage.md:340`), whereas every backend already holds typed `setting()`/`set()` (`docs/SHAPE.md:359-365`) for deploy-time flags plus PostgreSQL 19 and Valkey 9.2.0 (`valkey-io/valkey@e559aba103`, `CLIENT TRACKING` + pub/sub already granted by decision [279]) for live flags.
Options & cost: Option A (Recommended) serve deploy-time flags via `setting()`/`set()` and dynamic flags via a thin schema/Valkey pub-sub table (0 new daemon, 0 new memory/image; lacks OpenFeature gRPC/OFREP protocol); Option B run `flagd` as a catalog member (~25 MiB per machine, adds OpenFeature provider parity with LaunchDarkly for `hosting: 'vendor'`).

### `F17` — `refused` — Removing CoreDNS (`docs/research/growth.md:411`) in favor of Docker embedded DNS + Tailscale MagicDNS
Refused with fact: Docker fixes `--dns` at container create, Docker bridge aliases resolve on one host only, and Tailscale MagicDNS resolves host IPs rather than per-container subnet IPs across `10.210.<index>.0/24`; removing CoreDNS forces recreating every container when a second machine joins, breaking `docs/BRIEF.md:304` decision [70] (`growth.md:411,476`).

### `F18` — `refused` — Removing `zirbana relay` (`docs/research/integrations.md:360`) by verifying inbound webhooks in Traefik, or folding `kv()` onto the `stream`/`cache` Valkey instance, or removing `PgBouncer`
Refused with facts: (1) Traefik v3.8.0 (`traefik/traefik@fa947e6bbf`) has no native HMAC/Standard-Webhooks/Stripe/GitHub verifier middleware and cannot commit deliveries to PostgreSQL before returning `2xx` (`integrations.md:360`); (2) Valkey holds one `maxmemory-policy` per server (`valkey/src/config.c:3556`, decision [484]), `volatile-*` evicts TTL sessions/locks, and under `noeviction` a full stream refused 690/1,000 `kv()` sets (`work-model.md:349`); (3) removing `PgBouncer` breaks zero-loss live moves, which rely on `PAUSE`/`RESUME` (0.82 s write pause) because DNS repoint leaves held connections writing to a demoted primary (`growth.md:429,478`).

### `F19` — `refused` — Removing `crates/providers` by folding vendor option structs into `crates/document`
Refused with fact: vendor modules grow to own credentials, region maps, Terraform resource bindings, and webhook schemes (`integrations.md:372`, `growth.md:427`), and `docs/ARCHITECTURE.md:422,470,473` separates `providers` so `document` stays pure schema/check while `resolver` reads vendor capabilities directly (`F6`).

## Coverage Audit Across All 60 Categories (`docs/research/coverage.md:248-309`)

| Categories (`coverage.md` §04) | Standing & Agreement | Action / Finding |
| :--- | :--- | :--- |
| [01] Compute, [06] DNS, [08] Edge/CDN, [11] Secret store, [18] Builds, [20] CI, [21] Release/rollback, [22] Migrations, [25] Cache, [26] Schedules, [43] Rotation, [50] Residency, [51] Stream, [52] Vector | Planned or designed; joins open on landed crates | `F2`, `F4`, `F7`, `F8`, `F9`, `F10`, `F11` (and open rows [189], [193], [194]) |
| [02] Relational, [03] Queue, [04] Object storage, [41] Kept KV, [42] Search | Planned in phase [06]; concrete crate-join faults in `fcb727a` | `F1` (`Part::Kv`), `F2` (dropped options), `F3` (derived names), `F4` (uploads/secrets/labels), `F6` (RustFS/vendors), `F8` (`TLS`/`READ_URL`), `F11` (`pgmq`/`pg_partman` removal) |
| [05] Private network, [07] Certs, [09] LB, [10] Service addresses, [19] Registry, [23] Backups, [30] Data migrations, [31] Durable steps, [33] Replication, [48] Previews | Designed in 2026-11-24 docs with cross-doc contradictions | `F8` (landed [70] barriers), `F9` (`account`/`on`/`moves`/WireGuard vs Tailscale), `F10` (Zot/Spegel, `entry`/`command`, certs, backup, previews), `F11` (queues/steps), `F17` (CoreDNS kept) |
| [12] Identity, [27] Mail, [32] Outbound webhooks, [34] Payments webhooks, [37] Inbound webhooks, [44] Push/SMS | Designed in `integrations.md`, contradicted by `shape-whole.md` | `F11` (reconcile to `integrations.md`), `F18` (`zirbana relay` kept) |
| [13] Logs, [14] Metrics, [15] Dashboards/alerts, [16] Uptime, [17] Error tracking, [28] Collector, [29] Traces, [36] Cost, [47] Analytical, [53] Time series | `observation.md` & `delivery.md` vs `DESIGN.md` ClickHouse & `shape-whole.md` | `F15` (retire ClickHouse telemetry, single `vmalert` evaluator, VictoriaMetrics for [53]) |
| [24] Operator access, [35] Egress, [38] Feature flags, [39] Exports, [40] Audit, [45] Realtime, [49] Machine identity, [54] API gateway, [55] CDC, [57] TCP/MQTT | Unbuilt or proposing second services where picked members suffice | `F12` (Tailscale SSH/ACLs/exit), `F13` (PG 19 `pgaudit` + DuckDB), `F14` (Traefik drain/TCP/mTLS/rateLimit), `F16` (flags owner choice) |
| [46] Media limits, [56] Inference gateway, [58] Profiles, [59] GPUs/models, [60] Multi-region | Deferred past year one (`coverage.md:295,305-309`); process resource fields queued in `shape-whole.md:718` and `growth.md:431` | Agree across docs; no landed code touches them yet |

## 2. Findings Grouped by Consumer Set

- **Shapes & catalog (`types`, `providers`, `catalog`, `document`, `codegen`, `packages/*`)**: `F1`, `F3` (catalog part), `F6` (`providers`/`catalog` data), `F8` (`TLS`/`READ_URL`, `replicas`, `Request::Process`, `servers` inert), `F13` (`pgaudit` in `postgres.Dockerfile`), `F11` (`pgmq`/`pg_partman` removal once decided).
- **Resolver (`resolver`)**: `F1` (`Part::Kv`), `F2` (`ShareKind` + `Run`), `F3` (`Instance.name`), `F6` (`zirbana-providers` dep, all 7 vendor slots, RustFS refusal), `F8` (`By::Hosted`/`By::Several`/`By::NoNetwork`/`By::Routed` removals).
- **Planner, store & CLI (`store`, `planner`, `cli`)**: `F3` (`Plan::Placed` + `docker::part` + `store::Part` names), `F4` (`config_hash` uploads, `Wanted` redacted `Debug`, 53-char PG instance cap, `Kind::Instance` label), `F5` (`tend::trimmed` escaped path match), `F7` (`Plan::Placed` routes, `store` `NonZero<u16>` + typed `Share.secrets`, `emit`/`plan` `written.json` on rules/resolver refusals).
- **Specs & directing session (`docs/DESIGN.md`, `docs/SHAPE.md`, `docs/STANDARD.md`, `docs/research/*`)**: `F9`, `F10`, `F11`, `F12`, `F14`, `F15`, `F16` (reconcile the 2026-11-24 research docs before row [193] merges them).

## Closing

- **What changed and why**: Read-only audit at `BASE: fcb727a`; no repository file was edited. Proposed public shape changes and their readers:
  - `zirbana_document::Part::Kv` (`F1`): readers `crates/resolver/src/parts.rs`, `zirbana.schema.json`, `packages/{javascript,python}/zirbana`.
  - `zirbana_resolver::{ShareKind, Run, Instance}` (`F2`, `F3`): readers `crates/planner/src/plan.rs`, `tests/src/{catalog,placement,resolver}.rs`.
  - `zirbana_catalog::{derived_name, MAX_INSTANCE_NAME, interface}` (`F3`, `F4`, `F8`): readers `crates/document/src/app.rs`, `crates/resolver/src/parts.rs`, `crates/planner/src/{docker,plan}.rs`, `crates/store/src/record.rs`.
  - `zirbana_planner::docker::{Wanted, config_hash}` (`F4`): readers `crates/drivers/src/docker.rs`, `crates/cli/src/commands/{plan,apply}.rs`, `tests/src/docker.rs`.
  - `zirbana_store::record::{Instance, Share, Replaced}` (`F7`): readers `crates/store/src/file.rs`, `crates/planner/src/docker.rs`, `tests/src/store.rs`.
  - Refused alternatives: `F17` (removing CoreDNS), `F18` (removing `zirbana relay`, merging `kv()` onto stream/cache Valkey, removing `PgBouncer`), `F19` (folding `crates/providers` into `crates/document`), each with its measured/source fact above.
- **Breaks before and after**: None (read-only investigation).
- **Decisions of `docs/DESIGN.md` amended and open rows of `docs/STANDARD.md` section 08 closed/changed**:
  - `DESIGN.md` [31] (`:1262`): replace ClickHouse telemetry with VictoriaMetrics/Logs/Traces + Grafana (`F15`) and Zitadel identity (`integrations.md` [new-1]).
  - `DESIGN.md` [270] (`:1501`): append `valkey-kv` for `(Category::KeyValue, Member::Valkey)` (`F3`), or per-app naming if `work-model.md` [new-10] lands.
  - `DESIGN.md` [168], [170] (`:1399, :1401`): enforce in `resolver` via `zirbana-providers` and all 7 vendor slots (`F6`).
  - `STANDARD.md` row [188] (`:236`): append "and `resolver` currently accepts `members: [rustfs()]` without refusal though `catalog::FORMS` omits it (`F6`)."
  - `STANDARD.md` row [191]-[192] (`:240-241`): note `resolver::ShareKind` currently drops `Objects` and `Process.replicas` (`F2`).
  - `STANDARD.md` row [193] (`:242`): note the 11 contradictions across `shape-whole.md`, `growth.md`, `delivery.md`, `integrations.md`, `observation.md`, and `work-model.md` (`F9`-`F11`, `F15`) must settle before decisions enter `DESIGN.md`.
  - `STANDARD.md` row [194] (`:243`): add `Part::Kv` (`F1`), missing `TLS`/`READ_URL` (`F8`), `Process.replicas` on app row (`F8`), and `By::Unclustered`/`By::Hosted` refusals (`F8`).
  - `STANDARD.md` row [197] (`:246`): add `config_hash` upload exclusion, `Wanted` cleartext `Debug`, 53-char PG instance cap, and `container:` vs `instance:` `zirbana.name` mismatch (`F4`).
  - `STANDARD.md` row [198] (`:247`): settle [U14] by standardizing on `vmalert` as single evaluator (`F15`), pending `Unverified:` 1.
- **Spec lines contradicted by code at `fcb727a`**:
  - `docs/SHAPE.md:149-150,226-227` and `docs/DESIGN.md:1715` ([484]): `document::Part` omits `Kv` (`F1`).
  - `docs/DESIGN.md:1399` ([168]) and `docs/ARCHITECTURE.md:470`: `resolver` lacks `zirbana-providers` and hardcodes `offered()`/`membered()` (`F6`).
  - `docs/DESIGN.md:1401` ([170]): `resolver/src/parts.rs:78-84` inspects 4 of 7 vendor slots (`F6`).
  - `docs/DESIGN.md:1443` ([212]): `planner/src/docker.rs:208,318` writes `container:<instance>` instead of `instance:<instance>` (`F4`).
  - `docs/DESIGN.md:1501` ([270]): `planner/src/plan.rs:171` prints category slugs instead of derived instance names (`F3`).
  - `docs/DESIGN.md:1682` ([451]): `cli/src/commands/emit.rs:58` and `plan.rs:104` emit `written: None` for rule/resolver refusals (`F7`).
  - `docs/DESIGN.md:1758` ([527]), `:1762` ([531]), `:1764` ([533]): `resolver` drops `replicas` and `Objects` (`F2`) and `App.needs` lacks `ProcessReference` (`F8`).
- **Unverified**:
  1. Whether Grafana v13.3.2's embedded Alertmanager accepts `POST /api/alertmanager/grafana/api/v2/alerts` from `vmalert` v1.157.0 and dispatches its webhook template to `workflow_dispatch` (`F15`): settled by running `victoriametrics/vmalert:v1.157.0` with `-notifier.url=http://grafana:3000/api/alertmanager/grafana` against `grafana/grafana:13.3.2` and capturing one firing webhook POST.
  2. Whether `postgresql-19-pgaudit=19.0-2.pgdg13+1` installs cleanly inside `crates/catalog/src/postgres.Dockerfile` without breaking reproducible digest or `CREATE DATABASE ... TEMPLATE` (`F13`): settled by adding the package line in a scratch copy and running `live-tests/tests/postgres_image_holds_its_extensions.rs` and `member_image_reaches_one_digest.rs`.
  3. Whether Tailscale v1.104.7 `--ssh` combined with `"action": "accept"` for `tag:ci` and `"action": "check"` for human groups in `tailscale_acl` allows non-interactive `zirbana apply` from CI while prompting humans on `connect` (`F12`): settled by one live test against two tagged tailnet nodes.

