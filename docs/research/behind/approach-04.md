Preparing an isolated scratch copy of `6b9786e` with a copy-on-write build folder to verify the findings before writing the report.
Running the six unmodified `6b9786e` reproducers in the isolated scratch copy.
BASE: 6b9786e

# Approach Audit: Phase [04] (`catalog` and `resolver`)

Scope: [docs/STANDARD.md](docs/STANDARD.md) section 06 phase `[04]` at `6b9786e` — the member interface and members as data in `zirbana-catalog`, and `zirbana-resolver`'s form choice, derived shares, placement, replicas, host-port ownership, reverse proxy per machine, and refusals. (Note: `write_file` to `report.md` in scratch was blocked by a user-configured deny rule, so the complete report is returned here.)

### Standing unlanded findings from `docs/research/behind/` at `6b9786e`

Since earlier audits (`a1067f4` / `fcb727a`), commits `cef1d38` and `f246b68` landed half of [review-phase-04.md](docs/research/behind/review-phase-04.md) `F3` (`Run.on` is `NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>`, [processes.rs:22](crates/resolver/src/processes.rs#L22)), `F8` item 2 (unstated `replicas` defaults to `on.len()`, [processes.rs:82](crates/resolver/src/processes.rs#L82)), half of `F5` (`Plan::Placed` renders replica counts), `F10` item 4 (`twice` iterator), and [tests-resolver.md](docs/research/behind/tests-resolver.md) `P4` / [product-2.md](docs/research/behind/product-2.md) `F6` (`creatable` reads `postgres.extensions`, [catalog/src/lib.rs:235](crates/catalog/src/lib.rs#L235)).

The following phase `[04]` findings remain unlanded at `6b9786e` and are not repeated below:
- [review-phase-04.md](docs/research/behind/review-phase-04.md): `F1` (`collided` precedes `proxies`, skips empty-shares proxies, `ports(Rustfs)` is `&[]`), `F2` (`major(Traefik)` fails on `v3.8.0`), `F3` remainder ([processes.rs:91](crates/resolver/src/processes.rs#L91) `spread.flatten()` still drops `Run` on `By::Fewer`, suppressing `By::NoNetwork` and `Duplicate(Port)`), `F4` (`proxies` ignores `hosting: 'vendor'` and `environment.members`), `F5` remainder (`Plan::Placed` sort tie on multi-machine proxies, category slug vs `[270]` derived name, `routes: _` dropped), `F6` (`[531]`/`[542]`/`[543]` R2 bucket-option refusal, `holds`, `By::Form(Form)`), `F7` ([product.md](docs/research/behind/product.md) `F1`/`F2`/`F6`: missing `Part::Kv`, dropped `Postgres.structure`/`Objects`/`Queue.retention`/`Process.{entry,port}`, `Cache`/`Kv` conflated in `ShareKind::Prefix`, `resolver` lacks `zirbana-providers` and reads 4/7 vendor slots), `F8` remainder (multi-Valkey 6379 collision wall), `F9` (`traefik.pin` GHCR vs Docker Hub/ECR under `[524]`), `F10` remainder (clones, eager `derive(other)`, wide lines, stale doc comments).
- [tests-resolver.md](docs/research/behind/tests-resolver.md): `P1` (`routes()` omits `environment.routes` from `addresses`, missing cross-env clashes against other environments' derived routes).
- [product.md](docs/research/behind/product.md) / [product-2.md](docs/research/behind/product-2.md): `F3` (`derived_name`), `F4` (`config_hash` omits `uploads` / open row `[201]`, `Wanted` `Debug` leaks secrets, `{instance}-pgbouncer` > 63 chars, `zirbana.name` uses `container:` not `instance:`), `product-2.md` `F3` (`-s3.allowedOrigins=`), `F5` (`Stream` `retention` `[541]` / bucket options), `F6` (`postgres.pin` format vs `[540]`, `RETENTION` missing in `catalog::Property`).
- [approach-01-02.md](docs/research/behind/approach-01-02.md) `F7` (`By::Postgres` in `types`), [approach-03.md](docs/research/behind/approach-03.md) `F2`–`F3` (`document` vs `catalog`/`providers`), [structure-2.md](docs/research/behind/structure-2.md) `F7`/`F9` (duplicate `grouped`+filter and `split_digest`), and [stores.md](docs/research/behind/stores.md) `P1`/`P3`/`D4`.

---

## 1. Findings

### `F1` (`reduction`, `fault`, `structure`, `decision`) — Parse embedded `*.pin` files in `const fn` over `[540]`'s line format, dropping `serde_json`, `serde_path_to_error`, `thiserror`, `MajorError`, and `PartError::Pin`
- **Bears on**: [crates/catalog/Cargo.toml:19-23](crates/catalog/Cargo.toml#L19-L23), [crates/catalog/src/lib.rs:144-228](crates/catalog/src/lib.rs#L144-L228), [crates/catalog/src/postgres.pin:1-9](crates/catalog/src/postgres.pin#L1-L9), [crates/resolver/src/parts.rs:109](crates/resolver/src/parts.rs#L109), [crates/planner/src/docker.rs:142-143,301-314](crates/planner/src/docker.rs#L301-L314), [docs/DESIGN.md:1771](docs/DESIGN.md#L1771) (`[540]`).
- **What is wrong**: `zirbana-catalog` deserializes compile-time `include_str!("postgres.pin")` as JSON at runtime (`lib.rs:195`), dragging 3 dependencies (`serde_json`, `serde_path_to_error`, `thiserror`) into a 12-dependency data crate (`schemars 1.2.3/src/macros.rs:105` expands `json_schema!` via `$crate::_private::serde_json::json!`, needing no direct `serde_json`), hardcoding `#[serde(skip, default = "postgres_dockerfile")]` (`lib.rs:171-172`, which silently attaches Postgres's Dockerfile to any second built member), allocating `NEVec` and `BTreeMap` on every call, and causing `resolver/src/parts.rs:109` (`!major(member).is_ok_and(...)`) to convert internal pin/tag failures (such as `traefik.pin`'s `v3.8.0`) into user-facing `By::Catalog` refusals.
- **Peer evidence**: `biomejs/biome@caaa90bc83:crates/biome_analyze/src/rule.rs:94-120` stores closed rule catalogs as `const` structs over `'static` slices; `microsoft/aspire@8e5d6a8a0d` keeps pinned container tags as compile-time constants; `nonempty-collections 1.4.0/src/slice.rs:37,58` exposes `const fn NESlice::try_from_slice` and `const fn NESlice::first`.
- **Change**: Store `crates/catalog/src/postgres.pin` in decision `[540]`'s plain line-oriented format (repositories, `base <ref>@<digest>`, `epoch <seconds>`, optional `index <digest>`, `<platform> <manifest> <config>`), remove `serde_json`, `serde_path_to_error`, and `thiserror` from `crates/catalog/Cargo.toml`, delete `MajorError`, `PartError::Pin`, and `postgres_dockerfile`, and parse pins at compile time:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub repositories: NESlice<'static, &'static str>,
    pub base: &'static str,
    pub epoch: u64,
    pub platforms: &'static [(&'static str, Digests)],
    pub dockerfile: &'static str,
}

const fn split_first(text: &str, byte: u8) -> (&str, &str) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == byte {
            let (head, tail) = text.split_at(at);
            return (head, tail.split_at(1).1);
        }
        at += 1;
    }
    (text, "")
}

const fn split_last(text: &str, byte: u8) -> (&str, &str) {
    let bytes = text.as_bytes();
    let mut at = bytes.len();
    while at > 0 {
        at -= 1;
        if bytes[at] == byte {
            let (head, tail) = text.split_at(at);
            return (head, tail.split_at(1).1);
        }
    }
    ("", text)
}

const fn built_pin<const R: usize, const P: usize>(
    raw: &'static str,
    dockerfile: &'static str,
) -> ([&'static str; R], &'static str, u64, [(&'static str, Digests); P], &'static str) {
    let (mut repositories, mut repo_at) = ([""; R], 0);
    let (mut platforms, mut plat_at) = ([("", Digests { manifest: "", config: "" }); P], 0);
    let (mut base, mut epoch) = ("", None);
    let mut rest = raw.trim_ascii();
    while !rest.is_empty() {
        let (line, next) = split_first(rest, b'\n');
        rest = next.trim_ascii_start();
        let line = line.trim_ascii();
        if line.is_empty() { continue; }
        let (head, tail) = split_first(line, b' ');
        if tail.is_empty() {
            repositories[repo_at] = head;
            repo_at += 1;
        } else if head.as_bytes().eq_ignore_ascii_case(b"base") {
            base = tail.trim_ascii();
        } else if head.as_bytes().eq_ignore_ascii_case(b"epoch") {
            let Ok(value) = u64::from_str_radix(tail.trim_ascii(), 10) else { panic!("epoch is no integer") };
            epoch = Some(value);
        } else if head.as_bytes().eq_ignore_ascii_case(b"index") {
            // Optional multi-arch index digest line (decision 540).
        } else {
            let (manifest, config) = split_first(tail.trim_ascii(), b' ');
            assert!(!config.is_empty(), "platform line needs manifest and config digests");
            platforms[plat_at] = (head, Digests { manifest, config: config.trim_ascii() });
            plat_at += 1;
        }
    }
    assert!(repo_at == R && plat_at == P && !base.is_empty(), "incomplete built pin");
    let Some(epoch) = epoch else { panic!("built pin lacks epoch") };
    (repositories, base, epoch, platforms, dockerfile)
}

#[must_use]
pub const fn major(member: Member) -> NonZero<u16> {
    let reference = match pin(member) {
        Pin::Published(reference) => split_first(reference, b'@').0,
        Pin::Built(Built { repositories, .. }) => *repositories.first(),
    };
    let tag = split_last(reference, b':').1;
    let tag = match tag.as_bytes() { [b'v', ..] => tag.split_at(1).1, _ => tag };
    let Ok(value) = u16::from_str_radix(split_first(tag, b'.').0, 10) else { panic!("pin tag opens with no major") };
    let Some(major) = NonZero::new(value) else { panic!("pin tag major is zero") };
    major
}
const _: [NonZero<u16>; 5] = [major(Member::Postgres), major(Member::Valkey), major(Member::Seaweedfs), major(Member::Rustfs), major(Member::Traefik)];
```
Update [resolver/src/parts.rs:109](crates/resolver/src/parts.rs#L109) to `raised.filter(|raised| major(member) != *raised)` and [planner/src/docker.rs:302-305](crates/planner/src/docker.rs#L302-L305) to `match pin(member)` and slice lookup on `platforms`.
- **Structural cost**: 8 files edited (`catalog/Cargo.toml`, `catalog/src/{lib.rs,postgres.pin}`, `resolver/src/parts.rs`, `planner/src/docker.rs`, `tests/src/{catalog,parts}.rs`, `live-tests/tests/member_image_reaches_one_digest.rs`); removes 3 direct dependencies from `zirbana-catalog` (12 to 9); one incremental rebuild of `catalog` through `tests`.
- **Caveat**: Full compile/clippy/dylint/shear check of this snippet is listed in `Unverified:` because a user-configured deny rule blocked `write_file`/`edit_file` in scratch.

---

### `F2` (`fault`, `decision`) — Separate `UploadPolicy::{Replace, Seed}` so recreating Valkey stops clobbering `ACL SAVE` share users
- **Bears on**: [crates/catalog/src/valkey.rs:21-36](crates/catalog/src/valkey.rs#L21-L36), [crates/catalog/src/lib.rs:268-283](crates/catalog/src/lib.rs#L268-L283), [crates/drivers/src/docker.rs:250-266](crates/drivers/src/docker.rs#L250-L266), [crates/planner/src/docker.rs:341-344](crates/planner/src/docker.rs#L341-L344), [docs/DESIGN.md:1683,1724](docs/DESIGN.md#L1683) (`[452]`, `[493]`), [docs/STANDARD.md:247](docs/STANDARD.md#L247) (open row `[201]`).
- **What is wrong**: `valkey-io/valkey@9.2.0` (`334dd6cc8c`) atomically persists share users into `/data/users.acl` via `ACLSaveToFile` (`src/acl.c:3386-3437`) and loads that file at startup (`src/acl.c:3455-3496`, exiting 1 if both `aclfile` and CLI/config users are set), yet [drivers/src/docker.rs:254-266](crates/drivers/src/docker.rs#L254-L266) unconditionally extracts `Upload { path: "/data/users.acl" }` (holding only `user default`) onto the kept `/data` volume on every `Create`/`Recreate`, creating a `WRONGPASS` auth-outage window for every running app until post-gate share sync finishes and wiping all share users if `apply` aborts before sync.
- **Peer evidence**: `psviderski/uncloud@0d0abc4c93:internal/machine/caddyconfig/controller.go:186-191` writes a bootstrap file only when absent and preserves saved runtime config; `microsoft/aspire@8e5d6a8a0d:src/Aspire.Hosting.Valkey/ValkeyBuilderExtensions.cs:168-172` never overwrites persisted volume ACLs on container restart/recreate.
- **Change**: Add `UploadPolicy` to `catalog::Upload`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadPolicy {
    /// Container-layer config (e.g., `/etc/pgbouncer/*`): always uploaded and included in `config_hash`.
    Replace,
    /// Volume-resident bootstrap state (e.g., `/data/users.acl`): uploaded only when absent on the container's volume.
    Seed,
}
```
Set `UploadPolicy::Replace` in [postgres.rs:112-113](crates/catalog/src/relational_database/postgres.rs#L112-L113) and hash `Replace` uploads (path, uid, gid, SHA-256 of bytes) in [planner/src/docker.rs:341-344](crates/planner/src/docker.rs#L341-L344) (closing the upload half of open row `[201]`). Set `UploadPolicy::Seed` in [valkey.rs:33](crates/catalog/src/valkey.rs#L33); in [drivers/src/docker.rs:254-266](crates/drivers/src/docker.rs#L254-L266), skip any `Seed` entry where `docker.get_container_archive_info(name, ...)` (`bollard 0.21.1/src/container.rs:820`, `HEAD /containers/{id}/archive`) returns 200 (upload only on 404). Any rotated default password reconciles via `ACL SETUSER default` + `ACL SAVE` in the post-gate share procedure.

---

### `F3` (`reduction`, `structure`, `depth`) — Replace PostgreSQL-specific `Machine { server, pooler }` and `Steps::pooled` with generic `Machine<S> { units: NEVec<Unit<S>> }` and unified `const fn spec`
- **Bears on**: [crates/catalog/src/lib.rs:134-142,243-308](crates/catalog/src/lib.rs#L243-L308), [crates/catalog/src/relational_database/postgres.rs:69-117](crates/catalog/src/relational_database/postgres.rs#L69-L117), [crates/planner/src/docker.rs:185-195,268-300,375-435](crates/planner/src/docker.rs#L268-L300), [crates/planner/src/plan.rs:156-169](crates/planner/src/plan.rs#L156-L169), [crates/executor/src/lib.rs:14-15](crates/executor/src/lib.rs#L14-L15), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) section `06.4` row `[03]`.
- **What is wrong**: `Machine<S> { server: S, pooler: Option<S> }` hardcodes PostgreSQL's topology into the member interface, forcing [planner/src/docker.rs:270](crates/planner/src/docker.rs#L270) to synthesize `"{instance}-pgbouncer"` and `Steps::pooled` (`docker.rs:186`) — violating `06.4` row `[03]` ("Adding a member edits its own files and one list") for any second multi-container member (`pgbouncer_exporter` in `observation.md`, Valkey Sentinel, split SeaweedFS) — while `catalog::machine(...) -> Option<Machine>` conflates "no machine form" with "missing required secret" and splits member data across 4 parallel tables (`ports`, `pin`, `FORMS`, module constants).
- **Peer evidence**: `score-spec/score-compose@39369f65d3:internal/command/default.provisioners.yaml:165-217` lets each provisioner declare its own ordered container map with suffixes; `biomejs/biome@caaa90bc83:crates/biome_analyze/src/rule.rs:94-120` consolidates per-entry metadata into one `const` struct.
- **Change**: Replace `Machine` and `catalog::machine` with:
```rust
#[derive(Debug)]
pub struct Unit<S = Server> {
    /// Suffix appended as `<instance>-<suffix>`, or `None` for the primary container (`<instance>`).
    pub suffix: Option<&'static str>,
    /// Starts in `Steps::after` once primary containers pass readiness.
    pub after_primary: bool,
    pub server: S,
}

#[derive(Debug)]
pub struct Machine<S = Server> {
    pub units: NEVec<Unit<S>>,
}

pub fn machine(
    category: Category,
    member: Member,
    instance: &Name,
    secrets: &BTreeMap<Generated, SecretString>,
) -> Option<Result<Machine, Generated>>
```
In `postgres.rs`, emit `Unit { suffix: None, after_primary: false, server }` and `Unit { suffix: Some("pgbouncer"), after_primary: true, server: pooler }`. In [planner/src/docker.rs:185-195,268-300,375-435](crates/planner/src/docker.rs#L268-L300), remove `"-pgbouncer"`, derive aliases from `unit.suffix`, and rename `Steps::pooled` to `Steps::after`, partitioning units by `after_primary`. Consolidate `ports`, `pin`, and `stop_within` (`F8`) into `pub const fn spec(member: Member) -> MemberSpec`.
- **Structural cost**: 8 production files (`catalog/src/{lib,valkey,relational_database/postgres,object_storage/seaweedfs}.rs`, `planner/src/{docker,plan}.rs`, `executor/src/lib.rs`, `cli/src/commands/apply.rs`) and 5 test files (`tests/src/{parts,members,docker,executor}.rs`, `live-tests/tests/postgres_image_holds_its_extensions.rs`); one workspace rebuild of `catalog` through `executor`.

---

### `F4` (`decision`, `reduction`, `depth`) — Eliminate fixed private-IP backend host ports (`[528]`), keeping `collided()` for public/static entrypoints alone
- **Bears on**: [crates/resolver/src/parts.rs:124-139](crates/resolver/src/parts.rs#L124-L139), [crates/catalog/src/lib.rs:134-142](crates/catalog/src/lib.rs#L134-L142), [crates/store/src/record.rs:121-155](crates/store/src/record.rs#L121-L155), [docs/DESIGN.md:1759](docs/DESIGN.md#L1759) (`[528]`, `[533]`), [docs/BRIEF.md](docs/BRIEF.md) (`[70]`).
- **What is wrong**: Extending [review-phase-04.md](docs/research/behind/review-phase-04.md) `F8`'s multi-Valkey wall, publishing cross-machine-read parts on fixed upstream ports (`5432`/`6432`, `6379`, `8333`) of the machine's private IP (`[528]`) also blocks (a) two PostgreSQL or SeaweedFS instances on one data machine, (b) `replicas > 1` on any process read cross-machine under `[533]`, and (c) zero-downtime start-beside releases (`DESIGN.md` section `09.3` falls back to stop-first whenever a host port is bound), even though `local` already solves backend port ownership dynamically in [store/src/record.rs:121-155](crates/store/src/record.rs#L121-L155).
- **Peer evidence**: `psviderski/uncloud@0d0abc4c93:internal/machine/network/ip.go:11-22` assigns a distinct Docker container subnet per machine routed over WireGuard, eliminating backend host ports altogether; `hashicorp/nomad@359056d766:nomad/structs/network.go:509-555` + `scheduler/feasible/rank.go:244-257` separates static `ReservedPorts` (checked for collision) from allocated `DynamicPorts` for backend services; `basecamp/kamal@e3ec7b6253:lib/kamal/commands/app.rb:16-35` binds zero host ports on app containers.
- **Change**: Amend `[528]` to either (a, recommended) route a unique per-machine Docker bridge subnet over the account's Tailscale/WireGuard network (`--advertise-routes`), publishing zero host ports for backend parts and inter-machine processes so `replicas` and start-beside deploys work everywhere, or (b) allocate non-colliding private-IP host ports per machine via the state store (`store::record::ported` generalized beyond `127.0.0.1`). Scope [resolver/src/parts.rs:124-139](crates/resolver/src/parts.rs#L124-L139) `collided()` strictly to fixed public entrypoints (`80`, `443`) and any future explicit static host ports.

---

### `F5` (`decision`, `depth`) — Settle open row `[165]` and `[530]` TLS behind Cloudflare proxy via Origin CA or Traefik v3.8.0 `DNS-01` + ACME `Profile`
- **Bears on**: [crates/resolver/src/processes.rs:79,98-108](crates/resolver/src/processes.rs#L98-L108), [crates/catalog/src/traefik.pin:1](crates/catalog/src/traefik.pin#L1), [docs/DESIGN.md:1271,1760-1761](docs/DESIGN.md#L1760) (`[40]`, `[529]`, `[530]`), [docs/STANDARD.md:226](docs/STANDARD.md#L226) (open row `[165]`).
- **What is wrong**: Open row `[165]` asks whether Traefik's `TLS-ALPN-01` (`tlsChallenge`) works behind a Cloudflare `proxied: true` record under `[530]`, which is impossible by protocol: Cloudflare terminates TLS at its edge and never forwards `acme-tls/1` ALPN (RFC 8737) to origins, and single-host HTTP/TLS challenges also block multi-machine routed processes under `[70]`.
- **Peer & server evidence**: `basecamp/kamal@e3ec7b6253:lib/kamal/configuration/role.rb:160-164` (`ensure_one_host_for_ssl`) refuses ACME SSL on >1 host without custom certs for this exact reason; `psviderski/uncloud@0d0abc4c93:internal/machine/caddyconfig/controller.go:135-184` routes across all machines over the mesh; `traefik/traefik@v3.8.0` (`8be77b01c1`) natively exposes Cloudflare `DNSChallenge` (`pkg/provider/acme/provider.go:69,107-123`, with recursive NS propagation checks disabled by default since v3.8.0 PR `#13830`) and Let's Encrypt ACME `Profile` (`provider.go:51`, required for `coverage.md` `[T03]` 64/45-day short-lived certificate schedules).
- **Change**: Close open row `[165]` by amending `[530]`: issue an OpenTofu-managed `cloudflare_origin_ca_certificate` for `Form::Proxied` origins (requiring zero Cloudflare DNS API tokens on machines, Cloudflare SSL mode Full Strict), OR adopt Traefik v3.8.0 `dnsChallenge` (`provider: cloudflare`) uniformly across `self`, `vendor`, and future multi-machine routes (`[70]`), configuring Traefik ACME `profile` / `certificatesDuration` when phase `[07]` emits proxy config.

---

### `F6` (`fault`, `decision`, `reduction`) — Remove ambient cross-environment vendor scanning (`[170]`) that breaks sibling environments and infers R2 from DNS zones
- **Bears on**: [crates/resolver/src/parts.rs:80-95](crates/resolver/src/parts.rs#L80-L95), [docs/DESIGN.md:1401](docs/DESIGN.md#L1401) (`[170]`), [docs/research/behind/open-questions.md](docs/research/behind/open-questions.md) row `[03]`.
- **What is wrong**: [parts.rs:85-86](crates/resolver/src/parts.rs#L85-L86) maps `account.zones` (`Zone::Cloudflare`) to `Vendor::Cloudflare` (`ObjectStorage`) and harvests `other.backup` and `other.forms` from every sibling environment, so adding `staging.backup = backblaze.b2(...)` breaks untouched `prod` with `By::Vendors`, and declaring `account.zones = [cloudflare.zone(...)]` beside `account.store = backblaze.b2(...)` falsely activates Cloudflare R2 and fails `hosting: 'vendor'` with `By::Vendors` (both verified live on `6b9786e`: `probe_audit_sibling_env_backup_breaks_unrelated_vendor_prod ... ok` and `probe_audit_dns_zone_triggers_r2_and_collides_with_b2_store ... ok`).
- **Peer evidence**: `radius-project/radius@cb037b81aa:pkg/recipes/configloader/environment.go:370-406,456-502` scopes `RecipePacks` strictly per environment with zero sibling-environment leakage; `score-spec/score-compose@39369f65d3:internal/provisioners/core.go:325-334` resolves strictly from the active environment's provisioner list.
- **Change**: Amend `[170]` to replace ambient scanning and `hosting: 'vendor'` inference with explicit backend-level `forms` defaults overridden per category by `environment.forms` (removing `By::Vendors` and `By::NoVendor`); or, if `hosting: 'vendor'` stays, narrow [parts.rs:85-86](crates/resolver/src/parts.rs#L85-L86) to storage/category forms of `account.store` and the active `environment` alone:
```rust
let vendors = account.iter().flat_map(|account| account.store.iter().map(bucket))
    .chain(environment.backup.iter().map(bucket))
    .chain(environment.forms.iter().copied())
    .collect::<BTreeSet<_>>();
```

---

### `F7` (`fault`, `depth`) — Fix four unrecorded resolver/document faults (`forms`+`members` silent drop, cross-category/out-of-env `serves` queue, shared-queue default asymmetry, dropped `[282]` queue roles)
- **Bears on**: [crates/resolver/src/parts.rs:87-116,180-234](crates/resolver/src/parts.rs#L180-L234), [crates/document/src/environment.rs:329,344-353](crates/document/src/environment.rs#L344-L353).
- **What is wrong**: Four distinct correctness bugs bypass refusal or drop required resolution output (first three verified live on `6b9786e` — `test result: ok. 6 passed; 0 failed; finished in 0.01s`):
  1. `forms: ["cloudflare.r2"]` + `members: ["rustfs"]` (or `hosting: "vendor"` + `members: ["rustfs"]`) returns `Ok` and silently drops `rustfs` (`probe_audit_forms_and_members_silently_drops_rustfs ... ok`), because [parts.rs:96-116](crates/resolver/src/parts.rs#L96-L116) never refuses a stated `environment.members` entry whose category resolves to `Form::Vendor(_)`.
  2. `instance(bucket, "media", { serves: [queue("uploads")] })` passes `decoded()` and `placed()` silently as an empty idle bucket (`probe_audit_bucket_instance_serving_shared_queue_passes_silently ... ok`), because [document/src/environment.rs:329,347](crates/document/src/environment.rs#L329) checks `requested(name)` across all backend apps without checking `instance.part == Part::Postgres` or `environment.apps`.
  3. `instance(postgres, "main")` (`serves: None`, serving `app:b`) beside `instance(postgres, "own", { serves: ["app:a"] })` when both apps pass `queue("uploads")` silently assigns `uploads` to `own` (`probe_audit_shared_queue_asymmetry_between_default_and_serves_instance ... ok`), whereas writing explicit `serves: ["app:b"]` on `main` fails `Refusal::Duplicate`, because [parts.rs:184,191](crates/resolver/src/parts.rs#L184) treats `passed()` as higher priority than an unserved default instance that also holds a passing app.
  4. [parts.rs:204-222](crates/resolver/src/parts.rs#L204-L222) validates each requesting app/key's login role length for a named queue (`roles`) and discards `roles` before returning `Share`, forcing [collided:127](crates/resolver/src/parts.rs#L127) to re-scan `document.apps` and depriving Phase 06 S7/S9 of the per-request login roles required by decision `[282]`.
- **Peer evidence**: `score-spec/score-compose@39369f65d3:internal/provisioners/core.go:325-334` validates strict resource type matching; `radius-project/radius@cb037b81aa` returns 409 on ambiguous competing resource bindings.
- **Change**:
  1. In [resolver/src/parts.rs:87-96](crates/resolver/src/parts.rs#L87-L96), refuse every `stated` in `environment.members` where `form(membered(*stated).0)` resolves to `Ok(Some(vendor))` as `Refusal::Unhonored { subject: within, field: Field::Members, by: By::Form(vendor) }`.
  2. In [document/src/environment.rs:329,344-353](crates/document/src/environment.rs#L344-L353), scope `requested(environment, name)` to apps running in `environment` and refuse `Serve::Shared(_)` when `instance.part != Part::Postgres`.
  3. In [resolver/src/parts.rs:182-193](crates/resolver/src/parts.rs#L182-L193), when `naming` is empty for a shared queue, compute the set of instances that each passing app in `runs` resolves to (explicit `Serve::App` else the unserved default instance) and refuse `Refusal::Duplicate` whenever >1 instance holds a passing app.
  4. Carry `readers: NEBTreeSet<Owner>` on `ShareKind::Queue { readers: NEBTreeSet<Owner> }` (joining every app/key requesting that queue in `requested()`), letting `collided()` read `readers` directly and feeding S7/S9's `[282]` per-request login roles.

---

### `F8` (`fault`, `depth`) — Give self-hosted part instances slow-store `stop.within` defaults (`08.2[05]`), guard `Instance.keep.ready`, and narrow `local` to `Resources<(), Member>`
- **Bears on**: [crates/resolver/src/parts.rs:107](crates/resolver/src/parts.rs#L107), [crates/resolver/src/local.rs:19,26](crates/resolver/src/local.rs#L19), [crates/resolver/src/lib.rs:29,48](crates/resolver/src/lib.rs#L29), [crates/types/src/keep.rs:31-47,212-218](crates/types/src/keep.rs#L212-L218), [docs/DESIGN.md:712](docs/DESIGN.md#L712) (section 08.2 row `[05]`).
- **What is wrong**: [parts.rs:107](crates/resolver/src/parts.rs#L107) resolves every self-hosted part with `Stop::default()` (`within: 10s`, [types/src/keep.rs:217](crates/types/src/keep.rs#L217)), verified live on `6b9786e` (`probe_audit_postgres_keep_stop_defaults_to_10s ... ok`), contradicting [DESIGN.md:712](docs/DESIGN.md#L712) row `[05]` ("Stop time limit of a slow store") and risking `SIGKILL` during a PostgreSQL checkpoint flush; `Instance.keep` ([document/src/environment.rs:154](crates/document/src/environment.rs#L154)) also silently accepts user `keep.ready` with no refusal or precedence over `catalog::Server.ready` (`DESIGN.md` 06.2[07]); and `resolver::resolved` returns `Resources<Option<Id<{ Kind::Machine }>>, Member>` (`local.rs:19`), leaving `Some(machine)` representable where `local` has no machines.
- **Change**: Parameterize `Stop<W = Option<Duration>>` (defaulting `None` to `10s` for processes/containers/daemons and to `catalog::spec(member).stop_within` — `60s` PostgreSQL, `30s` Valkey/SeaweedFS, `10s` Traefik — for self-hosted parts in [parts.rs:107](crates/resolver/src/parts.rs#L107)), refuse user-stated `keep.ready` on `Instance` (catalog owns member readiness), and return `Result<Resources<(), Member>, NEVec<Refusal>>` from [resolver/src/local.rs:19](crates/resolver/src/local.rs#L19) (`|_| Ok(())` in `kept`).

---

### Refused Alternatives

- **`R1` (`refused`) — Runtime registration (`inventory`/`typetag`) for `catalog` members** (`vectordotdev/vector@c879bd6774`): Adds crates and link-time ctor complexity while forfeiting compile-time exhaustiveness across `Category`/`Member` for a closed, compile-time-known catalog.
- **`R2` (`refused`) — External YAML/Go-template provisioner specs** (`score-spec/score-compose@39369f65d3:internal/provisioners/templateprov/template.go:35-170`): Introduces runtime template errors, drops `SecretString` type safety, and violates [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 04.1 ("no template holds logic").
- **`R3` (`refused`) — Pulling member images by mutable tag (`postgres:19`, `valkey/valkey:9.2`)** (`microsoft/aspire@8e5d6a8a0d`, `score-spec/score-compose@39369f65d3`): Breaks pinned reproducibility required by [docs/DESIGN.md](docs/DESIGN.md) `[482]`, `[524]`, and Trial `[38]`.
- **`R4` (`refused`) — Merging `resolver::local` into `resolver::placed` as a synthetic 1-machine environment**: `local` resolves host-OS `Launchd`/`Systemd` with `Scope::User`, enforces `local`-only process port collisions (`[255]`), has no routes/proxies/vendors/network, and outputs `Resources<(), Member>` instead of `Placement`.

---

## 2. Findings Grouped by Consumer Set

1. **Catalog pin & member interface (`F1`, `F3`, `F8` `stop_within`)** — Consumers: `zirbana-catalog`, `zirbana-resolver`, `zirbana-planner`, `zirbana-executor`, `zirbana-cli`, `zirbana-tests`, `zirbana-live-tests`. Lands compile-time `pin`/`major`, generic `Machine<S> { units }`, `Steps::after`, and `MemberSpec` in one rebuild.
2. **Part upload policy & config hash (`F2`, open row `[201]`)** — Consumers: `zirbana-catalog`, `zirbana-planner`, `zirbana-drivers`, `zirbana-tests`, `zirbana-live-tests`. Lands `UploadPolicy::{Replace, Seed}`, `HEAD /containers/{id}/archive` guard for `/data/users.acl`, and `Replace` upload hashing in `config_hash`.
3. **Document & resolver semantics (`F6`, `F7`, `F8` `Stop`/`ready`/`Resources<(), Member>`)** — Consumers: `zirbana-types`, `zirbana-document`, `zirbana-resolver`, `zirbana-planner`, `zirbana-cli`, `zirbana-tests`. Lands scoped vendor resolution, `forms`+`members` refusal, `serves` queue validation + symmetry, `ShareKind::Queue { readers }`, slow-store `stop.within`, and `Resources<(), Member>`.
4. **Machine-phase architecture decisions (`F4`, `F5`)** — Specs only before phase `[07]`/`[10]`: amends `[528]` and `[530]`, closes open row `[165]`.

---

## Closing

- **What changed and why**: Read-only audit; zero repository files changed. Proposed public shape changes and all readers:
  - `catalog::{Built, Pin, pin, major}` (`F1`, removing `MajorError` and `planner::docker::PartError::Pin`): read by `crates/resolver/src/parts.rs`, `crates/planner/src/docker.rs`, `tests/src/{catalog,parts}.rs`, `live-tests/tests/member_image_reaches_one_digest.rs`.
  - `catalog::Upload { policy: UploadPolicy, .. }` (`F2`): read by `crates/catalog/src/{valkey,relational_database/postgres}.rs`, `crates/planner/src/docker.rs`, `crates/drivers/src/docker.rs`, `tests/src/{parts,members}.rs`.
  - `catalog::{Machine, Unit, machine, spec}` and `planner::docker::Steps::after` (`F3`): read by `crates/catalog/src/{lib,valkey,relational_database/postgres,object_storage/seaweedfs}.rs`, `crates/planner/src/{docker,plan}.rs`, `crates/executor/src/lib.rs`, `crates/cli/src/commands/apply.rs`, `tests/src/{parts,members,docker,executor}.rs`, `live-tests/tests/postgres_image_holds_its_extensions.rs`.
  - `resolver::ShareKind::Queue { readers }` (`F7`): read by `crates/resolver/src/parts.rs`, `tests/src/{catalog,placement}.rs`.
  - `types::Stop<W = Option<Duration>>` and `resolver::local::resolved -> Result<Resources<(), Member>, NEVec<Refusal>>` (`F8`): read by `crates/document/src/local.rs`, `crates/resolver/src/{lib,local,parts,processes,rules}.rs`, `crates/planner/src/{docker,supervisor}.rs`, `crates/cli/src/commands/{plan,apply}.rs`, `tests/src/{catalog,docker,local,resolver}.rs`.
  - Refused alternatives evaluated and rejected: runtime registration (`R1`), YAML/Go-template provisioners (`R2`), mutable upstream tags (`R3`), and merging `local` into `placed` (`R4`).
- **Breaks before and after**: None (read-only audit). Live reproducers executed against unmodified `BASE: 6b9786e` in an isolated scratch archive (`cargo test -p zirbana-tests --lib probe_audit -- --nocapture`, exit 0, `test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 2355 filtered out; finished in 0.01s`): `probe_audit_sibling_env_backup_breaks_unrelated_vendor_prod`, `probe_audit_forms_and_members_silently_drops_rustfs`, `probe_audit_postgres_keep_stop_defaults_to_10s`, `probe_audit_dns_zone_triggers_r2_and_collides_with_b2_store`, `probe_audit_bucket_instance_serving_shared_queue_passes_silently`, `probe_audit_shared_queue_asymmetry_between_default_and_serves_instance`. Scratch archive removed afterward.
- **Decisions amended and `docs/STANDARD.md` section 08 rows closed/changed**:
  - `docs/DESIGN.md` `[170]` (`F6`): `A category takes the form its environment's forms names, else the backend's forms default, else its self-hosted member; no environment reads another environment's backup or forms, and a DNS zone implies no object-storage vendor.`
  - `docs/DESIGN.md` `[452]` (`F2`): `A file a part reads at start declares UploadPolicy::Replace (container-layer config, always uploaded and covered by config_hash) or UploadPolicy::Seed (volume-resident bootstrap state, uploaded only when absent on the container's volume by HEAD /containers/{id}/archive).`
  - `docs/DESIGN.md` `[493]` (`F2`): `Valkey's /data/users.acl is uploaded with UploadPolicy::Seed holding the default user alone; share users enter by ACL SETUSER and ACL SAVE and survive container recreates without a WRONGPASS window, while default-password updates reconcile via ACL SETUSER default and ACL SAVE.`
  - `docs/DESIGN.md` `[528]` (`F4`): `Backend parts and inter-machine processes bind no fixed host ports on a machine's private address — reached either over per-machine container subnets advertised on the account's private network or via store-allocated dynamic private ports — leaving Refusal::Duplicate of Subject::Port for fixed public entrypoints (80, 443) and explicit static host ports alone.`
  - `docs/DESIGN.md` `[530]` (`F5`): `The hosted form of a reverse proxy keeps ports 80 and 443 on each targeted machine behind proxied DNS records using an OpenTofu-managed Cloudflare Origin CA certificate (zero DNS tokens on machines) or Traefik v3.8+ DNS-01 with ACME profile support, never TLS-ALPN-01.`
  - `docs/DESIGN.md` `[540]` (`F1`): `postgres.pin is a plain line-oriented file (repository lines, base, epoch, optional index, and one <platform> <manifest> <config> line per platform) parsed at compile time by const fn pin and const fn major, with zero runtime JSON or pin-error path.`
  - `docs/STANDARD.md` section 08 row `[165]` (`F5`, **closed**): TLS-ALPN-01 cannot complete behind Cloudflare `proxied: true` (edge terminates TLS and drops `acme-tls/1`); settled by amended `[530]` (`cloudflare_origin_ca_certificate` or Traefik v3.8.0 `dnsChallenge` + ACME `profile`).
  - `docs/STANDARD.md` section 08 row `[201]` (`F2`, **changed**): Upload half closed by hashing `UploadPolicy::Replace` entries into `config_hash` while keeping `UploadPolicy::Seed` volume state unhashed; only Lima's 3 s port-forward teardown window remains open.
- **Spec lines contradicted by code**:
  - [docs/DESIGN.md:712](docs/DESIGN.md#L712) (section 08.2 row `[05]`): [crates/resolver/src/parts.rs:107](crates/resolver/src/parts.rs#L107) assigns `10s` `stop.within` to self-hosted PostgreSQL/Valkey/SeaweedFS instances (`F8`).
  - [docs/DESIGN.md:1771](docs/DESIGN.md#L1771) (`[540]`): [crates/catalog/src/postgres.pin:1-9](crates/catalog/src/postgres.pin#L1-L9) is JSON parsed at runtime instead of `[540]`'s line format (`F1`).
  - [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (section 06.4 row `[03]`): [crates/planner/src/docker.rs:186,270](crates/planner/src/docker.rs#L270) hardcodes `"{instance}-pgbouncer"` and `Steps::pooled` outside `catalog` (`F3`).
- **Unverified**:
  - `F1` compile, lint, and dependency-pruning verification (blocked in scratch by user-configured `write_file`/`edit_file` deny rule): after applying `F1` in a `.claude/tools/check.sh` sandbox, run `cargo clippy -p zirbana-catalog -p zirbana-resolver -p zirbana-planner -p zirbana-tests --all-targets && cargo dylint --all -p zirbana-catalog -p zirbana-resolver -p zirbana-planner -p zirbana-tests --fail-on-no-libraries -- --lib --bins --tests && cargo doc -p zirbana-catalog -p zirbana-resolver -p zirbana-planner --no-deps --document-private-items && cargo shear --deny-warnings --check-test-targets -p zirbana-catalog && cargo nextest run -p zirbana-tests -E 'test(/catalog|placement|parts|members/)'`.
  - `F2` live `HEAD /containers/{id}/archive` behavior on an unstarted container mounting an existing volume holding `/data/users.acl`: run a live-test case in `live-tests/tests/parts_start_under_up.rs` recreating Valkey after `ACL SETUSER` + `ACL SAVE` and asserting `get_container_archive_info` returns 200 and the share user authenticates immediately after container start with zero `WRONGPASS` window.

