BASE `186da48`, read again at `6b9786e`, where the target gained question [26] and `integrations.md` its third round. Mode `draft`, stance `adversary`. Seven Opus readers read every `ARGUED_IN` file whole and checked vendor facts on the web on 2026-11-25. I read the root documents, `coverage.md`, `shape-whole.md`, and `second-round-owner-picks.md` myself. Nothing in the repository was edited, and the harness refused a report file, so the report is here only.

## 1. Verdict

`fix`. Each question has one form the evidence selects. The draft's flaw is that it presents several forms as equal when three rounds of `shape-whole.md` and the third round of `integrations.md` already settled them with facts. It also leaves out four facts that change answers:
- VictoriaTraces is pre-1.0.
- Grafana Cloud no longer loads rule files.
- No managed PostgreSQL 19 vendor holds pgmq.
- `second-round-work-model-2.md` returned `overturn`, and `work-model.md` never answered it.

## 2. Answers

Each answer gives the form, what a consumer writes, the fact that selects it, the cost to a company with no money, and what stays unverified.

### 2.1 [01] Root of vendors and stores

- **Form:** `network` and `forms` on the backend, with no `account` and no `vendors` list (`shape-whole.md` [new-1], [new-2]).
- **Derived slots:**
  - The repository comes from the Git remote.
  - DNS comes from each environment's `zone`.
  - State and the first backup target come from the object-storage form in `forms`.
  - Secrets are age over the state bucket, unless `forms` names `doppler.project()`.
- **Writes:** `backend('tally', { network: tailscale.tailnet(), forms: [cloudflare.r2(), resend.mail()], ... })`
- **Fact:** every `account` field except the tailnet and a hosted secret store repeats something the definition already holds (`SHAPE.md:109`, zones on environments). A `vendors` list hid each slot behind a catalog order (`shape-whole.md:736`).
- **Cost:** none, and one sign-up fewer, because no secret vendor is needed.
- **Caveats:**
  - The settings of `github.repository({ visibility, merge })` lose their home. The GitHub App of [new-11] should hold them as repository settings with defaults.
  - `second-round-shape-whole.md` F2 asks for a stable locator so that a vendor change cannot point state at an empty bucket. `growth.md` [new-15]'s `ZIRBANA_STATE` repository variable is that locator and belongs in [new-1].
  - `BRIEF.md` section 05 row [01] and decision [29] change, and so do DESIGN [44], [162] and [180].
- **Unverified:** whether GitHub's manifest flow works from a CLI (`shape-whole.md` 05.3 row [01]). One run against a throwaway repository settles it.

### 2.2 [02] What places a thing on a machine

- **Form:** `place(thing, { on, replicas })` alone.
  - `thing` is a process, container, daemon, instance, or a builder passed uncalled.
  - `on` is a hard constraint.
  - Whatever no row places is placed by memory and spread, and recorded (`growth.md` [new-1], `shape-whole.md` [new-4]).
- **Writes:** nothing with one machine or with a hundred. One row places a thing somewhere else.
- **Fact:** a process row cannot hold `on`, so `place` is needed either way, and `on` beside it would be two words for one concept (`SHAPE.md` rule [04]).
- **Contrary reading:** the strongest one is the owner's "a filed to set a host" (`ORIGIN.md:36`). A `place` row is that field, and the default host is derived rather than stated.
- **Correction:** `growth.md:454`'s short form `place(process, machine)` is a second form and has to go.
- **Unverified:** whether derived placement stays the same across engine releases. A golden test from a fixed recorded state settles it.

### 2.3 [03] `hosting` beside `forms`, and one instance at a vendor

- **Form:** `forms` alone, and `hosting` leaves.
  - The backend's `forms` sets each category everywhere, and an environment's `forms` states only a difference.
  - One instance that differs from its category is `place(<instance>, { on: neon.postgres() })`, because `on` says where a thing runs, whether a machine or a hosted form.
- **Fact:** `hosting: 'vendor'` resolves to "the one vendor offering it", which `forms` already states outright. Two statements of one choice break "one choice, stated once" (`growth.md:532`).
- **Contradiction to fix:** `shape-whole.md:149` moves all three PostgreSQL instances with `forms`, while `growth.md:33` moves one with `place`. Both are right at two scopes: `forms` moves a category and `place` moves one instance.
- **Caveat:** under `verify-full` a hosted `HOST` must be the vendor's own name. That contradicts `shape-whole.md:147` (see `growth.md:156` and second round F6).

### 2.4 [04] Where `replicas` is stated

- **Form:** on the `place` row alone.
  - Where nothing states a count, there is one copy, placed by the engine.
  - A `place` row whose `on` lists machines takes one copy per listed machine as its default.
- **Fact:** app rows run in every environment, so a count there forces `local` and staging to the production number (`growth.md:62`). Under this form, growing to several machines adds machine rows and changes no other row (`BRIEF.md` section 08 row [12]).
- **Decision text:** decision [527] moves to the `place` row, and `By::Several` and `By::Routed` leave (`resolver/environment.rs:37`).
- **Caveat:** a company that wants high availability writes one `place` row with `replicas`. That is a new declaration, which `coverage.md` section 05 accepts.

### 2.5 [05] What a cluster asks a consumer to write

- **Form:** `scheduling: 'cluster'` alone.
  - **Servers:** three in the location that holds the most machines, or one where it holds fewer than three, and the choice is recorded.
  - **Images:** K3s's embedded registry, with every image a kept release names held as an archive in the backup bucket (`growth.md` [new-7] to [new-10]).
- **Fact:** a pod pulled an archive dropped on the server in 263 ms with no registry, and etcd servers should share one location (`growth.md:203`).
- **Cost:** about 569 MiB per K3s server, from an earlier round, so a 4 GB machine keeps about 2.5 GB.
- **Caveats:**
  - Losing quorum stops scheduling everywhere.
  - An embedded mirror is no durable registry until the archives are kept and a recovery has been proven.
  - The network trial ran on `eth0`, not `tailscale0`.

### 2.6 [06] A move of stored data

- **Form:** nothing stated, in the owner's words "no migration files, or headache".
  - A changed machine or form of a stateful instance is a move the plan derives, shows phase by phase, and carries out after the merge.
  - The merge is the consent (`shape-whole.md` [new-5]).
- **Methods, derived per pair:**
  - PostgreSQL between owned machines at one major: physical standby.
  - PostgreSQL to a vendor or across majors: logical replication `FOR ALL TABLES, ALL SEQUENCES` with PostgreSQL 19's `REFRESH SEQUENCES`.
  - Valkey: `REPLICAOF`, then `FAILOVER`.
  - Objects: a copy.
- **Where logical replication cannot carry the source** (large objects, unlogged tables, a table with no replica identity):
  - The engine takes a dump copy.
  - The copy is lossless, because `pg_dump` carries large objects and unlogged data.
  - The plan prints the write pause from the measured size (owner-picks F1).
- **No `moves` row, no `move` field, no `window`:**
  - A dated `at` breaks `SHAPE.md` rule [07].
  - A finished row left in the definition is a migration file under another name.
  - F1's `window` adds a second consent.
- **No lossy move exists:** the only lossy pair read is Zitadel to Zitadel Cloud, and answer [20] removes that form, so no loss word such as `import` is needed.
- **Fact:** a logical cutover held writes for 0.82 s at 200 transactions a second (`growth.md:258-263`).
- **Caveats:**
  - Moving into a vendor opens port 5432 to that vendor's NAT addresses for the life of the move (F2).
  - Structure changes freeze until cutover.
  - Enabling logical replication on Neon restarts every compute and cannot be undone, and Neon drops an idle slot after about 40 h.
  - Moves out of a vendor may lack the superuser that `ALL SEQUENCES` needs.
  - DigitalOcean and Cloud SQL HA are refused as targets by name.
  - `BRIEF.md:127`, section 08 rows [03], [04], [13] and [18], `SHAPE.md:336`, and DESIGN section 15 drop "stated move".
- **Unverified:**
  - The physical cutover pause.
  - A Neon move that includes the firewall step.
  - A 10 GB move verified under load.

### 2.7 [07] Words of a `bucket` request

- **Form:** an optional name with `public`, `expire` and `lock`.
  - `cors` is derived from the environment's route origins (`shape-whole.md` join [05]).
  - `versions` leaves.
- **Fact:** the engine already knows every origin from `routes`. R2 holds no versioning, and no copy can keep S3 version ids.
- **Caveats:**
  - `lock` acts differently per form. R2 answers 409 to an overwrite, while SeaweedFS and B2 keep the old bytes as a noncurrent version and accept the new ones, and the plan must state this.
  - `lock` is governance mode, which does not meet SEC 17a-4.
  - `open-rows-8.md` [new-3] and [new-4] oppose `bucket-options.md` [new-5], and one of them must leave.

### 2.8 [08] B2 and app buckets

- **Form:** B2 holds `backup` targets alone.
- **Fact:** conditional writes belong to the portable object contract.
  - SeaweedFS answers them under `local`, and R2 and S3 answer them.
  - B2 answers 501 (trial [04]), so an app that passes locally would break on B2 in silence.
- **Cost:** none, because R2 holds state, backups and uploads.
- **Caveats:**
  - Spaces documents no conditional `PutObject`, and GCS uses its own header, so each future object form takes this test.
  - Decision [548] ("a backup bucket takes no lock") contradicts `delivery.md:353` and `shape-whole.md` [new-13].

### 2.9 [09] Stream bounded by size

- **Form:** `retention` alone.
- **Fact:** Valkey trims by count (`MAXLEN`) or by id (`MINID`), never by bytes (decision [470]). The drafted "byte bound" is a count resting on an assumed entry size.
- **Size bound:** under the form of answer [13], retention drops whole daily partitions. Disk alerts and the plan's estimate bound the size.
- **Caveat:** a device fleet at 10,000 entries a second holds 1.21 TB over seven days, so the plan must print that estimate.

### 2.10 [10] Feature flags

- **Form:** `needs: { flags: flags() }` with values in `set` rows, served by flagd.
  - The engine writes one flags file from the definition into the environment's bucket.
  - flagd reads it through its `s3` sync, which polls every 5 s.
  - The app reads one OFREP URL through the OpenFeature SDK, which has providers in JS, Python, .NET and Rust.
- **Fact:**
  - A `setting()` is an environment variable, so changing it needs a release.
  - A flag kept in `cache()` can be evicted, since that server runs `allkeys-lru`.
  - flagd needs no database.
- **Cost:** one process per environment, about 25 MiB per `coverage.md`, unmeasured.
- **Caveats:**
  - `coverage.md:160`'s count of 6 of 10 companies has no source in its sections 01.1 to 01.10.
  - A flag changes by merge, with no console toggle.
  - A move to a hosted vendor with no code change depends on that vendor serving OFREP.

### 2.11 [11] What holds a queue

- **Form:** the worker's own work schema, one SQL file in each app database that names a queue.
  - pgmq leaves.
  - pg_partman leaves the queue but stays as an extension a consumer can request (`postgres.extensions:26` and the fixtures that use it).
- **Fact:**
  - No managed vendor serving 19 holds pgmq: Neon, RDS, Azure, Cloud SQL and DigitalOcean all lack it. So pgmq fails "self-hosted to hosted with no code moved".
  - The work schema is plain `plpgsql` with `uuidv7()` and installs anywhere.
  - pgmq's convert breaks on `-` and on 47-character names, and the `pgmq` crate fails the bans.
  - pgmq's SQL-only install has no upgrade path outside that banned client.
- **Caveats:**
  - This overturns owner decisions `BRIEF.md` [38] and [53] and the landed S1 image.
  - The W1 message golden changes.
  - WM2 F3, F5 and F12 must land first.
  - The throughput figures (120,000 against 55,600 a second) are producer ceilings measured on one Colima guest.

### 2.12 [12] Where a queue lives

- **Form:** one home database per queue, the receiving app's.
  - A named queue lives with the app whose `needs` holds `receive(q)`.
  - An app with several PostgreSQL requests states `receive(q, { in: ledger })`, where `ledger` is the request value. This replaces `queues: true` (WM2 F7).
- **Fact:**
  - A send inside the app's transaction cannot reach a separate `queue` database: the trial got `cross-database references are not implemented`.
  - Decision [19] keeps worker sources out of plans, so only `receive` names the receiver.
- **Caveat:** this stands only once WM2's open transfer findings land, each with a live trial:
  - F1, receipts that expire
  - F2, restore ids
  - F4, atomic admission
  - F10, a home move that leaves receipts behind

### 2.13 [13] What holds a stream

- **Form:** a PostgreSQL log in its own database, fed through the outbox, with daily partitions dropped at `retention` (`work-model.md` [new-14]).
- **Fact against Valkey:**
  - A Valkey stream joins no transaction.
  - `XACKDEL … ACKED` breaks replay for a later group.
  - Keeping entries for replay fills the 1 GB of decision [264] in about four days at 10 entries a second.
  - No hosted Redis-protocol form keeps the stream contract.
- **Fact for the log:** it moves with PostgreSQL and skipped no entry in trial R5.
- **Caveats:**
  - This overturns `BRIEF.md` [38]'s Valkey streams.
  - WM2 F8 is open: the endpoint a record names, and group names that collide across apps.
  - WM2 F9 is open: a partitioned unique key must include the partition key, and dropping a partition locks its parent.
- **Unverified:** a partitioned log at 10,000 entries a second, with a partition dropped under read load.

### 2.14 [14] Durable steps

- **Form:** in the first build of the worker, as `ctx.step`, `ctx.sleep`, `ctx.wait` and `emit` over the work schema.
- **Fact:** `BRIEF.md:181` puts durable steps inside, 7 of the 10 companies meet them in year one, and Absurd and DBOS run steps on PostgreSQL alone.
- **Scheduling:** `work-model.md`'s [W4] sits after [W3] and contradicts its own [new-7]. It must land before the first release, and `SHAPE.md:551` leaves.
- **Caveat:** WM2 F3, F5 and F6 must land, with a trial each.

### 2.15 [15] Who obtains and renews certificates

- **Form:** the engine orders each name once by DNS-01, at the `apply` that adds its route, and holds the certificate in the store.
  - `tend`'s timer on the environment's machines renews it inside ARI's window, under the unit's lock.
  - It writes the certificate to every proxy: a file under `'machine'`, a Secret under `'cluster'` (owner-picks F4).
- **Fact:**
  - Let's Encrypt allows 5 certificates per exact set of names each 7 days, counted across all accounts.
  - Traefik's own ACME cannot run on several instances.
  - GitHub delays, drops and disables scheduled runs.
  - ARI renewals are exempt from rate limits.
- **Caveats:**
  - This overturns gap 04.10 [03]'s premise that `tend` reads no store, so `keep.json` must be redesigned.
  - Lifetimes fall to 64 days in 2027 and 45 days in 2028.
  - `phase-07-plan.md:211` still says TLS challenge.

### 2.16 [16] What orders the certificate inside the engine

- **Form:** `instant-acme` 0.8.5 with `default-features = false`, `aws-lc-rs`, `hyper-rustls` off, and the engine's own `HttpClient`.
- **`deny.toml` needs three rows, where F5 named two:**
  - `time` wrapped by `rcgen`, `yasna` and `instant-acme`, since ARI's `SuggestedWindow` needs that crate's `time` feature
  - a skip for `untrusted@0.7`
  - a skip for `base64@0.22`, which bollard 0.21.1 itself declares
- **Identifier:** an ARI certificate identifier also needs an `x509-parser` ledger row.
- **Caveat:** `time` crosses one boundary function into `jiff`, which bends `deny.toml:51`.
- **Unverified:** whether `cargo deny check` passes with these rows. Run `check.sh <name> -p zirbana-drivers` to settle it.

### 2.17 [17] The member's image

- **Form:** push the index privately to GHCR now, and machines and trials pull the pinned digest. The owner makes it public once at the first release, listed as a console step.
- **Fact:**
  - A new package is private, no REST endpoint sets visibility, and making a package public cannot be undone.
  - Storage and bandwidth are free.
- **Caveats:**
  - Until then, each machine and trial computer needs a classic PAT with `read:packages`, held in the secret store.
  - The release must push the exact bytes the pin names (F8).
  - A keyless signature writes repository fields into Rekor permanently.

### 2.18 [18] Home of `tend`'s timer

- **Form:** one timer per engine folder, `zirbana.tend.<12 hex of the folder's hash>`.
  - A run that finds its folder gone boots out its own job.
  - Where no supervisor runs, each command sweeps its folder before it acts (owner-picks F9).
- **Fact:** the fixed label (`planner/src/supervisor.rs:315`) makes two folders reload each other's timer, and an `expiring` container under a second home outlives its command.
- **Caveats:**
  - `tend` must be refused as a backend name, since it can collide with the label.
  - Row [195]'s system-scope log stays open.
- **Unverified:** whether a launchd job can boot itself out from inside its own run.

### 2.19 [19] Release, rollback, restore

- **Form:**
  - Each release appends a record, `releases/<environment>/<id>.json`, with an immutable manifest by digest.
  - `zirbana rollback <environment> [--to <release>]` reapplies a kept manifest from archived images.
  - `zirbana restore <environment> <instance | app.key> --to <time>` restores by pgBackRest to a point in time.
  - Backups go to the derived first target at the state vendor under a bucket lock, with a restore tried daily. The consumer writes nothing.
- **Fault to land first:**
  - pgBackRest rewrites `backup.info` and `archive.info` in place, and an R2 bucket lock refuses those overwrites (`second-round-shape-whole.md` F1).
  - The lock must cover only the immutable prefixes. Whether R2's prefix rules can express that is unread.
- **Caveats:**
  - `SHAPE.md` section 04 gains `rollback`, `restore` and `delete`.
  - pgBackRest cannot restore into a vendor, and Neon's restore by timestamp is untried.

### 2.20 [20] Identity provider

- **Form:** self-hosted Zitadel, with no `zitadel.cloud()` form.
  - Moving the directory moves its PostgreSQL instance `identity` by answer [06]'s logical move, which carries every user and passkey.
  - `integrations.md`'s third round already says so.
- **Fact:**
  - Zitadel's migration between self-hosted and Cloud excludes passkeys, keys and event history, though password hashes move.
  - The Cloud free plan has no custom domain, so passkeys bind to the vendor's host. Pro costs $100 a month.
- **Cost:** 230 to 420 MiB idle across two days of readings. A 4 GB plan holds day one, while 2 GB holds it idle and no more.
- **Unverified:** the price of the first vendor's 4 GB plan, since Hetzner is gone.

### 2.21 [21] Observation with no row

- **Form:**
  - One OpenTelemetry Collector per machine, built by `ocb`.
  - VictoriaMetrics, VictoriaLogs and VictoriaTraces as the stores.
  - One vmalert evaluating everywhere, with Alertmanager routing to the relay's issues and pages.
  - Grafana on demand.
- **Before the slice:** these contracts of `second-round-observation.md` land:
  - F1, budgets per producer
  - F2, joins across machines
  - F5, a persistent exporter queue
  - F6, `service.instance.id`
  - F8, composable window conditions
  - F12, the engine's acts recorded locally first
- **Hosted form:** `grafana.cloud()` takes OTLP at one gateway, but its alerting must be Grafana-managed rules made through its API. New stacks have taken no rule files since 2026-05-06, which falsifies `shape-whole.md:150` and [new-10].
- **Caveats:**
  - VictoriaTraces v0.13.0 warns that its on-disk format and API "may change and may not be backward compatible".
  - Traces have no UI without Grafana.
  - Grafana is AGPL-3.0.
  - Cloud's free plan keeps 14 days of data, against 30 self-hosted.
  - DESIGN still names ClickHouse as the telemetry store.

### 2.22 [22] Machine vendors

- **Form:** modules for all four vendors the owner named: AWS, Azure, Google and DigitalOcean. AWS EC2 is written and tried first, then the others in the order use ranks them.
- **Fact:**
  - AWS's Free plan gives $100, and up to $100 more, for six months, and "no charges incur". It is the one form that cannot bill, which matches "I don't want to pay for anything aws yet".
  - AWS alone among the six read offers arm64.
  - S3 documents `If-None-Match`.
- **Other vendors' terms:**
  - DigitalOcean gives $5 for 90 days, not $200, and replaces a Droplet when `user_data` changes.
  - Azure gives $200 for 30 days.
  - Google gives $300 for 90 days.
- **Caveats on AWS:**
  - The free plan closes at six months and likely needs a card.
  - The quota is 5 vCPU.
  - IPv4 is billed against the credit.
  - User data is capped at 16 KB.
  - Joining AWS Organizations turns the account paid.
- **Unverified:**
  - Azure and Google were never read into the mechanism tables.
  - Whether Google's Debian image runs cloud-init.

### 2.23 [23] Trying a vendor module with no payment

- **Form:** three layers, each real.
  1. On every commit, the generated Terraform JSON passes `tofu validate` and `tofu test` with `mock_provider` against the real provider's schema.
  2. The SSH converge path runs on a Lima guest booted with the same cloud-init user data.
  3. Create, drift and destroy run as a live case on AWS's Free plan.
- **Fact:**
  - No layer replaces a driver, so `ARCHITECTURE.md:615` holds.
  - No double boots a machine: moto keeps records only, LocalStack has needed an account since 2026-04-06, and Azure and Google have no compute emulator.
- **Cost:** $0 for six months.
- **Unverified:** whether mocks accept the generated JSON, and whether `tofu plan` runs with no credentials.

### 2.24 [24] Hostinger

- **Form:** an owned machine through `ssh({ host, user })`, with no vendor module.
- **Fact:**
  - API 3.9.0 has purchase endpoints and no delete.
  - Provider v0.1.23 is still the newest.
  - `ARCHITECTURE.md:155` drives vendors through OpenTofu alone.
- **Re-entry:** a module enters once its provider can destroy a machine and attach a key.

### 2.25 [25] What replaces Hetzner in sketches and fixtures

- **Form:** AWS, under the builder name its slice gives.
- **Fact:** a placeholder `<vendor>.server(...)` neither type-checks nor emits, and goldens need a real vendor file.
- **Scope:**
  - Code: `crates/providers/src/hetzner.rs` and `Capacity::Hetzner` (`document/src/account.rs:42-45`).
  - Generated modules in both packages.
  - Fixtures: `vendors-bare` and `vendors-full`.
  - Tests: `tests/src/vendors.rs` and `environments.rs:492`.
  - Specs: `SHAPE.md:3,79,83,107,638,645,659`, `ARCHITECTURE.md:154,204`, and DESIGN [140], [185], [197] and [450].
  - About 30 research files.
- **Open row [51]:** closes as removed.
- **Caveat:** `shape-whole.md`'s prices and sizes (CPX22, €16.99) must be read again for AWS.

### 2.26 [26] A bare `mail()` in an environment with machines

- **Form:** the plan refuses it and names the forms that deliver (`resend.mail()` in `forms`). Mailpit captures mail under `local` and previews.
- **Fact:**
  - Capturing mail in production loses verification and reset mail in silence.
  - No self-hosted member can deliver: Stalwart needs port 25, and the vendors read block 25, 465 or 587 for a new account.
  - A bare request stays valid under decision [37]. What is refused is the environment lacking a form, as one with no machine is refused.
- **Cost:** one sign-up, Resend at $0 up to 3,000 a month.

## 3. Faults of the draft, ranked by harm

1. **F1 `omitted-caveat`, [11] to [14]:** WM2's `overturn` is unanswered, and the draft never says so. Each of the four rows should name it.
2. **F2 `wrong-fact`, [21]:** the draft gives two forms where four exist (`observation.md`, `shape-whole.md` [new-10], `product.md` F15, `STANDARD.md` [198]). It also omits that the Cloud ruler premise is false since 2026-05-06 and that VictoriaTraces is pre-1.0.
3. **F3 `self-contradiction`, [06]:** "a lossy move refused unless its loss is stated" needs a word to state the loss. It should read "nothing stated; a move no method carries losslessly has no form".
4. **F4 `tame-landing`, [01] to [05], [15], [20]:** settled forms are listed as equal. Each row should name the settled form first, with the fact an answer must overturn.
5. **F5 `missing-join`, [03]:** the draft does not say that `shape-whole.md:149` and `growth.md:33` work at two scopes.
6. **F6 `wrong-fact`, [09]:** the "byte bound" is a count bound.
7. **F7 `wrong-fact`, [20]:** "about 420 MiB" is the top of a range of 230 to 420.
8. **F8 `wrong-fact`, [23], [24]:** `research/vendor-doubles.md` does not exist, and "mechanism F1" is actually in `second-round-first-vendor.md`.
9. **F9 `omitted-caveat`, [11], [13]:** the second forms overturn owner decisions `BRIEF.md` [38] and [53] and the landed S1 image.

## 4. Trials and what stands

**Trials:** none were run, since `draft` mode runs none. Web checks are cited in each answer.

**What stands:**
- no `account`
- `place` as the one placement word
- derived moves with no row
- the engine's own work schema
- the engine ordering each certificate by DNS-01
- a self-hosted directory
- AWS first, with all four vendors held

**Decisions amended**, as text for `specs.md`:
- `BRIEF.md` [29], [38], [53], 05:127, and section 08 rows [03], [04], [13] and [18]
- DESIGN [44], [162], [180], [282], [287], [302], [450], [470], [527], [548], and section 15
- [488] and [251], by F9's text

**Open rows of `STANDARD.md` section 08:**
- [182] closes under answer 2.12.
- [195] a and b close under 2.18, while its system-scope log stays open.
- [194] and [198] close as drafted above.
- [51] closes as removed.
- [165] stands.

**Spec lines in conflict with these answers:**
- `SHAPE.md:3,112,120,135,176,229,324-336,524,536,551`
- `ARCHITECTURE.md:142` against `delivery.md:353`
- `phase-07-plan.md:211`
- DESIGN:239 and 250 (ClickHouse as the telemetry store)

**Unverified**, each with the run that settles it:
- **instant-acme rows:** `cargo deny check` with the three rows of 2.16
- **Tofu mocks:** `tofu test` over the generated JSON
- **Backups under a lock:** pgBackRest backup, expiry and restore under an R2 lock
- **Alert path:** one rule fired through vmalert and Alertmanager to the relay
- **Timer:** a launchd job booting itself out
- **Flags:** flagd's memory and how fast a change reaches an app
- **Stream log:** a partitioned log at 10,000 entries a second
- **AWS Free plan:** whether it covers Route 53
- **Google:** whether its Debian image runs cloud-init
