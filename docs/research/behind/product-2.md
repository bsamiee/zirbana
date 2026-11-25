BASE: 01a8f6b

## Standing `docs/research/behind/product.md` (`fcb727a`) Status at `01a8f6b`

- **Landed**: `decisions-to-write.md` §§08–12 merged into [docs/DESIGN.md](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md) `[537]`–`[546]` plus 30 amendments (`1a0ca09`, `45a7f79`). `F9` (`network` + `forms`, Tailscale, `place`, derived moves), `F10` (embedded registry, `entry` list, Origin CA + DNS-01, `pr-<n>`, derived backup), and `F11` (thin `stripe.events`, `identity` roles, `mail`, named queues) settled in [docs/research/shape-whole.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md) §05.1 — though `behind/second-round-shape-whole.md` subsequently overturned `[new-1]`, `[new-5]`, and `[new-13]`, and [crates/catalog/src/postgres.Dockerfile](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/postgres.Dockerfile) + `postgres.rs` at `01a8f6b` still carry `pgmq` and `pg_partman`.
- **Partially landed**: `F2` (`resolver::Run.on` became `BTreeMap<Id<{ Kind::Machine }>, NonZero<u16>>` + `Field::Replicas`/`By::Fewer` in `0344219`; `ShareKind` and `Run` drops remain); `F8` (replica spread `[528]`–`[529]` landed in `0344219`; `TLS`/`READ_URL`/`place` remain paper-only in `shape-whole.md`); `F12` (Tailscale SSH + `WhoIs` in `shape-whole.md` `[new-2]`; exit node remains open at [shape-whole.md:587](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L587)); `F15` (single `vmalert` + Victoria in `shape-whole.md` `[new-10]`, unlanded in `DESIGN.md` `[31]` and code).
- **Still unlanded at `01a8f6b`** (not repeated below): `F1` (`document::Part` omits `Kv`), `F2` remainder, `F3` (derived instance names), `F4` (four `planner::docker` faults), `F5` (`tend::trimmed` raw path match), `F6` (`resolver` lacks `providers`, `rustfs()` unrefused), `F7` (`Plan::Placed` drops routes, `store::record` `u16` & `BTreeMap<String, SecretString>`, `emit`/`plan` `written: None`), `F8` code sites (`catalog::interface`, `Process.replicas`, `App.needs` `ProcessReference`), `F13` (`pgaudit` + DuckDB), `F14` (Traefik drain/TCP/mTLS/RateLimit), `F16` (feature flags owner choice).

## 1. Findings (Ranked by What Each Removes or Completes)

### `F1` — `fault` — [docs/research/shape-whole.md:623](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L623) (`[new-1]`), [docs/research/bucket-options.md:62-63](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L62-L63), [bucket-options.md:300](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L300) (`[new-5]`), [crates/document/src/account.rs:90-99](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/account.rs#L90-L99), [live-tests/tests/bucket_lock_refuses_a_second_holder.rs:229-239](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/bucket_lock_refuses_a_second_holder.rs#L229-L239)

Trial 04 (`e32c13d`, `bucket_lock_refuses_a_second_holder.rs:230-235,253`) proved Backblaze B2 answers `501 NotImplemented` to every `If-None-Match` and `If-Match` so B2 cannot hold the engine's lock (`phase-07-plan.md:272`), yet `shape-whole.md` `[new-1]` derives the state store from the one backend vendor offering object storage while `bucket-options.md` `[new-5]` tells any company with `cloudflare.zone(...)` and `versions: true` (Shop, Ledger) to add `forms: [backblaze.b2()]` — creating an unresolvable check/plan deadlock (empty backend `forms` refuses two object-storage vendors; backend `backblaze.b2()` refuses the state lock; backend `cloudflare.r2()` refuses `versions: true` in environments inheriting it) while `crates/document/src/account.rs:90-99` still accepts `backblaze.b2` in `account.store`.

Change: separate conditional-lock eligibility from object-storage `forms` derivation (`Form::holds_lock` true for `Cloudflare` and Hetzner, false for `Backblaze`), refuse `Bucket::Backblaze` in `account.store` at check time, and narrow `shape-whole.md` `[new-1]`'s state-store vendor filter to lock-capable forms:

```rust
// crates/types/src/lib.rs (with Form moved from document per [543])
impl Form {
    #[must_use]
    pub const fn holds_lock(self) -> bool {
        matches!(self, Self::Cloudflare)
    }
}
```
```rust
// crates/document/src/account.rs:128-144 (add beside repeats/unstored)
let unstored_lock = account.and_then(|a| match &a.store {
    Some(Bucket::Backblaze(_)) => Some(Refusal::Unhonored {
        subject: Subject::Account, field: Field::Store, by: By::Form(Form::Backblaze),
    }),
    _ => None,
});
```
In `shape-whole.md` `[new-1]`, derive stored state from backend vendors whose object-storage form passes `holds_lock()`, so `cloudflare.zone(...)` plus environment `forms: [backblaze.b2()]` derives R2 for state while serving versioned buckets from B2.

### `F2` — `fault` — [docs/DESIGN.md:1777](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1777) (decision `[546]`), [docs/research/phase-06-plan.md:147](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-06-plan.md#L147)

Decision `[546]` sets `hostaddr(Ipv4Addr::LOCALHOST)` and omits `.host(...)` and `.application_name(...)`, but `sqlx-postgres` 0.9.1 (`src/options/mod.rs:73,110,504-507` and `src/connection/stream.rs:44-55`) populates `self.host` from `PGHOST` and `self.application_name` from `PGAPPNAME`, then evaluates `options.make_socket_path()` (`self.host.original().starts_with('/')`) *before* inspecting `options.hostaddr`, so `PGHOST=/var/run/postgresql` in the caller's environment dials a Unix domain socket and ignores `hostaddr`.

Change: amend decision `[546]` to match `phase-06-plan.md:147` and overwrite `host` and `application_name` while keeping the `PGOPTIONS` refusal (because `PgConnectOptions::options()` appends rather than overwrites at `sqlx-postgres-0.9.1/src/options/mod.rs:484-492`):

```rust
let options = PgConnectOptions::new_without_pgpass()
    .host("127.0.0.1")
    .hostaddr(Ipv4Addr::LOCALHOST)
    .port(port)
    .username(user)
    .password(password.expose_secret())
    .database(database)
    .application_name("zirbana")
    .ssl_mode(PgSslMode::Disable);
```

### `F3` — `fault` — [docs/DESIGN.md:1496](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1496) (decision `[265]`), [crates/catalog/src/object_storage/seaweedfs.rs:21](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/object_storage/seaweedfs.rs#L21), [docs/research/bucket-options.md:148](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L148), [bucket-options.md:296](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L296) (`[new-3]`), [docs/research/phase-06-plan.md:376](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-06-plan.md#L376)

Decision `[265]` (amended in `45a7f79`) and `phase-06-plan.md:376` set `-s3.allowedOrigins=` empty so buckets without a rule answer `403`, `crates/catalog/src/object_storage/seaweedfs.rs:21` omits `-s3.allowedOrigins` (where `seaweedfs@4.55` `weed/command/server.go:187` defaults to `*`), and `bucket-options.md:148,296` write no CORS rule under `local` relying on old `[265]`'s server-wide `*` — so landing `[265]` in `seaweedfs.rs` breaks every browser upload under `local` with `403` (`seaweedfs@4.55` `weed/s3api/cors/middleware.go:41-64` falls back to global origins only when a bucket holds no rule).

Change: pass `-s3.allowedOrigins=` in `crates/catalog/src/object_storage/seaweedfs.rs:21` so every SeaweedFS server starts closed by default, AND have S8 write one `local`-only bucket CORS rule allowing `GET`, `HEAD`, `PUT`, and `POST` from `*` (keeping one server flag list across all environments), amending `[265]` and `bucket-options.md` `[new-3]`:

```rust
// crates/catalog/src/object_storage/seaweedfs.rs:21
let flags = [
    "-ip=127.0.0.1", "-ip.bind=0.0.0.0", "-s3", "-s3.port=8333",
    "-volume.preStopSeconds=1", "-master.telemetry=false",
    "-s3.autoCreateBucket=false", "-s3.iam.readOnly=false", "-s3.allowedOrigins=",
];
```

### `F4` — `fault` — [docs/DESIGN.md:1512](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1512) (decision `[281]`), [docs/DESIGN.md:1776](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1776) (decision `[545]`), [docs/research/bucket-options.md:165](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L165), [bucket-options.md:302](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L302) (`[new-6]`)

Decisions `[281]` and `[545]` create one SeaweedFS IAM user named `b` (the bucket name) and retire a share by `SetUserStatus Status=Inactive` on `b` (`seaweedfs@4.55` `weed/s3api/s3api_embedded_iam.go:1869-1891`), which breaks `bucket-options.md` `[new-6]`'s shared named buckets (`bucket('images')` passed by two apps) where two needs collide on user `images` and retiring one app's need disables every other sharing app's live credentials.

Change: separate bucket resource `b` (spelled from the bucket's `Owner`: backend name when named, else `<app>-<key>`) from per-need IAM user `u` (always spelled from `Owner::App { app, key }`): call `CreateBucket(b)` once per bucket, then `CreateUser(u)`, `CreateAccessKey(u)`, `PutUserPolicy(u, b)`, and on retirement `SetUserStatus(UserName=u, Status=Inactive)`, amending `[281]` and `[545]`.

### `F5` — `fault` — [docs/DESIGN.md:1564](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1564) (`[333]`), [docs/DESIGN.md:1772-1774](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1772-L1774) (`[541]`–`[543]`), [docs/research/bucket-options.md:300](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L300), [bucket-options.md:324-329](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L324-L329), [crates/document/src/app.rs:108-137](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/app.rs#L108-L137), [crates/document/src/account.rs:103](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/account.rs#L103), [crates/types/src/refusal.rs:92-161](file:///Users/bardiasamiee/Developer/zirbana/crates/types/src/refusal.rs#L92-L161), [crates/catalog/src/lib.rs:69-81](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/lib.rs#L69-L81), [crates/codegen/src/description.rs:149-162](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/description.rs#L149-L162)

At `01a8f6b`, four decisions (`[333]`, `[541]`–`[543]`) are contradicted by both the code (`Request::Stream` is still unit at `app.rs:109,256,269`; `catalog::interface(Stream)` returns `QUEUE` without `"RETENTION"` at `catalog/src/lib.rs:72,78`; `Form` stays in `document/src/account.rs:103`; `By::Hosted` stays in `refusal.rs:199` and `resolver/src/parts.rs:104`; `Field` has no bucket-option variants; `codegen::description::Role` has no `Forms` variant; `document` has no `holds()`) AND by `bucket-options.md` (`Objects` still carries `cors`/`Origin` and lacks `name`, while `[542]`/`[543]` and `phase-06-plan.md` S8/S10 still assume `cors` exists and R2 refuses `public` per `[531]`).

Change: reconcile `[542]`/`[543]` with `bucket-options.md` before S8/S10 generate SDK goldens — drop `cors`, `Origin`, and `Rule::Origin`; add `name: Option<Name>` to `Objects` (`positional: ["name"]`); move `Form` to `types`; add `Field::{Public, Expire, Versions}` and `By::Form(Form)`; add `const fn holds(form: Form) -> Held` (`public: true` for R2 & B2, `versions: false` for R2 alone); add `Role::Forms(Vec<Form>)` in `codegen`; change `Request::Stream` to `Request::Stream(Stream { retention })` per `[541]`; add `"RETENTION"` to `STREAM` and `"PUBLIC_URL"` (when public) to `BUCKET` in `catalog::interface`:

```rust
// crates/catalog/src/lib.rs:69-81
const BUCKET: &[&str] = &["ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY", "PUBLIC_URL"];
const STREAM: &[&str] = &["STORE", "URL", "NAME", "RETENTION"];
```
```rust
// crates/document/src/app.rs:127-137
pub struct Objects {
    #[schemars(with = "Option<String>")]
    pub name: Option<Name> = None,
    pub public: bool = false,
    pub expire: Option<Days> = None,
    pub versions: bool = false,
}
```

### `F6` — `fault` — [docs/DESIGN.md:1445](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1445) (`[214]`), [docs/DESIGN.md:1674](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1674) (`[443]`), [docs/DESIGN.md:1771](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1771) (`[540]`), [crates/catalog/src/postgres.pin:1](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/postgres.pin#L1), [crates/catalog/src/postgres.Dockerfile:9](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/postgres.Dockerfile#L9), [crates/catalog/src/lib.rs:86-128](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/lib.rs#L86-L128), [crates/planner/src/docker.rs:204-205](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/docker.rs#L204-L205)

Code at `01a8f6b` breaks `[540]`, `[214]`, and `[443]` across four coupled sites: `postgres.pin` is still one line (`postgres:19@sha256:...`), `postgres.Dockerfile:9` hardcodes `FROM postgres:19@sha256:...` instead of `ARG BASE` / `FROM ${BASE}`, `catalog::image`/`major` (`lib.rs:86-122`) and `planner::docker::part` (`docker.rs:204-205`) split one `@` rather than reading `[540]`'s multi-line pin and hashing `sha256:<store-digest>`, and `catalog::UNINSTALLABLE` (`lib.rs:127`) still checks a 3-item blacklist instead of `include_str!("postgres.extensions")`.

Change: switch `postgres.Dockerfile:9` to `ARG BASE` / `FROM ${BASE}`, move `postgres.pin` to `[540]`'s format read by one `catalog::postgres_pin()` parser (returning repositories, epoch, base, and per-platform manifest/config digests so `planner::docker::part` hashes `sha256:<digest>` per `[214]`), and replace `UNINSTALLABLE` with:

```rust
// crates/catalog/src/lib.rs:127
const EXTENSIONS: &str = include_str!("postgres.extensions");
#[must_use]
pub fn creatable(extension: &str) -> bool { EXTENSIONS.lines().any(|line| line == extension) }
```

### `F7` — `fault` — [docs/research/phase-07-plan.md:299](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L299), [phase-07-plan.md:633](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L633) (`[new-8]`) vs [docs/research/shape-whole.md:625](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L625) (`[new-2]`)

`phase-07-plan.md` `[new-8]` (`:633`) runs `tailscaled` on machines alone, removes `ARCHITECTURE.md` §03 row `[03]`, and connects CI and operators directly to each machine's public port 22 via `russh` and static SSH keys, directly contradicting `shape-whole.md` `[new-2]` (`:625`), which relies on Tailscale SSH `tailscale_acl` rules (`accept` for `tag:ci`, `check` for humans) to eliminate static operator SSH keys — a flow `russh` over public port 22 cannot perform (`tailscale@v1.104.7` `ssh/tailssh/tailssh.go:490,526-533` enforces peer tailnet identity and interactive `HoldAndDelegate` + `SendAuthBanner` check-mode URLs inside the tailnet).

Change: settle one reach model before phase `[07]` S3 starts: keep `phase-07-plan.md` `[new-8]`'s direct SSH reach for engine deploys (matching `uncloud@v0.22.0` `pkg/client/connector/ssh.go:53-90`, which tunnels daemon sockets over SSH without requiring callers to join the WireGuard mesh), remove Tailscale SSH from `shape-whole.md` `[new-2]` for engine/CI deploys, and keep Tailscale SSH strictly as an optional human shell rule.

### `F8` — `fault` — [docs/research/shape-whole.md:153](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L153), [shape-whole.md:296](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L296), [shape-whole.md:629-647](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L629-L647), [shape-whole.md:711-720](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L711-L720) vs [docs/research/bucket-options.md:292-294](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L292-L294), [docs/research/phase-07-plan.md:211](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L211), [phase-07-plan.md:256](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L256), [phase-07-plan.md:390-392](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L390-L392), [phase-07-plan.md:421](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L421), [docs/DESIGN.md:1501](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1501), [tests/ahead/s2/spellings.rs:31](file:///Users/bardiasamiee/Developer/zirbana/tests/ahead/s2/spellings.rs#L31)

The four 2026-11-25 rewrites contradict across five product joins blocking phase `[R]` and phase `[07]`:
1. **Host label affix**: `shape-whole.md:153,633` (`[new-6]`) prefixes route hosts (`staging-api`, `staging-auth`) and suffixes `hooks-staging`, while `bucket-options.md:292,294` (`[new-1]`–`[new-2]`) suffixes every host (`images-staging`, `s3-staging`), including routed buckets.
2. **Derived instance names**: four names compete — `postgres` (`DESIGN.md:1501`), `main` (`shape-whole.md:629`), `valkey-key-value` (`tests/ahead/s2/spellings.rs:31`), and per-app `web-kv` (`shape-whole.md:296`), while `crates/planner/src/plan.rs:173` prints `Category::Display`.
3. **Backup immutability**: `phase-07-plan.md:421` assumes a B2 `b2_application_key` lacking `deleteFiles`, while `shape-whole.md:647` (`[new-13]`) derives the first backup target at the state vendor — which `F1` proves must be R2, where no delete-less key exists (extending `behind/second-round-shape-whole.md` F1).
4. **Route & proxy scope**: `phase-07-plan.md` S12 (`:211,:390-392`) still targets `route(zone, target)` + `account.zones`, omitting `environment.zone`, `route(bucket)`, `route(identity)`, `s3.<zone>` proxy/DNS/CoreDNS, and Cloudflare URL-rewrite/Cache rules from `shape-whole.md` `[new-14]` and `bucket-options.md` `[new-1]`–`[new-2]`.
5. **Moves**: `phase-07-plan.md` S20 (`:256`) builds explicit `moves` for PostgreSQL/Valkey alone, ignoring `shape-whole.md` `[new-5]` (derived moves) and `bucket-options.md` `[new-7]` (bucket moves scheduled into S20 at `:339`).

Change: standardize **one** label rule (`<label>-<host>.<zone>` everywhere: `staging-api`, `staging-hooks`, `staging-s3`, `staging-images`), freeze one derived-name table in `[270]` (`main` or `postgres` in `[R]`; `valkey-kv` for `kv()`, updating `tests/ahead/s2/spellings.rs:31`), resolve `shape-whole.md` `[new-13]`'s backup immutability to explicit `backup` or R2 retention-only lock on a separate bucket with no mutable lock files, and rebase `phase-07-plan.md` S1–S20 on `[R]` slice `[05]` before coding S1.

### `F9` — `fault` — [docs/research/phase-07-plan.md:157-159](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L157-L159), [phase-07-plan.md:271-272](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L271-L272), [live-tests/tests/bucket_lock_refuses_a_second_holder.rs:216-239](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/bucket_lock_refuses_a_second_holder.rs#L216-L239)

`phase-07-plan.md:271` releases a unit lock with an unconditional plain `DELETE` claiming R2 has no conditional delete (and `:157-159,:272` still mark B2/R2 conditional headers unverified), contradicting Trial 04 (`e32c13d`, `bucket_lock_refuses_a_second_holder.rs:224-225,253`), which proved R2 enforces `If-Match` on `DELETE` (`412 Precondition Failed`, leaving the newer holder's lock intact) — whereas plain `DELETE` lets a paused run that lost its lock to break-glass unlock delete the active holder's lock (`opentofu@v1.13.10` `internal/backend/remote-state/s3/client.go:531-553` at least reads and verifies `lockInfo.ID` before calling `DeleteObject`, and R2/SeaweedFS enforce it atomically in one request).

Change: release locks with `DELETE` carrying `If-Match: <acquired-etag>` (keeping the `GET` + verify-ID fallback of `opentofu@v1.13.10` only if Hetzner's live trial proves it ignores `If-Match` on `DELETE`), and mark Trial 04 settled in `phase-07-plan.md` §§02.3/04.1/08. *Caveat*: Hetzner Object Storage's conditional `DELETE` behavior stays `Unverified` until a Hetzner bucket is tested.

### `F10` — `reduction` — [docs/DESIGN.md:1775](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1775) (decision `[544]`), [docs/STANDARD.md:84](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L84) (row `[24]`), [Cargo.toml:99](file:///Users/bardiasamiee/Developer/zirbana/Cargo.toml#L99), [docs/research/phase-07-plan.md:92](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L92), [phase-07-plan.md:267](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L267)

Decision `[544]` and `STANDARD.md` row `[24]` prescribe `rusty-s3` with feature `rustcrypto` (pulling `hmac` 0.13 and two more crates), contradicting `Cargo.toml:99` and `phase-07-plan.md:92,267`, which already pin `rusty-s3 = { version = "0.12.0", default-features = false, features = ["aws-lc-rs"] }` reusing `hyper-rustls`'s already-linked `aws-lc-rs` 1.19.0 with zero extra crypto crates.

Change: amend decision `[544]` and `STANDARD.md` row `[24]` from `rustcrypto` to `aws-lc-rs`, matching `Cargo.toml:99` (`md-5` 0.11 stays for S3 `Content-MD5` alone).

### `F11` — `reduction` — [docs/research/bucket-options.md:185-205](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L185-L205), [bucket-options.md:252](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L252), [bucket-options.md:304](file:///Users/bardiasamiee/Developer/zirbana/docs/research/bucket-options.md#L304) (`[new-7]`)

`bucket-options.md` pulls an entire `rclone` v1.76.0 container image (`:252`) solely for `versions: false` bucket moves while requiring a Rust `ListObjectVersions` + `GetObject` + `PutObject` transfer path over `rusty-s3` + `hyper` for `versions: true` (`:204`, because `rclone@v1.76.0` `backend/s3/s3.go:1821-1823` cannot combine version-history listing with version-preserving copy) — and `behind/second-round-bucket-options.md` F1 already showed `rclone`'s `--update` window still loses deletes and same-size/same-second overwrites.

Change: delete `rclone` from `bucket-options.md:185-186,252,304` and run both `versions: false` and `versions: true` bucket moves through one engine transfer loop over `rusty-s3` + `hyper` (`ListObjectsV2` / `ListObjectVersions`, `ETag` + `LastModified` comparison, streaming multipart copies, and pre-cutover delete sync), removing an external image pin, container lifecycle, and second S3 client.

### `F12` — `reduction` — [docs/DESIGN.md:1625-1628](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1625-L1628) (`[394]`, `[397]`), [docs/DESIGN.md:1713](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1713) (`[482]`), [docs/DESIGN.md:1771](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1771) (`[540]`), [docs/STANDARD.md:109](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L109) (row `[49]`), [Cargo.toml:100](file:///Users/bardiasamiee/Developer/zirbana/Cargo.toml#L100), [docs/research/phase-07-plan.md:623](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L623) (`[new-3]`)

The plans maintain two separate BuildKit transports — quiet `/build` with `serde_urlencoded` raw query rewriting, a 600 s head-wait exception (`[397]`), and a `base` pin pre-pull (`[540]`) for `postgres.Dockerfile`, beside `Control.Solve` over gRPC (`bollard-buildkit-proto` + `tonic`) for every app image (`phase-07-plan.md` `[new-3]`) — where `serde_urlencoded` (`STANDARD.md` row `[49]`) and `[540]`'s pre-pull exist solely because quiet `/build` lacks sessions and `bollard-stubs` omits `moby` exporter fields.

Change: once phase `[07]` S9 lands `Control.Solve`, build `postgres.Dockerfile` through the same `Control.Solve` call, removing quiet `/build`, `serde_urlencoded` (`Cargo.toml:100`, `STANDARD.md` row `[49]`), `[397]`'s 600 s special case, and (if verified) `[540]`'s `base` pre-pull line. *Caveat*: depends on verifying `Control.Solve` pulls `FROM` with no session (`Unverified` below, matching `phase-07-plan.md` 04.9[04]).

### `F13` — `owner` — [docs/research/shape-whole.md:627](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L627) (`[new-3]`), [docs/research/phase-07-plan.md:93-95](file:///Users/bardiasamiee/Developer/zirbana/docs/research/phase-07-plan.md#L93-L95), [docs/STANDARD.md:85-86](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L85-L86) (rows `[25]`, `[26]`)

`shape-whole.md` `[new-3]` makes `age`-encrypted bucket records + OS-keychain operator keys the **default** secret store, while `phase-07-plan.md:93-95` shows `age` 0.12.1 and `age` `main` both fail `deny.toml` (13 duplicate crates + `RUSTSEC-2026-0374` / `thiserror` 1), `STANDARD.md` §03 has no OS-keychain crate row, and `gix` 0.91.0 fails `deny.toml` on three `hashbrown` versions even though `git` is already required locally for `git daemon` (`ARCHITECTURE.md:184`).

Options:
- **A (recommended for phase `[07]`)**: Fetch Go `filippo.io/age` under `ARCHITECTURE.md` §03 (BSD-3-Clause, 0 Cargo bans) and call local `git` for snapshots (removing `STANDARD.md` rows `[25]`–`[26]`); keep Doppler as S2 default until an OS-keychain mechanism is picked for `[new-3]`.
- **B**: Encrypt stored state with `aws-lc-rs` X25519 + ChaCha20-Poly1305 (0 new Cargo crates, loses `age` CLI interoperability).
- **C**: Block phase `[07]` S1/S9 waiting for upstream `age` and `gix` releases that pass `deny.toml`.

### `F14` — `refused` — Removing `rusty-s3` for `object_store` / `opendal` / `reqsign` or hand-rolled SigV4

Refused: `phase-07-plan.md:92` and `STANDARD.md:84` verified all seven S3 crates fail `deny.toml`, while `rusty-s3` 0.12.0 with `aws-lc-rs` adds one crate beside `quick-xml` and handles SigV4 query canonicalization and `UNSIGNED-PAYLOAD` without duplicating crypto or XML stacks.

### `F15` — `refused` — Dropping conditional `If-None-Match` locks to keep Backblaze B2 as a state store (Pulumi DIY lock pattern)

Refused: `pulumi@v3.277.0` `pkg/backend/diy/lock.go:64-112` writes per-process lock objects into a prefix and lists siblings to check contention, leaving an uncloseable TOCTOU window between two concurrent `apply` runs; atomic `If-None-Match: *` + `If-Match` (`opentofu@v1.13.10` `internal/backend/remote-state/s3/client.go:325`, proven live in Trial 04 on R2 and SeaweedFS) guarantees exclusion without an external lock database.

### `F16` — `refused` — Dropping `postgres.extensions` (`[443]`) for live Docker checks or the 3-item `UNINSTALLABLE` list

Refused: resolving must stay pure without Docker (`ARCHITECTURE.md:80`), and the 3-item list passed nonexistent extensions while refusing valid ones (`DESIGN.md:1674`); `include_str!("postgres.extensions")` verified by trial `[12]` is the minimal pure source of truth.

## 2. Findings Grouped by Consumer Set

- **Group A (`types` + `document` + `catalog` + `codegen` + `resolver`)**: `F1` (`holds_lock`, refuse B2 in `account.store`), `F3` (`seaweedfs.rs` `-s3.allowedOrigins=`), `F5` (`Form` to `types`, `By::Form`, `Field::{Public, Expire, Versions}`, `Objects` without `cors` + `name`, `holds()`, `Role::Forms`, `Request::Stream(Stream)`, `RETENTION` + `PUBLIC_URL`), `F6` (`postgres.pin`, `postgres.Dockerfile`, `Pin` parser, `creatable()` over `postgres.extensions`).
- **Group B (`store` + `planner` + `drivers` + `live-tests`)**: `F2` (`PgConnectOptions` `.host` + `.application_name`), `F3` (S8 `local` bucket CORS rule), `F4` (per-need SeaweedFS IAM user `u` distinct from bucket `b`), `F6` (`planner::docker::part` hashing `sha256:<store-digest>`), `F9` (`DELETE` with `If-Match: <etag>`), `F12` (unify `postgres.Dockerfile` onto S9 `Control.Solve`, drop `serde_urlencoded`).
- **Group C (`docs/DESIGN.md`, `docs/STANDARD.md`, `docs/research/*`, `tests/ahead/*`)**: `F1`, `F7`, `F8`, `F9`, `F10`, `F11`, `F13` (settle spec/plan contradictions before phase `[R]` and phase `[07]` S1; align `tests/ahead/s2/spellings.rs:31`).

## Closing

- **What changed and why**: Read-only audit; no repository file changed (`write_file` to `SCRATCH/agents/investigate-product-2/report.md` is denied by harness permissions, so this final message is the complete report). Proposed public shape changes and readers:
  - `Form` moved from `zirbana_document` to `zirbana_types` (`F1`, `F5`) with `const fn holds_lock(self) -> bool` — readers: `document`, `resolver`, `codegen`, `tests`.
  - `zirbana_types::{Field::{Public, Expire, Versions}, By::Form(Form)}` replacing `By::Hosted` (`F5`) — readers: `document`, `resolver`, `cli`, `tests`.
  - `zirbana_document::{Objects { name, public, expire, versions }, Request::Stream(Stream)}` removing `Origin`, `Rule::Origin`, and `Objects.cors` (`F5`) — readers: `document`, `resolver`, `codegen`, `packages/javascript`, `packages/python`, `tests`.
  - `zirbana_catalog::{interface, creatable, postgres_pin}` adding `"RETENTION"` to `Stream`, `"PUBLIC_URL"` to `ObjectStorage`, replacing `UNINSTALLABLE` (`F5`, `F6`) — readers: `resolver`, `planner`, `codegen`, `drivers`, `tests`.
  - Refused alternatives: replacing `rusty-s3` (`F14`: all 7 S3 crates fail `deny.toml`), Pulumi-style non-conditional locking for B2 (`F15`: TOCTOU race), dropping `postgres.extensions` (`F16`: breaks pure resolver or misses invalid names).
- **Breaks before and after**: None (read-only audit).
- **`docs/DESIGN.md` decisions amended & `docs/STANDARD.md` §08 rows closed/changed**:
  - `DESIGN.md` `[265]`: add `under local the engine writes one bucket CORS rule allowing GET, HEAD, PUT, and POST from * so the server flag -s3.allowedOrigins= stays empty everywhere` (`F3`).
  - `DESIGN.md` `[281]` & `[545]`: change IAM user name from bucket `b` to per-need `u` (`spelled` from the app's need `Owner`), keeping `CreateBucket(b)` once per bucket and `SetUserStatus Status=Inactive` on `u` (`F4`).
  - `DESIGN.md` `[542]` & `[543]`: drop `cors` / `Field::Cors`; `holds(Form)` returns `public: true` for R2 and B2 and `versions: false` for R2 alone (`F5`).
  - `DESIGN.md` `[544]`: replace `rustcrypto` with `aws-lc-rs` (`F10`).
  - `DESIGN.md` `[546]`: add `.host("127.0.0.1")` and `.application_name("zirbana")` before `hostaddr(Ipv4Addr::LOCALHOST)` (`F2`).
  - `STANDARD.md` §03 row `[24]`: replace `with rustcrypto` with `with aws-lc-rs` (`F10`).
  - `STANDARD.md` §08 row `[169]`: close the R2 and B2 lock-contract half (settled by Trial 04 `e32c13d`); narrow remaining work to SeaweedFS presign + Hetzner conditional `PUT`/`DELETE` (`F9`).
  - `STANDARD.md` §08 row `[192]`: narrow from `public, cors, expire, or versions` to `public, expire, or versions` (`F5`).
- **Spec lines contradicted by code at `01a8f6b`**:
  - `docs/DESIGN.md:1496` (`[265]` `-s3.allowedOrigins=`) vs `crates/catalog/src/object_storage/seaweedfs.rs:21` (flag omitted).
  - `docs/DESIGN.md:1564` (`[333]` `RETENTION`) vs `crates/catalog/src/lib.rs:72,78` (`RETENTION` absent).
  - `docs/DESIGN.md:1674` (`[443]` `postgres.extensions`) vs `crates/catalog/src/lib.rs:127` (`UNINSTALLABLE`).
  - `docs/DESIGN.md:1771` (`[540]` multi-line `postgres.pin`, `ARG BASE`) vs `crates/catalog/src/postgres.pin:1`, `crates/catalog/src/postgres.Dockerfile:9`, `crates/catalog/src/lib.rs:86-122`, `crates/planner/src/docker.rs:204-205`.
  - `docs/DESIGN.md:1772` (`[541]` `{ "stream": { ... } }`) vs `crates/document/src/app.rs:109,256,269`.
  - `docs/DESIGN.md:1773-1774` (`[542]`–`[543]` `holds`, `Role::Forms`, `Form` in `types`, `By::Form`, bucket `Field`s) vs `crates/document/src/account.rs:103`, `crates/types/src/refusal.rs:92-161,199`, `crates/resolver/src/parts.rs:104`, `crates/codegen/src/description.rs:149-162`.
  - `docs/DESIGN.md:1775` (`[544]` `rustcrypto`) & `docs/STANDARD.md:84` vs `Cargo.toml:99` (`aws-lc-rs`).
- **Unverified**:
  - `Unverified:` whether Hetzner Object Storage enforces `If-Match` on `DELETE` and `PUT` (`F9`); settles with a `Vendor::Hetzner` case added to `cargo nextest run -p zirbana-live-tests --test bucket_lock_refuses_a_second_holder`.
  - `Unverified:` whether BuildKit `Control.Solve` with no session pulls a public `FROM` base image without pre-pulling via `create_image` (`F12`, matching `phase-07-plan.md` 04.9[04]); settles with a `Control.Solve` build of `crates/catalog/src/postgres.Dockerfile` after `docker rmi` of the pinned `base` image.

