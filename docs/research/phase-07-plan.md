# [PHASE_07_PLAN]

Plan of phase [07] of `STANDARD.md` section 06, "One machine", step [04] of `ARCHITECTURE.md` section 08, read on 2026-11-24 as phase [06] starts and 2 phases before a line of phase [07] is written. It holds each governing line a fact read or run today makes false or stale, each crate the phase first calls at its newest release with the members it calls and its standing under `deny.toml`, the slices in build order with what each reads and adds, the gaps each slice's tests meet, the trials owed with those run for this file, the open rows of `STANDARD.md` section 08 the phase answers, and what phase [07] needs from phases [05] and [06] and gives later ones. Spec lines are `FILE:line` of the working tree on 2026-11-24, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`, and research lines are `research/<file>:line`. Specs read: `CLAUDE.md`, `STANDARD.md`, and `BRIEF.md` whole, `ARCHITECTURE.md` sections 02, 04, 06, 07, 08, and 09, `DESIGN.md` sections 06.3, 06.6, 07 to 10, and each decision of section 16 from [140] on that names a machine, a store, a build, a release, a route, a backup, or an upgrade, and `SHAPE.md` sections 03 and 04; research files `reachability.md`, `image-distribution.md`, `lima-alone.md`, and `definition-run.md`, and under `behind/` the findings of `docker-api-150-newest.md`, `docker-api-144-149.md`, `stores.md`, `supervisors.md`, `open-rows-6.md`, and `open-rows-6-image-prune.md` that bear on a machine. Code was read at `HEAD` `55176ca` with `git show`. Crates were read in their published source under `~/.cargo/registry/src` after a `cargo fetch` of an exported copy of `HEAD` with one probe member per candidate, checked by cargo-deny 0.21.0 against the repository's `deny.toml`. A refresh at `HEAD` `cfe6a82` the same night held every line against what was written after it: `research/growth.md`, `observation.md`, `integrations.md`, `queue-model.md`, `work-model.md`, and `lima-alone.md`, `research/behind/decisions-to-write.md` and `open-rows-7.md`, decisions [506] to [536], and open rows [120], [193], [194], and [198]; spec lines it cites are those of `cfe6a82`, a row it changed says so, section 07 holds its slice order, and 2 agents' facts of that refresh sit in `research/behind/plan-07-crates.md` and `research/behind/plan-07-vendors.md`, cited as `crates` and `vendors` with a row. Rows of those research files drafted as `[new-N]` are cited as `growth [new-4]`, and each is a draft no decision yet holds. 3 agents read the SSH route, the bucket client, and the build route in depth, kept as `research/behind/plan-07-ssh.md`, `plan-07-bucket.md`, and `plan-07-build.md`, and their facts are cited as `ssh`, `bucket`, and `build` with a row. Rows marked run ran on this Mac under Colima with Docker Engine 29.5.2 at API 1.54 on arm64, every object named `zirbana-trial-...` and removed by that name, with Colima, `~/.lima`, `~/.ssh`, Docker's settings, and launchd left as found. It decides nothing: each pick in section 04 is a proposal the directing session accepts or refuses.

## [01]-[CONTRADICTIONS]

### [01.1]-[SPECS]

Each governing line a fact read or run today makes false or stale, with replacement text:
- Row [01]: BRIEF:116
  - Stale because:
    - Lima alone replaced Colima by trial on 2026-11-24 (decision [207], `research/lima-alone.md`), and ARCH:597 already draws "the Mac's Lima guest"
    - Still stale at `cfe6a82`
  - Replacement: "… and on a Mac the product installs, configures, and runs its Linux guest through Lima"
- Row [02]: BRIEF:289, decision [55]
  - Stale because: Decision [492] names the binary's package `zirbana-cli` in `crates/cli`, landed at `cfe6a82`, and `crates/zirbana` holds the development package `zirbana`; still stale at `cfe6a82`
  - Replacement: "… `codegen`, the binary `zirbana-cli`, the development package `zirbana`, `worker`, and `worker-c`"
- Row [03]: ARCH:62, :392, :425, :430
  - Stale because: Landed by `cfe6a82`: the tree draws `crates/cli` and the package `zirbana-cli`
  - Replacement: None: the row leaves
- Row [04]: ARCH:7, :52
  - Stale because: Still stale at `cfe6a82`: a definition writes `document.json` and `written.json` into the folder `ZIRBANA_OUTDIR` names and prints nothing the engine reads (ARCH:238-239, `research/definition-run.md` section 12)
  - Replacement: "Each language gets a declaring package whose definition writes one document for that engine, …"
- Row [05]: ARCH:115, decision [394]
  - Stale because:
    - Still stale at `cfe6a82`. From Engine 29.2.0 the daemon serves BuildKit's `Control` over gRPC on its own socket (`behind/docker-api-150-newest.md` 4.1)
    - One `Control.Solve` from Rust with no session built an inline Dockerfile over a Git snapshot with a cache mount into the image store
    - Docker driver of buildx v0.39.1 still dials the deprecated `/grpc` (`build` 5, 7)
  - Replacement, as gap 04.9 [01] states, in 2 parts:
    - "Each build is one `Control.Solve` of BuildKit over gRPC on the daemon's own socket, …"
    - "… its Dockerfile sent inline as a frontend input and its snapshot fetched by Git, with no session"
- Row [06]: ARCH:293
  - Stale because: Still stale at `cfe6a82`:
    - `Zirbana` on NuGet holds every runtime's engine (ARCH:291)
    - PyPI publishes one platform wheel with no sibling package (ARCH:276)
    - So the line holds for npm alone (still open)
  - Replacement, in 2 parts:
    - "For a machine, the deploying computer takes the Linux engine from the package it installed where that package holds it, NuGet's, …"
    - "… and else fetches the Linux platform package of its registry, npm's or PyPI's wheel, checks its registry hash, and copies the binary over SSH"
- Row [07]: ARCH:142, SHAPE:92, :124, :262
  - Stale because:
    - B2's `PutObject` reference lists fifteen request headers and no conditional one, and reports have it answer 501 (`bucket` 38)
      - So the drawn root example may hold no lock
    - Every research file of the evening draws `store: backblaze.b2(...)` again (`growth.md:59`, `observation.md:33`, `integrations.md:36`), and `vendors` row of section 02.3 holds today's reading
    - Trial [04] had B2 answer 501 to every conditional write on 2026-11-25
  - Replacement: Landed (decision [548]):
    - SHAPE:92 and :262 draw `store: cloudflare.r2('<bucket>')`
    - ARCH:142 refuses at planning by name a store whose bucket answers a conditional write with neither 200 nor 412
- Row [08]: STANDARD:84, :104, rows [24], [44]
  - Stale because:
    - Row [24] landed by `cfe6a82` as the replacement reads
    - Row [44] still says "read in source before slice S8's first call" apart from it. `rusty-s3` 0.12.0 passes the bans and signs over `hyper`
      - Where every other client fails (section 02.1), and it also signs SeaweedFS's IAM calls of row [44]
  - Replacement, and row [44] joins it:
    - "`rusty-s3` 0.12.0 at `aws-lc-rs`, presigning each request that `hyper` of row [35] sends: …"
    - "… the bucket, the lock by `If-None-Match: *`, and SeaweedFS's IAM calls of row [44]"
- Row [09]: STANDARD:85, row [25]
  - Stale because: Landed by `cfe6a82` as the replacement reads, and the row leaves once section 02.1 [04] holds
    - Row named `rand` 0.8 and `sha2` 0.10 alone
      - Where 0.12.1 fails on 13 second versions and 2 advisories, no release passes, and `main` at `eaa85530ba` leaves `thiserror` 1 beside 2 (section 02.1)
  - Replacement: "Named, phase 7: 0.12.1 fails on 13 second versions and 2 advisories, and `main` leaves `thiserror` 1 beside 2, so the row waits on a release of `main`"
- Row [10]: STANDARD:83, row [23], `deny.toml`
  - Stale because:
    - Row [23] landed by `cfe6a82`
    - `deny.toml` at `cfe6a82` still holds no `[graph] targets`, which the row names as first
      - "Named, phase 7" stood with no feature, where `russh` 0.65.4 passes at `aws-lc-rs` alone and only over the five targets `deny.toml` does not name (section 02.1)
  - Replacement (section 02.1 [02], refreshed at `cfe6a82`), in 2 parts:
    - "Named, phase 7: `russh` 0.65.4 at `aws-lc-rs` alone, under a `[graph] targets` table of `deny.toml` naming the five targets of `rust-toolchain.toml`, …"
    - "… and no `russh-sftp`, which fails beside `hcl-rs` on a second `hashbrown`"
- Row [11]: STANDARD:89, row [29]
  - Stale because: Still stale at `cfe6a82`:
    - `hcl-rs` 0.20.0 writes HCL through serde and passes the bans (section 02.1)
    - OpenTofu's lock file `.terraform.lock.hcl` has no JSON form
  - Replacement: "Terraform JSON: `serde` records of what `providers` writes, and `hcl-rs` for the provider lock file, which OpenTofu reads as HCL alone"
- Row [12]: STANDARD:86, row [26]
  - Stale because: Landed by `cfe6a82` (`build` 11, 14):
    - `gix` 0.91.0 at `status` and `sha1` wrote trial [26]'s tree
    - It fails the bans by itself on `hashbrown` 0.14.5, 0.16.1, and 0.17.2
    - It fails on `parking_lot`, `lock_api`, `parking_lot_core`, and `redox_syscall` pairs, which no feature removes
  - Replacement, with the owner's gap 04.7 [01], in 2 parts:
    - "Named, phase 7: 0.91.0 at `status` and `sha1` writes the tree `git add -A -- <pathspec>` writes from a copied index, …"
    - "… and fails the bans on second versions inside its own graph"
- Row [13]: DESIGN:951, :1442, decision [211]
  - Stale because: Still stale at `cfe6a82`, and decision [581] rewrites the same decision's log driver to `json-file` (row [14])
    - From Engine 29.10.0 a daemon whose `daemon.json` lists any `insecure-registries` stops treating loopback as insecure
      - So a pull from the tunnelled registry fails on such an owned machine (`behind/docker-api-150-newest.md` 4.8)
  - Replacement, in 2 parts:
    - "… a registry on the deploying computer, reached from each machine by an SSH remote forward, which is Kamal's mechanism [62], …"
    - "… and an owned machine whose daemon lists `insecure-registries` without its loopback is refused at planning by name"
- Row [14]: DESIGN:699-700, :1442, decision [211]; `crates/planner/src/docker.rs:331`
  - Stale because:
    - Docker's `local` driver writes framed protobuf only Docker reads, and a Collector per machine reads `json-file` through `file_log` (`observation.md` [R2], [L7])
    - Decision [71] builds observation with the first machine
  - Replacement: decision [581]: "Each container's log driver is `json-file` with `max-size` and `max-file` from its limits, `tag` its name, and `labels` naming its `zirbana.*` labels"
- Row [15]: ARCH:96, :168, :628, trial [07]
  - Stale because:
    - Machines join the tailnet in kernel TUN mode with subnet routes (`growth.md` 03.2)
    - SSH reaches a machine at its stated or public address (gap 04.3 [09])
    - So userspace mode serves nothing
  - Replacement:
    - Row [05] of ARCH 02.2: "`tailscaled` in kernel TUN mode on a machine, joined through its auth key"
    - Row [03] of ARCH section 03 and trial [07] leave
- Row [16]: ARCH:105, DESIGN:556, decision [44]
  - Stale because:
    - Machine's baseline gains a `zirbana-network` unit, a CoreDNS container, and a Collector container (`growth [new-4]`, `[new-5]`, decision [583])
    - `network` turns required with the first machine (`growth [new-4]`)
  - Replacement, the Collector being a container of the environment's plan (gap 04.6 [09]):
    - "Docker Engine, Git, the tailnet join of `network`, the `zirbana-network` unit, the product's `tend` timer, …"
    - "… daemon units this product writes, and the engine's CoreDNS container"
- Row [17]: DESIGN:303, :588, :336, decisions [40], [529]
  - Stale because: Under decision [635] a routed process runs replicas on any machines, and every machine of its environment runs the reverse proxy
  - Replacement: Decision [635], replacing decisions [40] and [529]
- Row [18]: DESIGN:321, :331, row [02] of each table of 06.3
  - Stale because (`growth.md` 03.4):
    - 2 Traefik instances under HTTP-01 gave one certificate and one 403
    - Traefik's documentation refuses more than one instance on Let's Encrypt
    - So a TLS challenge per instance fails once 2 machines route
  - Replacement: Decision [636]:
    - One certificate per name by ACME DNS-01 that the engine orders once, holds in the store, writes to every proxy, and renews
    - Under `cloudflare.zone(name, { proxy: true })`, a Tunnel with no origin certificate
- Row [19]: DESIGN:957-967, decisions [42], [61]
  - Stale because: A release adds:
    - Release record and `once` processes
    - Machine-by-machine order with the first machine watched 60 s
    - Removals one release late
  - Replacement: A release states:
    - Its record and `once` processes
    - Machine-by-machine order with the first machine watched 60 s
    - Removals one release late
- Row [20]: DESIGN 06.6 row [08], decision [62]
  - Stale because: `backup` is a list, every tool writes the first target under a key that cannot delete, Valkey by `valkey-cli --rdb`, SeaweedFS by a resident `weed filer.backup`
  - Replacement: `backup` as a list, each tool writing the first target under a key that cannot delete
- Row [21]: DESIGN:587, decision [527]
  - Stale because: `growth [new-3]` moves `replicas` out of the process row into `place(process, { on, replicas })` of an environment
  - Replacement: As `growth [new-3]` reads, amending decision [527]
- Row [22]: DESIGN:567-570, decision [258]
  - Stale because: `growth [new-4]` routes each machine's container subnet over the tailnet
    - So a part on another machine is reached at its container address, and `growth [new-5]` names it by `HOST` through CoreDNS
  - Replacement: "A part reached from another machine is reached at its container address over the tailnet's subnet route, and publishes no port"

Contradictions between 2 governing lines:
- Row [01]: DESIGN:927: architecture-specific stages run on "the target machine's own daemon" where this computer's architecture differs
  - Other side:
    - DESIGN:949: "Every app image is a registry reference by digest"
      - Where an image a machine's daemon built sits in that daemon's store with no registry
    - DESIGN:950 fixes its id and leaves its reference open
- Row [02]: DESIGN:566: an owned machine's `ssh` user "requires … passwordless sudo, since the baseline writes system units"
  - Other side: Decision [186]: `user` is `root` where absent, and a rented machine logs in as DigitalOcean's `root`
    - So the sudo rule binds an owned machine's stated user alone and no line says whether the baseline makes a user of its own
- Row [03]: DESIGN:425: memory settings "are computed at container start from host facts"
  - Other side:
    - ARCH:80: "a value that needs a machine fact … is computed when its container starts"
    - Decision [453] enters it "with the machine form at phase 07" while no line names what computes it:
      - Entrypoint of the member image, or the planner from a fact a driver read
- Row [04]: The task list of this phase and `behind/docker-api-144-149.md` C1 ("owed … at step [07]") name a PostgreSQL major upgrade
  - Other side: ARCH:602 places major upgrades at step [07] of section 08, which is phase [10] (STANDARD:176)
    - Catalog keeps one major, 19, with no older image to upgrade from (`crates/catalog/src/postgres.pin`)
- Row [05]: ARCH:599: step [04] builds `logs` and `connect`
  - Other side: STANDARD:175: phase [09] builds "Acts and MCP", step [06] "Remaining acts"
    - SHAPE:393-395 lists `connect`, `logs`, and `exec <name>` as acts
    - Decision [591] adds `connect telemetry` and `logs` from VictoriaLogs to the same acts
    - So the split between phases [07] and [09] holds only as "acts on a machine and a part at phase [07]"
- Row [06]: Decision [47] and DESIGN 08.2: a release gates on health through the engine's helper, then switches
  - Other side:
    - DESIGN:957 names kamal-proxy's order while the default member is Traefik, which starts every server healthy (`research/reachability.md` 08[02])
      - So the switch is the engine's file write after its own gate
    - `growth [new-6]` adds Traefik's active check at 2 s and 1 s, which then guards a replica after the switch and gates nothing before it
- Row [07]: DESIGN:1154: the root key "sits in that secret store, or in a key file under home for `local`"
  - Other side: Decision [366]:
    - File form of `local` writes each record at mode 0600 with no encryption
    - "The root key encrypts the bucket form alone"
    - So `local` holds no key file
- Row [08]: ARCH:135 and ARCH:142: "One engine lock per unit", taken by a conditional write on the bucket
  - Other side: Decision [455] at DESIGN:1686: the file form holds one record and one lock per backend
    - First reading of section 04.1 [03] put every unit's generated credentials in one `<backend>/credentials.age`
    - So 2 runs holding 2 units' locks would both write that one object
- Row [09]: DESIGN:1152: a bucket under `backup` is a resource the account unit creates, and decision [178]
  - Other side: Backups ask the machines' key to hold no delete and the scheduled run's key to expire
    - 2 keys per target, where decision [178] and section 04.15 [02] name one

### [01.2]-[CODE_AGAINST_SPECS]

What code at `HEAD` holds against what phase [07] builds, each settled by its slice:
- `crates/drivers/src/docker.rs:110-119` reaches Docker by a Unix socket path alone, opening one `UnixStream` per request (decision [395]), where ARCH:110 hands `bollard` a `russh` stream too: S3
- `crates/drivers/src/supervisor.rs:5-7` runs `launchctl` and `systemctl` as processes of this computer through `sudo -n`, where a machine's units are written and driven over SSH (ARCH:94, DESIGN:621): S6
- `crates/planner/src/plan.rs:1-5` plans `local` as four plans of one computer and a named environment as what the resolver placed: S5
  - No driver reaches a machine
  - `crates/executor/src/lib.rs:13` takes `docker::Steps` alone and looks up no procedure (ARCH:76, :496)
- `crates/providers/src/digitalocean.rs` holds DigitalOcean's sizes and regions as known names (decision [184]) in place of `hetzner.rs`, since decision [552] gives Hetzner no module: S4
- `crates/catalog/src/lib.rs` holds no reverse proxy member, and STANDARD:168 still owes it with its instance per machine: S8, S12
  - `crates/catalog/src/bases.rs` holds option types alone with no pin or Dockerfile generator (ARCH:436)
- `crates/drivers/src/docker.rs:274` `built` sends the quiet `/build` alone: S9
- No `ssh`, `machine`, `vendor`, `network`, or `git` module exists in `crates/drivers/src`: S3, S4, S6, S7, and S18 enter them
- `crates/store` holds the file form alone at `cfe6a82`, one record and one lock per backend (`crates/store/src/file.rs:32`, decision [455]), which S1 gives a bucket form beside:
  - Contradiction 01.1 second list [08]
- `crates/planner/src/docker.rs:331` writes `local` as every container's log driver, which decision [581] replaces: S11 and observation's O1
- `crates/resolver/src/environment.rs:18-30` gives `Placement` with its resources, processes, and routes per machine
  - Moved there from `lib.rs` by the resolver's rebuild
  - S5 groups it into units, and S12 and S13 read it
  - `growth [new-1]` to `[new-3]` change it to derived placement in phase [04]

### [01.3]-[RESEARCH_FILES]

- Row [01]: `research/queue-model.md` section 07, `[new-1]` to `[new-6]`
  - Stale because: `research/work-model.md:331` replaces `[new-3]`, `[new-4]`, and `[new-6]`, and its `[new-11]` replaces `[new-1]`'s schema per request:
    - No logical slot, no outbox, a queue table in each naming app's database
  - Replacement: Read `work-model [new-1]` to `[new-12]` in their place
- Row [02]: This file's gaps 04.10 [03], 04.12 [04] and [06], 04.15 [05]
  - Stale because: Each image the last 5 `released` records name is kept, `growth [new-7]` makes the certificate the engine's, and Valkey backs up by `valkey-cli --rdb`
  - Replacement: Corrected in place in section 04, each row saying so
- Row [03]: `research/growth.md:50`, `:73-75`, `research/observation.md:29`, `:43`
  - Stale because: Every CX and CAX plan reads "not available" on Hetzner's page under an open incident (section 02.3 [04])
    - So `cx23` and `cx33` cannot be ordered today
  - Replacement: DigitalOcean size in each sketch, as decision [552] puts DigitalOcean where Hetzner stood
- Row [04]: `research/observation.md:364`, `[new-12]`, open row [198]
  - Stale because (section 02.1 [11]):
    - Engine's own spans through `opentelemetry-otlp` 0.33.1 at `http-proto` fail the bans on `rand` 0.9 beside 0.10
    - `rand` 0.9 comes through `opentelemetry_sdk`'s `trace`, which no feature avoids
  - Replacement: "… a tree with no `tonic`, `reqwest`, `time`, or `chrono`, and a second `rand` that `deny.toml` refuses until `opentelemetry_sdk` takes `rand` 0.10"
- Row [05]: `research/growth.md:502`, `[new-7]`
  - Stale because: No Rust ACME client passes the bans (section 02.1 [10])
  - Replacement: "… ordered by a helper program, since `instant-acme` 0.8.5 brings `time` through `rcgen`"

## [02]-[LEDGER]

### [02.1]-[ROWS]

Each crate phase [07] first calls, read at its newest release on 2026-11-24 in an exported copy of `HEAD` with one probe member per candidate, checked by cargo-deny 0.21.0 against the repository's `deny.toml` beside every version `Cargo.lock` holds:

| [INDEX] | [ROW]                  | [NEWEST]                                              | [DATE]                   |
| :-----: | :--------------------- | :---------------------------------------------------- | :----------------------- |
|  [01]   | [23]                   | 0.65.4, no prerelease above it                        | 2026-11-21               |
|  [02]   | [23]                   | 4.0.0                                                 | 2026-11-21               |
|  [03]   | [24]                   | 0.12.0, BSD-2-Clause                                  | 2026-11-18               |
|  [04]   | [25]                   | 0.12.1, no prerelease                                 | 2026-07-14               |
|  [05]   | [25]                   | Unreleased `main`                                     | 2026-07-13               |
|  [06]   | [26]                   | 0.91.0                                                | 2026-11-22               |
|  [07]   | [29]                   | 0.20.0, MIT or Apache-2.0                             | 2026-10-29               |
|  [08]   | [38]                   | 1.1.6, as locked                                      | In use                   |
|  [09]   | None                   | 0.9.2, 0.14.9, 0.14.6                                 | 2026-10-18 to 2026-11-12 |
|  [10]   | None                   | 0.8.5; `main` at `a39527f1c9` reads 0.9.0, unreleased | 2026-02-24               |
|  [11]   | None                   | 0.33.1, 0.34.0                                        | 2026-09-23 to 2026-10-09 |
|  [12]   | [23], [24], [29], none | As above                                              | 2026-11-25               |

- Row [01]: [23]
  - Crate: `russh`
  - Features: `aws-lc-rs` alone
  - Deny:
    - Pass on the five targets of `rust-toolchain.toml`, 81 crates added on macOS and 82 on musl
    - Over every target bans and advisories fail on `chrono` 0.4.45, which `russh-util` takes for wasm32 alone (`ssh` 17, 18, 21)
- Row [02]: [23]
  - Crate: `russh-sftp`
  - Features: None
  - Deny:
    - Pass alone
    - Refreshed at `cfe6a82`, it fails beside `hcl-rs` or `hyper`'s `http2` on `hashbrown` (`crates` 22, 23):
      - 0.14.5 through its `dashmap = "6.2.1"` beside 0.17.2 through `indexmap` 2.14.2, a pair no crate adds alone
      - Its `main` still names `dashmap` 6.2.1
- Row [03]: [24]
  - Crate: `rusty-s3`
  - Features: `aws-lc-rs`, `xml`
  - Deny: Pass, four rows added: `rusty-s3`, `instant-xml`, its macros, and `xmlparser`, the workspace's `aws-lc-rs` 1.19.0 hashing; at `rustcrypto` it passes too with `hmac` and 2 more (`bucket` 10, 11)
- Row [04]: [25]
  - Crate: `age`
  - Features: None
  - Deny: Fails on 13 second versions, `rand` 0.8 and `sha2` 0.10 among them, and advisories RUSTSEC-2026-0387 (`crypto-bigint` 0.5.5) and RUSTSEC-2026-0374 (`basic-toml`) (`bucket` 23, 24)
- Row [05]: [25]
  - Crate: `age` at `str4d/rage@eaa85530ba`
  - Features: None
  - Deny:
    - Fails on `thiserror` 1.0.69 beside 2.0.21 through `i18n-config`, its git source, and RUSTSEC-2026-0374, 92 rows added
    - `main` moved to `rand` 0.10 and `sha2` 0.11 in PR #631 (`bucket` 25, 26)
- Row [06]: [26]
  - Crate: `gix`
  - Features: `status`, `sha1`
  - Deny:
    - Fails by itself, in a standalone crate too:
      - `hashbrown` 0.14.5 through `dashmap` 6.2.1 and `gix-tempfile`, 0.16.1 through `clru` 0.6.3 and `gix-pack`, and 0.17.2 through `gix-hashtable`, `parking_lot` 0.12.5 through `prodash` 31.0.1 beside 0.13.0, with `lock_api`, `parking_lot_core`, and `redox_syscall` pairs
    - No feature removes them, and `dashmap` 7.0.0-rc2 is not yet taken (`build` 14)
- Row [07]: [29]
  - Crate: `hcl-rs`
  - Features: None
  - Deny: Pass, 11 rows added: `hcl-edit`, `hcl-primitives`, `vecmap-rs`, `pratt`, `kstring`, `winnow`, `indexmap` 2.14.2, `hashbrown` 0.17.2, `equivalent`, `fnv`, `static_assertions`, run for this file
- Row [08]: [38]
  - Crate: `rustix`
  - Features: `termios` added
  - Deny: A feature of a ledger crate, no crate added
- Row [09]: None
  - Crate: `bollard-buildkit-proto`, `tonic`, `prost`
  - Features: `tonic` at `codegen` over `hyper`'s `http2`, or at `channel`
  - Deny:
    - Fails on one edge, `anyhow` 1.0.105 under `prost-derive` 0.14.6, which a row `{ crate = "anyhow", wrappers = ["prost-derive"] }` admits, with no second version and no `time` or `chrono`
    - `channel` adds `tower` 0.5.3 and `h2` 0.4.21, and the proto crate's default `tonic` adds `axum` 0.8.9 (`build` 8, 9)
- Row [10]: None
  - Crate: `instant-acme`
  - Features: `aws-lc-rs`
  - Deny:
    - Fails, refreshed at `cfe6a82`:
      - `time` refused through `rcgen` 0.14.10 and `yasna`, which both crypto features turn on with no `?`
      - `base64` 0.22 beside 0.23 through `pem` 4
      - `untrusted` 0.7.1 beside 0.9.0 through `aws-lc-rs`'s defaults
    - At `hyper-rustls` its `webpki-root-certs` license `CDLA-Permissive-2.0` fails too, and a caller's own client enters by `Account::builder_with_http`
- Row [11]: None
  - Crate: `opentelemetry`, `opentelemetry_sdk`, `opentelemetry-otlp`, `opentelemetry-http`, `tracing-opentelemetry`
  - Features: `http-proto`, `hyper-client`, `trace`, `logs`
  - Deny:
    - Fails, refreshed at `cfe6a82`:
      - `rand` 0.9, `rand_core` 0.9, and `getrandom` 0.3 beside the workspace's 0.10, 0.10, and 0.4
      - They come through `opentelemetry_sdk`'s `trace`, which `http-proto` turns on
      - Its `main` at `83e99267b2` still names `rand` 0.9
    - `anyhow` is admitted by row [09]'s wrapper, and the tree holds no `tonic`, `reqwest`, `time`, or `chrono` (`crates` 19 to 21)
- Row [12]: [23], [24], [29], none
  - Crate: Every passing row together
  - Features: As above, with the `anyhow` wrapper row
  - Deny: Without `russh-sftp`, `russh`, `rusty-s3`, `hcl-rs`, and the BuildKit client pass on the five targets with `advisories ok, bans ok, licenses ok, sources ok`, and over every target fail on `chrono` alone (`crates` 24, 26)

Refreshed at `cfe6a82`, the phase's crates hold 3 blocks: `russh-sftp` enters beside none of `hcl-rs` and `hyper`'s `http2`, so files reach a machine over exec channels (gap 04.3 [08]); no ACME client passes, so the certificate of `growth [new-7]` is ordered by a helper program (gap 04.12 [06]); and the OpenTelemetry export holds a second `rand`, which observation's O2 engine spans meet and no slice of phase [07] calls. `ssh_key::PrivateKey::random`, behind ssh-key's `rand_core` feature, takes `&mut rand::rand_core::UnwrapErr(rand::rngs::SysRng)` and refuses a bare `SysRng`, whose error is no `!` (E0271), so `drivers` takes `rand`'s `sys_rng` (`crates` 27, 28). `russh` passes only where `deny.toml` checks the targets the engine builds, which it does not today: a `[graph] targets` table naming the five targets of `rust-toolchain.toml` is the change that admits it, and `ring` in its place fails on `getrandom` 0.2.17 beside 0.4.3 on those five targets (`ssh` 20). `russh` pins `ssh-key = "=0.7.0-rc.12"`, a prerelease, exactly (`ssh` 2). `age` has no release that passes, so ledger row [25] waits on a release of `main` with a `skip` row for `thiserror@1` and an ignore of RUSTSEC-2026-0374, or on a git row under `[sources]`.

Candidates of row [24] that fail, each with defaults off and the fewest features that sign a `PUT`, a `GET`, a `DELETE`, and a `ListObjectsV2` (`bucket` 12 to 18):

| [INDEX] | [CRATE]                                         | [NEWEST]             |
| :-----: | :---------------------------------------------- | :------------------- |
|  [01]   | `object_store`                                  | 0.14.2               |
|  [02]   | `opendal`, `opendal-core`, `opendal-service-s3` | 0.59.5               |
|  [03]   | `reqsign`, `reqsign-aws-v4`, `reqsign-core`     | 0.20.9, 3.5.0, 3.3.4 |
|  [04]   | `aws-sigv4`                                     | 1.6.6                |
|  [05]   | `minio`                                         | 0.4.0                |
|  [06]   | `rust-s3`                                       | 0.38.0               |
|  [07]   | `s3s`                                           | 0.17.0               |

What each candidate fails on:
- Row [01]: `chrono` refused; `quick-xml` 0.41 beside 0.42, `base64`, `digest`, `crypto-common` pairs
- Row [02]: `anyhow` refused; `jiff` 0.2.46 beside 1.0.2
- Row [03]: `anyhow` refused through `reqsign-core`; `base64` 0.23 beside 0.22
- Row [04]: `time` refused
- Row [05]: `chrono` and `reqwest` refused, license CDLA-Permissive-2.0 of `webpki-roots` refused
- Row [06]: `reqwest` and `time` refused, the same license, `quick-xml` and `sha2` pairs
- Row [07]: A server framework; `chrono` and `time` refused

Members phase [07] calls, each read at that release:
- Row [01]: `russh`
  - Member: `client::connect`, and `connect_stream` over any stream; no connect timeout in `Config`, so a call wraps it in `tokio::time::timeout`; keepalive off by default, `Handle::send_keepalive`
  - Source: `russh-0.65.4/src/client/mod.rs:1189-1215`, `:2777-2809`, `:1082`
- Row [02]: `russh`
  - Member:
    - `Handler::check_server_key`, false by default, compared by `key_data()`, since `ssh_key::PublicKey` equality takes its comment and a `.pub` file's key never equals the wire's
    - `known_hosts` reads exact and hashed entries alone
  - Source: `client/mod.rs:2846-2851`; `ssh-key-0.7.0-rc.12/src/public.rs:94-107`, `:374`; `keys/known_hosts.rs:77-128`
- Row [03]: `russh`
  - Member: `load_secret_key` and `authenticate_publickey`, and `AgentClient::connect_env` with `authenticate_publickey_with` for an agent
  - Source: `keys/mod.rs:251`; `client/mod.rs:494`, `:536`; `keys/agent/client.rs:75-88`
- Row [04]: `russh`
  - Member: `Channel::exec` then `wait` yielding data, standard error as `ExtendedData { ext: 1 }`, and `ExitStatus`
  - Source: `channels/mod.rs:542`, `:657`, `:95`
- Row [05]: `russh`
  - Member: `channel_open_session` and `Channel::exec` of `docker system dial-stdio` (decision [576]), and `Channel::into_stream` giving `ChannelStream`, tokio's `AsyncRead` and `AsyncWrite`, `Unpin + Send + 'static`, which the transport of `crates/drivers/src/docker.rs:109` takes in place of `UnixStream`
  - Source: `client/mod.rs:845`; `channels/mod.rs:663`; `channels/channel_stream.rs:28`, `:41`; `bollard-0.21.1/src/docker.rs:136-140`
- Row [06]: `russh`
  - Member: `tcpip_forward(address, 0)` returning the port sshd bound, `cancel_tcpip_forward`, and `Handler::server_channel_open_forwarded_tcpip` with an accept handle a drop refuses
  - Source: `client/mod.rs:935-961`, `:2960`
- Row [07]: `russh-sftp`
  - Member: Left out, refreshed at `cfe6a82` (row [02] of the first table):
    - Its members `SftpSession::new`, `open_with_flags_and_attributes`, and `posix_rename` were read, and an exec channel's standard input carries a file in their place
  - Source: `russh-sftp-4.0.0/src/client/session.rs:39`, `:126`, `:279`; `crates` 22
- Row [08]: `rusty-s3`
  - Member: `Bucket::new` with `UrlStyle::Path`, `put_object`, `get_object`, `head_object`, `delete_object`, `list_objects_v2` with `with_prefix` and `parse_response`, each presigned by `S3Action::sign`, and `headers_mut` signing `if-none-match`
  - Source: `rusty-s3-0.12.0/src/bucket.rs:71-98`, `:137`, `:282-338`; `actions/mod.rs:70-109`; `actions/list_objects_v2.rs:149`, `:229`
- Row [09]: `rusty-s3`
  - Member: `signing::sign` presigning any other request with service `s3`, which SeaweedFS's IAM API accepted for `CreateUser`, `ListUsers`, and `DeleteUser`, and AWS's IAM would refuse
  - Source: `signing/mod.rs:51-79`; `bucket` 36
- Row [10]: `age`
  - Member: `Encryptor::with_recipients`, `with_user_passphrase` by scrypt, `wrap_output` whose `finish` must run, `Decryptor::new` and `decrypt`; `x25519::Identity::generate` and `to_public`, text `AGE-SECRET-KEY-…` and `age1…`
  - Source: `age-0.12.1/src/protocol.rs:66-241`; `primitives/stream.rs:237`; `native/x25519.rs:24-25`, `:69`, `:88`
- Row [11]: `gix`
  - Member:
    - `open`, `head_commit`, `filter_pipeline(None)` with `worktree_file_to_object`, and `tree_index_status` with no pathspec
      - Then `into_index_worktree_iter(pathspecs)` for the pathspec half
      - `edit_tree` with `upsert`, `remove`, and `write`
      - `commit_as` writing a snapshot commit and its ref together, or `reference` for a clean tree
    - Combined `status().into_iter(patterns)` dropped a staged file outside the pathspec and wrote another tree
  - Source: `gix-0.91.0/src/filter.rs:159`; `src/status/tree_index.rs:41-52`; `src/status/index_worktree.rs:635`; `src/repository/object.rs:19`, `:334`; `build` 12, 13
- Row [12]: `bollard-buildkit-proto`
  - Member:
    - `Control`'s `ListWorkers` and `Solve` over h2c with prior knowledge on the daemon's socket
      - `SolveRequest` whose `frontend_inputs` hold the Dockerfile as a one-op `Mkfile` definition
      - Build argument for `SOURCE`, and exporter `moby` with `name`, answered by `containerimage.digest`
    - Each definition holds one `OpMetadata` entry, since BuildKit reads one with none as nil
  - Source: `moby/buildkit@v0.35.1:frontend/dockerui/context.go:150-165`, `solver/pb/ops.go:5-7`, `control/control.go:628-640`; `build` 5, 6; `ssh` 26

- `rusty-s3` holds no HTTP client:
  - Each action gives a presigned URL that `hyper` of row [35] sends over `hyper-rustls` of row [39], so the bucket form adds no second client or TLS stack
- `rusty-s3`'s `xml` feature brings `instant-xml`, a second XML reader beside `quick-xml` of row [16], and without it `ListObjectsV2` has no action
  - So a listing is signed by `signing::sign` and its body read by `quick-xml`'s reader
- Every other BuildKit client fails:
  - `bollard` 0.21.1 at `buildkit_providerless` needs `time` or `chrono` and dials the deprecated `/grpc` with `Upgrade: h2c`
  - Its fork `bollard-next` 0.22.1 does the same beside `io-lifetimes` and `windows-sys` pairs
  - `bollard-llb` 0.1.0 brings `sha2` 0.10, and `buildkit-client` 0.1.4 `openssl-sys` and `reqwest` over TCP alone
  - `buildkit-rs` 0.1.0 and `buildkit-proto` 0.2.0 fail advisories, and `wfe-buildkit-protos` 1.11.4 a `prettyplease` pair
  - `moby-buildkit-v1` is absent from crates.io (`build` section 2)
- Ledger row [44], the SigV4 signer of phase [06]'s IAM calls and bucket options (open row [169]), is answered by the same crate
  - Run against SeaweedFS 4.55 (`bucket` 36)
  - Four option calls of decision [464] stay unrun
  - AWS asks a `Content-MD5` or checksum header on `PutBucketCors` and `PutBucketLifecycleConfiguration`

### [02.2]-[CONCERNS_WITHOUT_A_ROW]

- Row [01]: Doppler's secrets API
  - Owner read: None: `hyper` with `hyper-rustls` of rows [35] and [39], one `GET` of a config's secrets as JSON through `serde_json`
  - Searched: Doppler publishes no Rust client; ARCH section 03 lists no `doppler` helper
- Row [02]: OpenTofu's provider lock file
  - Owner read: `hcl-rs` 0.20.0, row [29] amended (section 01.1 [11])
  - Searched: crates.io `terraform` and `hcl`: `terraform-wrapper` 0.4.0 drives the CLI, and no crate types Terraform JSON
- Row [03]: A terminal in raw mode for `connect`
  - Owner read: `rustix` at `termios`, row [38]
  - Searched: `crossterm` adds a crate for one call
- Row [04]: A host key the engine generates for a rented machine
  - Owner read: `russh::keys`, through `ssh-key` 0.7.0-rc.12 that `russh` pins, writing OpenSSH text
  - Searched: `PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)` compiled at `rand` 0.10.4 with `sys_rng`, and a bare `SysRng` failed E0271 (`crates` 27, 28)
- Row [05]: The body of `ListObjectsV2` without `instant-xml`
  - Owner read: `quick-xml` of row [16] at its reader, no feature
  - Searched: `rusty-s3` at `xml` adds `instant-xml` (row [03] of section 02.1)
- Row [06]: Programs phase [07] runs
  - Owner read: `tofu` fetched at 1.13.10 (`fetch`), `registry:3.1.2` and `traefik:v3.8.0` pinned by digest under decision [524], `git daemon` of the deploying computer's Git
  - Searched: OpenTofu 1.13.10 of 2026-11-23, distribution v3.1.2 of 2026-09-24, Traefik v3.8.0 of 2026-11-23, newest on GitHub today
- Row [07]: An ACME client for DNS-01
  - Owner read:
    - None passes: `instant-acme` 0.8.5 fails on `time` (section 02.1 [10])
    - Helper program of ARCH section 03 in a one-off container takes the engine's DNS token and the store's account key
  - Searched: crates.io `acme`: `instant-acme` holds DNS-01, profiles, external account binding, and ARI's `replaces`, its renewal window behind the banned `time` (`crates` 15 to 18)

### [02.3]-[VENDORS_AND_PROGRAMS]

Read again on 2026-11-25 UTC for the refresh, each fact a row of `vendors`:

| [INDEX] | [SUBJECT]                  | [BEARS_ON]                                                                         |
| :-----: | :------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | B2 conditional writes      | Gap 04.1 [06], contradiction 01.1 [07]                                             |
|  [02]   | Hetzner Object Storage     | Gaps 04.1 [05], [10]                                                               |
|  [03]   | R2 `DeleteObject`          | Gap 04.1 [05]                                                                      |
|  [04]   | Hetzner Cloud plans        | Open row [51], gap 04.4 [07], the `cx23` of `growth.md:50` and `observation.md:29` |
|  [05]   | Hetzner image              | Gap 04.4 [01]                                                                      |
|  [06]   | Releases                   | Section 02.2 [06]                                                                  |
|  [07]   | `pgschema`                 | Gap 04.14 [01]                                                                     |
|  [08]   | `buildx` native gRPC       | Decision [new-3] of section 09                                                     |
|  [09]   | Traefik file provider, run | Gap 04.12 [02]                                                                     |
|  [10]   | `git daemon` on CI         | Gap 04.7 [05]                                                                      |

Fact of each subject:
- Row [01]:
  - `PutObject` still lists no `If-None-Match` or `If-Match`, `b2_upload_file` takes no conditional header, a report of 2026-11-21 has B2 answer 501, and Backblaze announced nothing (`vendors` 1 to 6)
  - Trial [04] had B2 answer 501 `NotImplemented` to `If-None-Match: *` on an absent and on a held key and to `If-Match` on `PUT` and `DELETE` (2026-11-25)
- Row [02]:
  - Its page is unchanged since 2024-09-23
  - 2 third parties report `If-None-Match: *` answering 412 as it should, `If-Match` on `PUT` matching an unquoted ETag alone, and `DELETE` ignoring `If-Match` (`vendors` 7 to 9)
- Row [03]:
  - Still lists no conditional header at `cloudflare-docs@cd05cef` of 2026-11-10 (`vendors` 10, 11)
  - R2 refused a stale `If-Match` on `DELETE` with 412 and kept the object (trial [04], 2026-11-25)
- Row [04] (`vendors` 12 to 15):
  - Every CX and CAX plan carries "not available" on Hetzner's own page, and no CPX or CCX row does
  - Hetzner's incident of 2026-06-26 restricting new servers for new and some existing customers is open
- Row [05]: Debian 13 is `debian-13` (`vendors` 16)
- Row [06], none past what the evening's files name (`vendors` 17 to 35):
  - Docker 29.10.1, BuildKit v0.35.1, buildx v0.39.1, Traefik v3.8.0, CoreDNS v1.15.0, distribution v3.1.2
  - OpenTofu 1.13.10, Lima v2.3.0, pgBackRest 2.60.1, Tailscale v1.104.7, `terraform-provider-tailscale` v0.30.0
  - `hcloud` v1.70.2, `cloudflare` v5.29.0, cloudflared 2026.11.2, Collector v0.166.0
  - VictoriaMetrics v1.157.0, VictoriaLogs v1.54.0, VictoriaTraces v0.13.0
- Row [07]: Newest stable is v1.15.0 and v2.0.0 a prerelease of 2026-11-22 at `1b7eaf2`, still mapping 14 to 18 alone, and no change or issue names 19 (`vendors` 25)
- Row [08]: Pull requests #3369 and #3780 still open (`vendors` 36)
- Row [09]:
  - In a watched folder a `.yml.tmp` file is skipped as an unsupported extension (`traefik@v3.8.0:pkg/provider/file/file.go:191`, `vendors` 37 to 42)
    - Its rename to `a.yml` loaded the router within 3 s, and a rename over `a.yml` replaced it
    - Every event reloads the whole folder
  - Files were written inside the container, since Colima shares no `/private/tmp`
- Row [10]: GitHub's `ubuntu-24.04` image installs Git 2.56.1 from the git-core PPA, whose package holds `/usr/lib/git-core/git-daemon` (`vendors` 44 to 46)

## [03]-[SLICES]

Section 07 holds the order of `cfe6a82` and 3 slices the evening's research added, S18 to S20; the tables below keep the first reading. Each slice sits where phase [05]'s rule places it: data in `catalog` and `providers`, rules over a document in `resolver`, a plan over observed state in `planner`, I/O in `drivers` under a folder per driver (ARCH:385), order and procedures in `executor`, stored records in `store`, and commands in the binary. Landed and read by every slice: `resolver::placed` (`crates/resolver/src/lib.rs:134`), which gives each container, daemon, instance, process, and route of a named environment with the machine it lands on; the Docker plan and its transport; the supervisor plan of systemd units and the `tend` timer files (`crates/planner/src/supervisor.rs:97`, `:272`); `fetch` with its pinned, hashed downloads; and `executor::applied`. Phase [06] adds before phase [07] starts: the `store` crate's file form, each member's `machine` form as data, the share procedure's traits in `types`, the PostgreSQL member image, and `up` and `exec`.

```mermaid
flowchart LR
    store["S1 Store, bucket form and lock"] --> capacity["S4 Capacity"]
    secrets["S2 Secret store"] --> ssh["S3 SSH reach"]
    secrets --> capacity
    ssh --> baseline["S6 Machine baseline"]
    capacity --> units["S5 Units and plan"]
    ssh --> units
    snapshot["S7 Snapshot"] --> build["S9 Image build"]
    bases["S8 Bases and Dockerfile"] --> build
    ssh --> build
    build --> registry["S10 Registry tunnel"]
    baseline --> parts["S11 Parts on a machine"]
    parts --> structure["S14 Structure"]
    parts --> backup["S15 Backups"]
    capacity --> proxy["S12 Reverse proxy and routes"]
    baseline --> proxy
    registry --> release["S13 Release"]
    proxy --> release
    parts --> release
    structure --> release
    parts --> acts["S16 logs, connect, exec"]
    parts --> upgrade["S17 Major upgrade, phase 10"]
    backup --> upgrade
```

| [INDEX] | [SLICE]                       | [DECISIONS]                                                                      |
| :-----: | :---------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | S1 Store, bucket form         | [162], [178], [188], [286], [366], [455], [620]; ARCH 02.3; open row [169]       |
|  [02]   | S2 Secret store               | [191], [192], [335]; SHAPE:106-108, :277                                         |
|  [03]   | S3 SSH reach                  | [186], [395], [477], [576]; ARCH:97, :109-110; DESIGN:564                        |
|  [04]   | S4 Capacity                   | [140], [148], [184], [185], [186], [188], [192], [197]; ARCH 02.4; open row [51] |
|  [05]   | S5 Units and plan             | [113], DESIGN:1114-1116                                                          |
|  [06]   | S6 Machine baseline           | [203], [205], [211], [251], [488], [489], [514]; ARCH:105-108; DESIGN 07.2       |
|  [07]   | S7 Snapshot                   | [354], [358]; DESIGN 09.1 "Snapshot"; ARCH:116-118                               |
|  [08]   | S8 Bases and Dockerfile       | [195], [198], [350]; DESIGN 09.1, 09.2 "Rebuild"                                 |
|  [09]   | S9 Image build                | [358], [394], [482]; open row [120]                                              |
|  [10]   | S10 Registry tunnel           | BRIEF [48]; DESIGN:950-951; `behind/docker-api-150-newest.md` 4.5, 4.8           |
|  [11]   | S11 Parts on a machine        | [258], [453]; DESIGN 06.6; `research/reachability.md` 05.5                       |
|  [12]   | S12 Reverse proxy and route   | [176], [177], [374], [635], [636]; DESIGN 06.3; open row [165]                   |
|  [13]   | S13 Release                   | [47], [351], [635]; DESIGN 09.3; open row [165]                                  |
|  [14]   | S14 Structure                 | [317], [337], [339], [355]; DESIGN 06.6 "Structure"                              |
|  [15]   | S15 Backups                   | [178], [356]; DESIGN:448-453; `behind/stores.md` P1                              |
|  [16]   | S16 `logs`, `connect`, `exec` | [236], [257], [591]; SHAPE:392-394, DESIGN:1138-1140                             |
|  [17]   | S17 Major upgrade             | DESIGN 06.6 "Upgrade", 06.7; `behind/docker-api-144-149.md` C1                   |

- Row [01]: S1 Store, bucket form
  - Gives: The store's bucket form over the state bucket at the object storage form of the backend's `forms` (decision [620]):
    - OpenTofu state per unit, the history, generated credentials, each encrypted to the root key
    - One lock object per unit taken by a write with `If-None-Match: *`, a holder refused naming the lock's run
  - Owner: `crates/store/src/bucket.rs` (new), beside phase [06]'s file form
- Row [02]: S2 Secret store
  - Gives: Each secret value, vendor credential, owned machine's key, and the root key read by name from the secret store
    - Doppler where the backend's `forms` names `doppler.project()` (decisions [577] and [622])
    - Under `local`, from `ZIRBANA_<SETTING>` (decision [335])
  - Owner: `crates/drivers/src/secrets.rs` (new), Doppler's API over `hyper-rustls` of row [39]
- Row [03]: S3 SSH reach
  - Gives: One `russh` connection per machine:
    - Host key checked, a key from S2, and commands on exec channels with their exit status
    - Files on an exec channel's standard input (refreshed at `cfe6a82`)
    - Docker reached through `docker system dial-stdio` on an exec channel per request, handed to `bollard` as a stream
    - Remote forwards for the registry and `git daemon`
  - Owner: `crates/drivers/src/ssh.rs` (new); a second transport beside `reached` in `crates/drivers/src/docker.rs`
- Row [04]: S4 Capacity
  - Gives:
    - Rented machine made by its vendor's Terraform form, its access key and host key by cloud-init
      - Through `tofu` run from Terraform JSON with a local backend, state copied through S1 and encrypted by the root key
    - Owned machine as its `ssh` value states
  - Owner: `crates/providers/src/digitalocean.rs`, `cloudflare.rs`, `backblaze.rs`; `crates/drivers/src/vendor/tofu.rs` (new) with a `tofu` pin
- Row [05]: S5 Units and plan
  - Gives: Units of a named environment (backend, machines, environment, apps), carried out in unit order by `executor` with procedures looked up:
    - One plan joining `tofu plan -json`, each machine's Docker plan, and each machine's supervisor plan
  - Owner: `crates/planner/src/plan.rs`, `crates/planner/src/unit.rs` (new), `crates/executor/src/lib.rs`, the binary's `plan` and `apply`
- Row [06]: S6 Machine baseline
  - Gives, each a marked file read back by the next plan:
    - Docker by the pinned script, the user's group and a new connection after it, and Git
    - Engine's Linux copy under `/var/lib/zirbana/engine/<version>/`
    - `tend` system timer, and a declared daemon's units
  - Owner: `crates/drivers/src/machine.rs` (new); the supervisor driver over S3's exec channels
- Row [07]: S7 Snapshot
  - Gives:
    - Working tree as one Git tree object limited by pathspecs, and the ref `refs/zirbana/snapshots/<tree>`
    - Snapshot commit for uncommitted work, and `git daemon` on a loopback port of the deploying computer
  - Owner: `crates/drivers/src/git.rs` (new)
- Row [08]: S8 Bases and Dockerfile
  - Gives:
    - Each base's pin by digest, and its generated multi-stage Dockerfile
    - Closures of pnpm and Cargo read from the snapshot's manifests, and those of uv and .NET read by their tool in a container
    - Rebuild hash
  - Owner: `crates/catalog/src/bases/{node,python,dotnet,rust,files}.rs` (new) with their pins
- Row [09]: S9 Image build
  - Gives: An app's image built from S8's Dockerfile with S7's snapshot as its Git source
    - On this computer's daemon or the target machine's over S3, labelled with its revision, tree id, and rebuild hash
  - Owner: A client of BuildKit's `Control` beside `built` in `crates/drivers/src/docker.rs`
- Row [10]: S10 Registry tunnel
  - Gives:
    - Pinned `registry:3` on the deploying computer's loopback, the image pushed there by digest
    - Each machine pulling it from `127.0.0.1:<port>` through a remote forward
    - Old release images removed as the owner decides
  - Owner: `crates/drivers/src/docker.rs`, `crates/drivers/src/ssh.rs`; a pin in `crates/drivers/src/docker`
- Row [11]: S11 Parts on a machine
  - Gives: Each member's `machine` form created through S3's Docker:
    - Published on the private network address alone where another machine reaches it
    - Its shares made through a port S3 forwards, and PostgreSQL's memory settings computed at start
  - Owner: `crates/planner/src/docker.rs`, `crates/drivers/src/{postgres,valkey,seaweedfs}.rs` of phase [06]
- Row [12]: S12 Reverse proxy and route
  - Gives (decisions [635] and [636]):
    - Traefik member on every machine of the environment on ports 80 and 443
    - Its dynamic files written over S3's exec channel into a watched folder
    - Certificate per name the engine orders by ACME DNS-01 and writes to every proxy
    - `A` and `AAAA` record per machine with a public address through Cloudflare's provider
  - Owner: `crates/catalog/src/reverse_proxy/traefik.rs` (new), the resolver's proxy instance, `crates/providers/src/cloudflare.rs`
- Row [13]: S13 Release
  - Gives: A new release of each process (decision [635]):
    - Started beside with no published port
    - Added to every proxy and gated by its check passing there, or by its container's start where it states no `ready`
    - Then the old removed, drained, and stopped
    - Stop-first for a host port or a single volume holder, settings and secrets as variables
  - Owner: `crates/planner/src/release.rs` (new), `crates/executor/src/lib.rs`
- Row [14]: S14 Structure
  - Gives: A `structure` folder diffed and applied by pgschema in a one-off container from the instance's image on its network
    - Change that loses data applied only under `allow`
    - Adding changes before a release and removing ones after
  - Owner: `crates/drivers/src/postgres.rs`, the image's pgschema of decision [355]
- Row [15]: S15 Backups
  - Gives:
    - WAL archiving by pgBackRest as standing configuration, and a base backup and verify on a timer per stateful instance
    - SeaweedFS's `weed filer.backup` and Valkey's append-only copy to the environment's `backup` bucket
    - Restore
  - Owner: `crates/catalog/src/relational_database/postgres.rs` and the other member files, `crates/planner/src/supervisor.rs` for the timer, `crates/drivers/src/postgres.rs`
- Row [16]: S16 `logs`, `connect`, `exec`
  - Gives: Acts on a machine, a part, an app, and a daemon by name:
    - Shell or a part's own client on a terminal in raw mode, logs through the observation interface of decision [591], and one command run there
  - Owner: `crates/cli/src/commands/{logs,connect}.rs` (new) after open row [178], `exec.rs` of phase [06]
- Row [17]: S17 Major upgrade
  - Gives: A PostgreSQL instance raised by `pg_upgrade --swap --jobs` in a one-off container from the new image
    - Old major's files mounted from its kept image, and refused with no `backup`
  - Owner: `crates/catalog/src/relational_database/postgres.rs`, `crates/drivers/src/postgres.rs`, at phase [10] by ARCH:600

| [INDEX] | [SLICE] | [TRIAL]                | [WAITS_ON]                                         |
| :-----: | :------ | :--------------------- | :------------------------------------------------- |
|  [01]   | S1      | [04]                   | Row [25]'s `age`, gap 04.1 [06], phase [06] S4     |
|  [02]   | S2      | None                   | Doppler project and token                          |
|  [03]   | S3      | [06]                   | Rows [23] and the `[graph] targets` of `deny.toml` |
|  [04]   | S4      | [05]                   | S1, S2, a DigitalOcean and a Cloudflare account    |
|  [05]   | S5      | None                   | S3, S4, phase [06]'s traits                        |
|  [06]   | S6      | [21]                   | S3, phase [05]'s own copy and timer                |
|  [07]   | S7      | [26], [27], [31]       | Gap 04.7 [01]                                      |
|  [08]   | S8      | [14], [28], [29]       | None                                               |
|  [09]   | S9      | [13], [15], [24], [32] | Open row [120] decided, the `anyhow` wrapper row   |
|  [10]   | S10     | [06], [23]             | S3, S9                                             |
|  [11]   | S11     | [36] on Linux          | S3, S6, phase [06] S1 to S9                        |
|  [12]   | S12     | [22]                   | S4, S6, phase [04]'s proxy member                  |
|  [13]   | S13     | [22]                   | S10, S11, S12, open row [165]                      |
|  [14]   | S14     | [10], [11]             | Build of pgschema that accepts 19                  |
|  [15]   | S15     | [10]                   | S6, S11                                            |
|  [16]   | S16     | None                   | S3, S11                                            |
|  [17]   | S17     | None in section 09     | Phase [10]                                         |

- Row [01]: S1
  - Reads: Phase [06]'s file form, the backend's object storage form (decision [620])
  - Adds: The bucket form, the lock, the root key's encryption
  - Tests:
    - `live-tests/tests/store_locks_a_unit.rs` on the SeaweedFS member: 2 runs at once with one refused naming its holder, a record read back encrypted, a listing by prefix
    - Rows in `tests/src/store.rs` for object names and the lock's JSON
- Row [02]: S2
  - Reads: `doppler.project()` in the backend's `forms` (decision [620])
  - Adds: One `GET` of a config's secrets
  - Tests: A refusal per missing name in `tests/src/secrets.rs` over a recorded answer, and one live read against a Doppler project
- Row [03]: S3
  - Reads: A machine's address, user, key, host key
  - Adds: The connection, exec, files over exec, the socket stream, remote forwards
  - Tests: `live-tests/tests/ssh_reaches_docker.rs` on a machine stand-in:
    - Wrong host key refused, exec with its exit status, an SFTP file at its mode, and `bollard` over the channel
    - Pull from this computer's registry through a remote forward
- Row [04]: S4
  - Reads: `digitalocean.server`, `ssh`, S1, S2
  - Adds: Terraform JSON, the `tofu` driver, a lock file
  - Tests: JSON snapshot per vendor value in `tests/src/providers.rs`; `live-tests/tests/tofu_makes_a_machine.rs` creating, drifting, and correcting one machine and one record
- Row [05]: S5
  - Reads: `placed`, each driver's observed state
  - Adds: Units, one plan, procedures looked up
  - Tests: Rows in `tests/src/plan.rs`: units in order for a backend of 2 machines, a vendor change from a recorded `tofu plan -json`, a failed unit stopping the rest
- Row [06]: S6
  - Reads: S3, the engine's Linux copy
  - Adds: Baseline steps and their record
  - Tests: Snapshots of unit, timer, and record bytes in `tests/src/machine.rs`; `live-tests/tests/baseline_converges.rs` on a stand-in with systemd: a hand edit of a unit seen by the next plan
- Row [07]: S7
  - Reads: A working tree
  - Adds: A tree, a ref, a served repository
  - Tests: `live-tests/tests/snapshot_equals_git.rs`: every case of ARCH:645 and of ARCH:646, and a pathspec-limited tree against a full one (ARCH:650)
- Row [08]: S8
  - Reads: Each source value, each base pin
  - Adds: Generated Dockerfiles, closures, the rebuild hash
  - Tests: Dockerfile snapshots per base in `tests/src/bases.rs`; closures of a pnpm and a Cargo workspace against `pnpm ls` and `cargo metadata`, and uv's and .NET's in a container
- Row [09]: S9
  - Reads: S7's ref, S8's Dockerfile, S3's stream
  - Adds: A `Control.Solve` client
  - Tests: `live-tests/tests/image_builds_over_grpc.rs`: the probe of `build` 5 as a case, a wrong checksum refused, one image id on 2 builds of one tree, and the same over S3 on a stand-in
- Row [10]: S10
  - Reads: S3, S9's image
  - Adds: The local registry, a push, a pull by digest
  - Tests: `live-tests/tests/registry_reaches_a_machine.rs`: a pull on a stand-in by digest through a remote forward, whole layers moved, and a refusal on a daemon listing `insecure-registries`
- Row [11]: S11
  - Reads: Phase [06]'s member forms and shares, S3
  - Adds: A part on a machine, shares through a channel, memory settings
  - Tests: `live-tests/tests/parts_run_on_a_machine.rs`: each member on a stand-in, a share made through a forwarded channel, a part published on a private address alone
- Row [12]: S12
  - Reads: Routes of `placed`, S4's addresses, S3
  - Adds: The Traefik member, its files, DNS records
  - Tests: Traefik file snapshots in `tests/src/traefik.rs`; a live case of a route served on a stand-in with a renamed file seen; a record through Cloudflare's provider
- Row [13]: S13
  - Reads: S9 or S10's image, S12, S11
  - Adds: The release sequence
  - Tests: Rows of each order in `tests/src/release.rs`; `live-tests/tests/release_under_load.rs` with no failed request
- Row [14]: S14
  - Reads: A `structure` folder, the instance
  - Adds: A diff, an apply, a hazard refusal
  - Tests: Trial [11]'s case and trial [10]'s structure case on the member image
- Row [15]: S15
  - Reads: `backup`, each stateful instance
  - Adds: Archive settings, timers, restores
  - Tests: Trial [10]'s backup case on the SeaweedFS member, a restore to a point in time, and SeaweedFS's and Valkey's paths
- Row [16]: S16
  - Reads: A name, the state that resolves it
  - Adds: `logs`, `connect`, `exec` on a machine
  - Tests: A live case per kind of name on a stand-in, a terminal case through a pseudo-terminal
- Row [17]: S17
  - Reads: An instance and the kept image of its old major
  - Adds: The upgrade procedure
  - Tests: The run of `build` 25 as a case on the member image

Slices that run beside each other with no shared file:
- S2, S7, and S8 start first: Doppler's API, `gix` once gap 04.7 [01] is answered, and the bases' pins and generators touch no file another slice opens
- S1 starts once phase [06] S4 lands and row [25] has an `age` that passes, S3 once `deny.toml` names its targets
- S4 follows S1 and S2, and S6 follows S3 and phase [05]'s `tend` slice
- S5 follows S3 and S4, in `planner` and `executor`, which no other slice opens
- S9 follows S7 and S8, and S10 follows S9; S11 follows S6 beside them
- S12 follows S4 and S6, S13 waits on S10, S11, and S12, and S14 to S16 follow S11 beside each other

Open rows of `STANDARD.md` section 08 that phase [07] answers, each placed:

| [INDEX] | [ROW] | [SLICE]           |
| :-----: | :---- | :---------------- |
|  [01]   | [51]  | S4                |
|  [02]   | [120] | S9                |
|  [03]   | [165] | S12, S13          |
|  [04]   | [169] | S1                |
|  [05]   | [182] | S11               |
|  [06]   | [193] | Section 07        |
|  [07]   | [194] | S18 to S20        |
|  [08]   | [198] | S6, S11, S12, S16 |

Answer to each open row:
- Row [01]: DigitalOcean's regions and sizes become data of `crates/providers/src/digitalocean.rs` (decision [552]), read again at the slice's date (gap 04.4 [07])
- Row [02]:
  - One route: `Control.Solve` over gRPC on the daemon's socket with no session, run from Rust
  - Quiet `/build` takes no inline Dockerfile beside a Git context, and buildx v0.39.1 still dials the deprecated `/grpc` (gap 04.9 [01])
- Row [03]: Decisions [527], [528], [635], and [636] state:
  - Spread of replicas, no host port, the proxy on every machine, and each edge form with its certificate
- Row [04]: `rusty-s3` 0.12.0 signs both the bucket and SeaweedFS's IAM calls over `hyper` and passes the bans, every other candidate failing (section 02.1)
  - So phase [06] S8's signer is answered too
- Row [05]: Decisions [559] and [560] give each queue one home database
  - They install the work schema in each database of an app naming a queue or a stream
  - So a send joins its sender's transaction, and S11 installs that schema on a machine
- Row [06]:
  - Observation enters as phases O1 to O3 beside [07] (`observation.md` 07)
  - Identity, mail, and webhooks enter as a phase after [07] beside [08] (`integrations.md` 07)
  - Delivery stays [08] with 3 pieces moved into S8, S13, and S15
- Row [07]:
  - `growth.md` 07 places a second machine's work in phase [07], behind phase [04]'s derived placement:
    - S18 tailnet join, S19 names, the proxy over replicas in S12, and S20 moves
  - Hosted forms and the cluster stay [10] and [11]
- Row [08]: O1 runs beside [07]'s early slices and O2 lands before [07] closes
  - So S11 takes `json-file` and the Collector's container, S12 Traefik's OTLP, and S16 `logs` from VictoriaLogs

## [04]-[GAPS]

Each behavior a slice's tests need that no decision states, with the pick this file proposes. Marks: `fact` (a named source or a run settles it), `default` (this product chooses), `owner` (only the owner holds it).

### [04.1]-[S1_STORE_BUCKET_FORM]

- Row [01]: Which client reaches the bucket (open row [169], its bucket half)
  - Options: Section 02.1's seven failing crates; `rusty-s3` over `hyper`
  - Pick:
    - `rusty-s3` 0.12.0 at `aws-lc-rs`, each action presigned and sent by `hyper` over `hyper-rustls`, the only candidate that passes the bans
    - R2 refuses a presigned bucket-level call with 400 and Cloudflare's API sets its options
      - So a hosted form's options wait on `research/bucket-options.md` [new-5] (decision [558], trial [04], 2026-11-25)
  - Mark: `fact`: `bucket` 10 to 18
- Row [02]: What reads a listing
  - Options: `rusty-s3`'s `xml` with `instant-xml`; `quick-xml`'s reader
  - Pick: `quick-xml`'s reader of row [16], a listing signed by `signing::sign`, so one XML crate stays (STANDARD:108)
  - Mark: `default`
- Row [03]: The store's object layout
  - Options: Per backend; per environment; per unit
  - Pick: `<backend>/<unit>/state.age`, `<backend>/<unit>/lock`, `<backend>/<unit>/credentials.age` (refreshed at `cfe6a82`, gap [10]), and `<backend>/history/<unit>/<time>.age`, a unit named as section 04.5 [01] names it
  - Mark: `default`
- Row [04]: What a lock holds, and how a crashed run's lock goes
  - Options: An expiry; a command a person runs; none
  - Pick: The holder's user, host, engine version, command, and start time as JSON, no expiry, released by the holder's `DELETE`
    - Refusal naming the holder and `zirbana unlock <unit>`, which removes a crashed run's lock and names its holder
  - Mark: Directing session, 2026-11-25: decision [658]
- Row [05]: Whether a lock is released by `DELETE` with `If-Match`
  - Options: Conditional; plain
  - Pick: Plain `DELETE` by its holder, since a holder of the lock needs no compare
    - Where SeaweedFS and R2 each refuse a stale `If-Match` on `DELETE` with 412 (`bucket` 34, trial [04], 2026-11-25)
  - Mark: `fact` for both, `default`
- Row [06]: The store drawn on B2 (SHAPE:92, :262), whose `PutObject` lists no conditional header, refreshed at `cfe6a82`
  - Options: Keep the sketch and trust reports; refuse a bucket that refuses `If-None-Match` at planning by name; draw R2
  - Pick: A store whose bucket answers `If-None-Match: *` with neither 200 nor 412 refused at planning by name
    - B2 answered 501 to every conditional write in trial [04] on 2026-11-25
    - Each sketch of `SHAPE.md` draws `store: cloudflare.r2('<bucket>')`
    - Where R2 gave one 200 and one 412 in each of twenty races (decision [548])
  - Mark: Directing session, 2026-11-25
- Row [07]: A store bucket with versions on, where Hetzner refuses conditional writes
  - Options: Refuse; never version
  - Pick: Never versioned, as decision [188] makes the store's bucket private with no other field (`bucket` 39)
  - Mark: `fact`
- Row [08]: What the root key is, and what encrypts the bucket form
  - Options: An `age` X25519 identity; a passphrase; OpenTofu's own encryption alone
  - Pick:
    - `age` X25519 identity, `AGE-SECRET-KEY-…`, in the secret store as `ZIRBANA_ROOT_KEY`, each object encrypted to its recipient, and OpenTofu's `pbkdf2` fed from it (section 04.4 [06])
    - `age` taken at `main` from its repository by an `allow-git` row (ledger row [25])
  - Mark: `default`; owner, 2026-11-25, of exceptions to the bans and a crate taken from its repository: "its fine just give exceptions"
- Row [09]: Who makes the store's bucket and its key
  - Options: A person by hand; the account unit
  - Pick: A person by hand (DESIGN:1150, decision [178])
    - Engine checks the conditional write on it at the first `plan`, refusing the store by name where it fails
  - Mark: `fact`, `default` for the check
- Row [10]: How 2 units' runs keep generated credentials (contradiction 01.1 second list [08]), refreshed at `cfe6a82`
  - Options: One record and lock per backend, as decision [455]'s file form; one shared record by `If-Match`; one record per unit
  - Pick: One record per unit, `<backend>/<unit>/credentials.age`, written under that unit's own lock and read by later units by a plain `GET`
    - So no 2 runs write one object and no `If-Match` enters, since Hetzner answered 412 to a correct quoted `If-Match` in a third party's run (section 02.3 [02])
  - Mark: `default`, second round F4

### [04.2]-[S2_SECRET_STORE]

| [INDEX] | [QUESTION]                                                     | [MARK]    |
| :-----: | :------------------------------------------------------------- | :-------- |
|  [01]   | How the engine reads Doppler                                   | `default` |
|  [02]   | Where the Doppler token comes from                             | `default` |
|  [03]   | Name of an owned machine's key in the secret store (SHAPE:277) | `default` |
|  [04]   | Which config of a Doppler project an environment reads         | `default` |

- Row [01]: How the engine reads Doppler
  - Options: Doppler's HTTP API; the `doppler` program fetched as a helper
  - Pick: The API's secrets download for one project and config over `hyper-rustls` of row [39], which the engine already links, with no helper program
    - ARCH section 03 lists none for Doppler, and a helper is for what Rust lacks
- Row [02]: Where the Doppler token comes from
  - Options: `DOPPLER_TOKEN` in the invoking environment; Doppler's own login
  - Pick: `DOPPLER_TOKEN` of the invoking environment alone, refused by name where absent, and in CI the environment's `DOPPLER_TOKEN_<ENVIRONMENT>` repository secret passed as `DOPPLER_TOKEN` (decision [646])
- Row [03]: Name of an owned machine's key in the secret store (SHAPE:277)
  - Options: `<MACHINE>_SSH_KEY`; a name under the product's prefix
  - Pick: `ZIRBANA_MACHINE_<NAME>_KEY` in OpenSSH's private key text, the machine name upper-cased by `heck` as a variable is (decision [351]), and the root key as `ZIRBANA_ROOT_KEY`
- Row [04]: Which config of a Doppler project an environment reads
  - Options: One config per environment named alike; one config for all
  - Pick: The config named for the environment, as Doppler's own environments are named, refused by name where Doppler holds none

### [04.3]-[S3_SSH_REACH]

- Row [01]: How Docker's socket reaches `bollard`
  - Options: A `direct-streamlocal` channel per request; `docker system dial-stdio` on an exec channel
  - Pick: `docker system dial-stdio` on an exec channel per request, the one stream form (decision [576], trial [06])
    - Tailscale SSH refused a `direct-streamlocal` channel to Docker's socket as `AdministrativelyProhibited`
  - Mark: `fact`, decision [576]
- Row [02]: A machine whose sshd sets `AllowStreamLocalForwarding no` or `AllowTcpForwarding no`
  - Options: Fall back to `dial-stdio`; refuse naming the setting
  - Pick: No refusal at planning: `dial-stdio` holds under `AllowStreamLocalForwarding no`, and a remote forward's refusal is named when it is attempted (decision [576])
  - Mark: `fact`, decision [576]
- Row [03]: How the host key is compared
  - Options: `PublicKey` equality; key data
  - Pick: `key_data()` against the key the store keeps (section 04.4 [03], [04]), since equality takes a `.pub` file's comment (`ssh` 6)
  - Mark: `fact`
- Row [04]: Where the client key comes from
  - Options: An SSH agent; the secret store
  - Pick:
    - Secret store alone, decoded in memory, since an act takes a name and nothing else (SHAPE:383) and a CI runner holds no agent
    - Agent authenticated too (`ssh` 9)
  - Mark: `default`
- Row [05]: Connect timeout and keepalive
  - Options: `russh`'s defaults, none; stated
  - Pick: `tokio::time::timeout` of 30 s around `connect`, and `keepalive_interval` of 15 s with `keepalive_max` 3
  - Mark: `default`, a dead peer Unverified
- Row [06]: Which port a remote forward takes, and 2 deploys on one machine
  - Options: A fixed port; port 0
  - Pick:
    - Port 0, which returned the port sshd bound under `GatewayPorts no` (43901)
      - So 2 connections hold 2 ports and each deploy names its own in the image reference it pulls (`ssh` 27)
    - Forward of a repository's `git daemon` keeps that repository's port across commands (decision [578])
  - Mark: `fact`
- Row [07]: How a forwarded connection reaches the local registry or `git daemon`
  - Options: One handler per forward; a map from bound port to local address
  - Pick: One handler holding a map from each bound port to its local address, opening a `TcpStream` there and copying both ways
  - Mark: `default`
- Row [08]: How files reach a machine, root-owned ones included, corrected at `cfe6a82`
  - Options: SFTP as root; SFTP then `sudo -n install`; an exec channel's standard input
  - Pick: An exec channel running `sudo -n install -D -m <mode> -o <owner> /dev/stdin <path>.tmp` then `sudo -n mv -f <path>.tmp <path>`:
    - Its bytes on the channel's standard input closed by `Channel::eof`
    - S4's cloud-init listing `packages: [sudo]` so a root login runs the same line, one form for `root` and a sudo user
    - So `russh-sftp` leaves (section 02.1 [02]) and the rename keeps a watcher from reading half a file
  - Mark: `default`, a write through `/dev/stdin` over a `russh` exec channel Unverified
- Row [09]: How S3 reaches a machine whose environment states `network` (`growth [new-4]`), corrected at `cfe6a82`
  - Options: The public address; the tailnet address through userspace `tailscaled` or `tailscale nc`
  - Pick:
    - Over the tailnet every machine and CI join, at `(host, 22)` under the policy's Tailscale SSH rules
      - `accept` for CI's tag and `check` for a person (decisions [576], [621], and [647])
    - Tailnet carries container subnets between machines (second round F5)
  - Mark: `owner`, decided, decisions [621] and [647]

### [04.4]-[S4_CAPACITY]

| [INDEX] | [QUESTION]                                             | [MARK]                                          |
| :-----: | :----------------------------------------------------- | :---------------------------------------------- |
|  [01]   | Which image a rented machine is created with           | `fact` for the name, `default`                  |
|  [02]   | Which user the engine logs in as                       | `default`, decision [186]                       |
|  [03]   | How a rented machine's host key is trusted             | `default`                                       |
|  [04]   | How an owned machine's host key is trusted             | `owner`: a field changes what a consumer writes |
|  [05]   | Where the provider lock file comes from                | `fact` for `hcl-rs`, `default`                  |
|  [06]   | How the root key reaches OpenTofu                      | `default`                                       |
|  [07]   | DigitalOcean's known names (decisions [184] and [552]) | `fact`                                          |
|  [08]   | What `plan` shows of a vendor change                   | `fact` for the messages, `default`              |

- Row [01]: Which image a rented machine is created with
  - Options: Debian 13; Ubuntu 26.04; a field
  - Pick: Debian 13, `debian-13-x64` at DigitalOcean (`research/machine-vendors-mechanism.md` section 05), with no field
    - Image the Mac's guest runs (decision [207]), whose install by the pinned script ran (`research/lima-alone.md` section 04)
- Row [02]: Which user the engine logs in as
  - Options: `root` on a rented machine; a user the baseline makes
  - Pick: `root` on a rented machine, as Kamal, Coolify, and Dokploy do (`research/docker-access.md` 08.2)
    - Owned machine's stated `user` with passwordless sudo, every root step on an exec channel through `sudo -n`
- Row [03]: How a rented machine's host key is trusted
  - Options: Generated by the engine and injected by cloud-init; learned on first contact
  - Pick: Generated by the engine as an Ed25519 key, written by cloud-init's `ssh_keys`, its public half kept in the store's record of the machine
    - So the first contact is checked
- Row [04]: How an owned machine's host key is trusted
  - Options: Learned on first contact and kept; a field of `ssh`
  - Pick: Learned at the first `apply`, kept in the store's record, and a changed key refused by name, since decision [186] gives `ssh` no other field
- Row [05]: Where the provider lock file comes from
  - Options: `tofu providers lock` at a release; written by the engine
  - Pick: Written by `providers` through `hcl-rs` from each provider's version and hashes pinned in its file (ARCH:153), with `TF_PLUGIN_CACHE_DIR` in the engine's folder
- Row [06]: How the root key reaches OpenTofu
  - Options: `pbkdf2` with a passphrase; `external` running the engine
  - Pick: `TF_ENCRYPTION` JSON naming `pbkdf2` over a passphrase derived from the root key
    - `external` needs the engine as a key program, and `pbkdf2` takes any text of 16 characters or more
- Row [07]: DigitalOcean's known names (decisions [184] and [552])
  - Options: Data of `digitalocean.rs`; read live
  - Pick: DigitalOcean's sizes and regions, read from `GET /v2/sizes` on 2026-11-25, as data of `crates/providers/src/digitalocean.rs`
    - Any other text held as written for DigitalOcean to refuse at planning
- Row [08]: What `plan` shows of a vendor change
  - Options: `planned_change` and `resource_drift` of `tofu plan -json`; a diff of its own
  - Pick: Each `planned_change` and `resource_drift` line of `tofu plan -json` as a row of the unit's plan, and `tofu apply` of the saved plan file at `apply`

### [04.5]-[S5_UNITS_AND_PLAN]

| [INDEX] | [QUESTION]               | [MARK]                        |
| :-----: | :----------------------- | :---------------------------- |
|  [01]   | What a unit holds        | `default`                     |
|  [02]   | Where a lock is held     | `fact`: ARCH:135              |
|  [03]   | What the history records | `fact` for the ids, `default` |
|  [04]   | How a failed unit stops  | `fact`: DESIGN:1116           |

- Row [01]: What a unit holds
  - Options: One per environment; account, machines, environment, apps
  - Pick: Four kinds in DESIGN:1114's order:
    - Backend unit (zones, `backup` bucket, secret-store configs), and one per machine (its vendor resource and baseline)
    - Environment (parts, proxy, routes, DNS records), and one per app (image and release)
- Row [02]: Where a lock is held
  - Options: Per unit; per environment
  - Pick: One lock object per unit (ARCH:135), taken in unit order and released at the unit's end
- Row [03]: What the history records
  - Options: A commit id; a tree id
  - Pick: The snapshot's tree id and `HEAD`'s commit per applied unit, since a dirty snapshot's commit differs per computer and its tree does not
- Row [04]: How a failed unit stops
  - Options: Its unit alone; the whole run
  - Pick: The run stops at that unit, later units unplanned, as DESIGN:1116 states, and the next plan reads what exists

### [04.6]-[S6_MACHINE_BASELINE]

- Row [01]: What a marked file is
  - Options: A comment line; a record file
  - Pick: None: each plan reads `docker version`, `id -nG`, `command -v git`, and each file's own bytes, the files' names marking what the engine owns
    - So no second copy of reality is kept (ARCH section 02.2)
  - Mark: Slice S6, 2026-11-25
- Row [02]: How root-owned files reach a machine, corrected at `cfe6a82`
  - Options: SFTP as root; SFTP to a temporary path and `sudo -n install` on exec; exec alone
  - Pick: Gap 04.3 [08]'s exec form, so the supervisor driver's runner is commands alone
  - Mark: `default`
- Row [03]: A machine already holding Docker or another release
  - Options: Install over it; refuse
  - Pick: The pinned script with `--version` over it, which sleeps 20 s before installing over a present `docker` (`research/lima-alone.md:57`)
    - Decision [203] leaves Docker's repository so a later upgrade raises it, which the next plan names
  - Mark: `fact` for the script, `default`
- Row [04]: Which binary `tend` runs on a machine
  - Options: The engine's Linux copy; a package
  - Pick: `/var/lib/zirbana/engine/<version>/zirbana`, decision [488]'s copy under system scope's folder of decision [205], copied over SFTP from the package of contradiction 01.1 [06]
  - Mark: `fact`: decisions [205], [488]
- Row [05]: How `tend` loads on a machine
  - Options: As on a Linux computer; system scope
  - Pick: System scope by `daemon-reload` and `enable --now zirbana.tend.timer` through `sudo -n` (decisions [251], [489]), at `Nice=1` and `IOSchedulingClass=idle` (decision [514])
  - Mark: `fact`
- Row [06]: Whether the supervisor driver runs over SSH unchanged
  - Options: A host runner taking a local process or an exec channel; a second driver
  - Pick: One driver over a runner of commands and files, this computer's processes and S3's exec channels
    - ARCH:94 names one driver for both hosts
  - Mark: `default`
- Row [07]: A rented machine's firewall
  - Options: None; ufw; the vendor's firewall resource
  - Pick: DigitalOcean's `digitalocean_firewall` through its provider, ports 22, 80, and 443 open
    - Port published on `0.0.0.0` passes ufw (`research/reachability.md` 03[15]), and decision [258] publishes on the private address
  - Mark: `default`
- Row [08]: What the baseline adds for the private network and names (`growth [new-4]`, `[new-5]`), refreshed at `cfe6a82`
  - Options: Nothing until a second machine; from the first machine
  - Pick: From the first machine:
    - `tailscaled` in kernel TUN mode from Tailscale's apt repository at the release the engine pins, held as Docker's is (second round F12)
    - Environment's tag, its `/24` drawn from `10.192.0.0/10` and recorded in the tailnet policy's `autoApprovers.routes` (decision [632])
    - `zirbana-network` unit ordered `Before=docker.service` (decision [633])
    - CoreDNS on each machine's `.1`, since DNS settings are fixed at create and a second machine would otherwise recreate every container
  - Mark: `default`, from `growth.md` 03.2 and 03.3
- Row [09]: Whether the Collector is part of the baseline (decision [583]), refreshed at `cfe6a82`
  - Options: A daemon of the baseline; a container the plan holds
  - Pick: A container on each machine the environment's plan holds beside its parts, under the baseline's Docker
    - It reads the host's root read-only, Docker's socket, and the host's `journalctl`
    - So S6 writes no unit for it and observation's O1 Collector slice owns its configuration
  - Mark: `default`

### [04.7]-[S7_SNAPSHOT]

| [INDEX] | [QUESTION]                                 | [MARK]                                                |
| :-----: | :----------------------------------------- | :---------------------------------------------------- |
|  [01]   | How `gix` enters under the bans (row [26]) | `owner`, settled                                      |
|  [02]   | Which features                             | `fact`                                                |
|  [03]   | How the pathspec applies (decision [354])  | `fact`                                                |
|  [04]   | How the ref is written                     | `fact`                                                |
|  [05]   | `git daemon`'s port and lifetime           | `fact`, decision [578]; where the port is kept `open` |
|  [06]   | Form of `SOURCE`                           | `fact`                                                |

- Row [01]: How `gix` enters under the bans (row [26])
  - Options: `skip` rows for `hashbrown` 0.14 and 0.16 and the `parking_lot` family; a `gix` release that drops them; `git` on a copied index
  - Pick: Five `skip` rows, which the owner accepted on 2026-11-25 until a `gix` release drops them: "its fine just give exceptions"
- Row [02]: Which features
  - Options: Defaults; the fewest
  - Pick: `status` and `sha1`, which bring `dirwalk`, `attributes` with `gix-filter` and `gix-pathspec`, `index`, and `blob-diff` (`build` 11)
- Row [03]: How the pathspec applies (decision [354])
  - Options: One `status().into_iter(patterns)`; the tree-to-index half whole, then the index-to-disk half under the pathspec
  - Pick: The split form, whose tree equalled `git add -A -- apps` from a copied index with `.git/index` unchanged
    - Where the combined form dropped a staged file outside the pathspec (`build` 12, 13)
- Row [04]: How the ref is written
  - Options: A commit and its ref apart; together
  - Pick: `commit_as` naming `refs/zirbana/snapshots/<tree>` for uncommitted work, writing both at once, and `reference` at `HEAD` for a clean tree (decision [358])
- Row [05]: `git daemon`'s port and lifetime
  - Options: A fixed port; a port drawn per command
  - Pick:
    - One loopback port per repository kept across commands, for `git daemon` and S3's remote forward alike (decision [578])
      - BuildKit finds its kept repository by the remote URL, port included (`buildkit@v0.35.1 source/git/source.go:178`)
      - `git daemon --inetd` per connection serving that repository alone
    - Where the port is kept is open
    - GitHub's `ubuntu-24.04` image holds `git-daemon` (section 02.3 [10])
- Row [06]: Form of `SOURCE`
  - Options: `git://` with `#ref`; with `?ref=` and `checksum=`
  - Pick: `git://127.0.0.1:<port>/<repository>?ref=refs/zirbana/snapshots/<tree>&checksum=<commit>`, a wrong checksum refused naming both commits (`build` 5, 15)

### [04.8]-[S8_BASES_AND_DOCKERFILE]

- Row [01]: Where a base's pin sits
  - Options: `catalog/src/bases/<base>.pin`; one file
  - Pick: One pin file per base beside its module, read by `include_str!` as `image` reads a member's (`crates/catalog/src/lib.rs:72`), naming GHCR first under decision [524]
  - Mark: `fact`: DESIGN:819, [524]
- Row [02]: Where the uv and .NET closures are read
  - Options: In a container of the base on the building daemon; on this computer
  - Pick: In a container of the base's pinned image on the daemon that builds
    - Over the snapshot fetched by Git, kept under the manifests' tree ids (DESIGN:852-853)
  - Mark: `fact`
- Row [03]: How the app's file of decision [344] enters a build
  - Options: A second build context; the snapshot tree; a heredoc `COPY`
  - Pick: A heredoc `COPY` in the generated Dockerfile, which needs no session and no second context
    - It keeps the snapshot's tree equal to `HEAD`'s in a clean checkout (DESIGN:836), and enters the rebuild hash with the Dockerfile
  - Mark: `default`
- Row [04]: What the Dockerfile's entry is, refreshed at `cfe6a82`
  - Options: A file of app code; an argument list
  - Pick: An argument list whose first word is a file of app code or a program of the image, written as the exec form of `ENTRYPOINT`
    - `once` process takes the same image with its own list
  - Mark: `default`
- Row [05]: Where the zero-code layer of decision [584] enters
  - Options: A stage of the generated Dockerfile; a mount at run time
  - Pick: A `COPY --from=<layer image by digest>` into the final stage of `node`, `python`, and `dotnet` with its variables
    - Left out where the lockfile names that language's SDK, and part of the rebuild hash through the Dockerfile
  - Mark: `default`; observation's O2 zero-code slice owns it after S8

### [04.9]-[S9_IMAGE_BUILD]

| [INDEX] | [QUESTION]                                                    | [MARK]                                   |
| :-----: | :------------------------------------------------------------ | :--------------------------------------- |
|  [01]   | Which route a build takes (open row [120], decision [394])    | `fact` for the routes, `default`         |
|  [02]   | Whether a first build needs a session                         | `fact`                                   |
|  [03]   | How the gRPC client reaches the daemon                        | `default`                                |
|  [04]   | Build whose `FROM` image the store lacks, over gRPC           | `fact` for `/build`, Unverified for gRPC |
|  [05]   | Where an image built on a machine is named (second list [01]) | `default`                                |
|  [06]   | What the rebuild label holds (DESIGN:930)                     | `default`                                |

- Row [01]: Which route a build takes (open row [120], decision [394])
  - Options: Quiet `/build` with `buildx` for the rest; `buildx` for all; `Control.Solve` over gRPC on the socket
  - Pick: `Control.Solve` for every build, with no session:
    - It served an inline Dockerfile, a Git snapshot by ref and checksum, a cache mount, and the `moby` exporter, giving the image the quiet route gave
      - Where quiet `/build` takes no inline Dockerfile beside a Git context and buildx v0.39.1 still dials `/grpc` (`build` 5, 7, 16 to 18)
- Row [02]: Whether a first build needs a session
  - Options: For secrets and registry credentials; never
  - Pick:
    - Never at phase [07]:
      - Secret in a build's `env` is refused (DESIGN:811)
      - Private registry's token is outside the first build (DESIGN:909)
      - Build secret was refused `no active sessions` over gRPC as over `/build`
    - Session enters with phase [08]'s registry cache
- Row [03]: How the gRPC client reaches the daemon
  - Options: `tonic`'s `Channel` with a connector; `hyper` at `http2` with `tonic`'s codegen alone
  - Pick:
    - `hyper` at `http2` over the stream the transport already opens, a `UnixStream` here and a `russh` channel on a machine, with `tonic` at `codegen`, which adds no `tower` or `axum`
    - `ListWorkers` answered over a `russh` channel (`ssh` 26)
- Row [04]: A build whose `FROM` image the store lacks, over gRPC
  - Options: Pull first by `create_image`; trust the solve
  - Pick: Pull first, as DESIGN:819 states for the quiet route, until a gRPC case runs it
- Row [05]: Where an image built on a machine is named (second list [01])
  - Options: Pushed to the tunnelled registry; its id in that daemon's store
  - Pick: Its id in the building daemon's store, `sha256:<manifest digest>` under the containerd store (DESIGN:949)
    - Created by that id as phase [06] S1 creates a member image
    - DESIGN:948 reworded to "a registry reference by digest, or an id in the daemon that built it"
- Row [06]: What the rebuild label holds (DESIGN:930)
  - Options: One label; 3
  - Pick: `zirbana.build` holding the SHA-256 of the tree ids of an app's paths, the Dockerfile, and the base pins, beside `org.opencontainers.image.revision` and `zirbana.tree`

### [04.10]-[S10_REGISTRY_TUNNEL]

- Row [01]: Which registry runs on the deploying computer
  - Options: `registry:3` in a container, as Kamal; a registry the engine serves
  - Pick:
    - `registry:3.1.2` by digest in the engine's Docker, published on loopback at a drawn port with a kept volume
    - Push gave `sha256:81eacb44…`, and a pull by that digest after every tag was removed gave that id, reached from the Mac through Lima's forward (`build` 19)
  - Mark: `fact` for the push and pull, `default`
- Row [02]: How a machine pulls it
  - Options: A tag; a digest
  - Pick: `127.0.0.1:<forwarded port>/<backend>/<app>@sha256:<digest>`, the port differing per connection while decision [214]'s hash, amended to the digest, stays one; no `insecure-registries` was set (`ssh` 27)
  - Mark: `fact`, `default` for the name
- Row [03]: Whether `tend` on a machine removes old release images (`behind/docker-api-150-newest.md` 4.5), corrected at `cfe6a82`
  - Options: Kamal keeps the newest 5, Coolify 2 unused per app, Dokku none, Dokploy prunes all nightly, Uncloud removes nothing
  - Pick: Each release image that no container runs and that no digest of `/var/lib/zirbana/keep.json` names
    - Apps unit writes that file on each machine at every release from the last 5 `released` records of its environment
    - So a revert builds nothing, and `tend` reads no store, since a machine holds neither the bucket's key nor the root key (second round F1)
    - Removed by `DELETE /images/{id}` without `force`, which answers 409 for a container's image and for an image mount (`build` 20 to 23)
      - Never by `POST /images/prune`, which deleted an image a stopped container mounted
  - Mark: `default`
- Row [04]: An owned machine whose `daemon.json` lists `insecure-registries`
  - Options: Write `daemon.json`; refuse
  - Pick: Refused at planning by name, the plan reading `/etc/docker/daemon.json` over S3, since decision [211] writes none (section 01.1 [13])
  - Mark: `default`

### [04.11]-[S11_PARTS_ON_A_MACHINE]

- Row [01]: What computes PostgreSQL's memory settings (contradiction 01.1 second list [03])
  - Options: An entrypoint of the member image reading its cgroup's limit; the planner from a fact a driver read
  - Pick: The planner, written as server arguments (decision [new-5]):
    - From the instance's memory limit, or else the machine's memory a driver read over S3 divided among its stateful instances
    - So the config hash records them and a resize plans a recreate, and resolving reads no machine (ARCH:80)
  - Mark: `default`
- Row [02]: How the engine reaches a part's port for a share
  - Options: A published loopback port and a local forward; a channel to the container address
  - Pick:
    - `direct-tcpip` channel to the container's address on its network from the machine's side, opened per share
      - Part on a machine publishes no loopback port to the deploying computer
    - With `network` stated, the container's subnet is routed on the tailnet (`growth [new-4]`)
      - Channel stays the one form, since the deploying computer joins no subnet route
  - Mark: `default`, a channel to a container address untried
- Row [03]: Which address a part another machine reaches is published on (`research/reachability.md` 07[10]), corrected at `cfe6a82`
  - Options: The tailnet address; `0.0.0.0`; none, over the subnet route
  - Pick: None, amending decision [258] (contradiction 01.1 [22]):
    - Container on another machine reaches it at its container address over the tailnet's subnet route
    - It passes the `DOCKER-USER` accept and the `RETURN` ahead of masquerade, as 2 Docker 29.10.1 machines did (`growth.md` 03.2)
    - It reaches it by `HOST` through CoreDNS
  - Mark: `fact` for the recipe, `default`, the route across a `dockerd` and host restart Unverified

### [04.12]-[S12_REVERSE_PROXY_AND_ROUTES]

- Row [01]: The reverse proxy's instance per machine, and its hosted form (open row [165]), corrected at `cfe6a82`
  - Options: On each machine a route lands on; on every machine with a public address
  - Pick:
    - One instance on every machine of the environment, each listing every replica by container address (decision [635]):
      - Active check at 2 s and 1 s, a passive check, and a 1 s dial timeout
      - Retry on 502 and 504 for idempotent methods, and a `Failover` from its location's replicas to all
    - Tunnel form of decision [636] is built in phase [10]
  - Mark: `owner`, decided, decision [635]
- Row [02]: Where Traefik's dynamic files sit and how each change is seen, refreshed at `cfe6a82`
  - Options: One file per route; one per app; a watched folder
  - Pick: One file per app in `/var/lib/zirbana/traefik/dynamic/`, a folder bind-mounted whole (section 02.3 [09])
    - Each written as `<app>.yml.tmp` and renamed to `<app>.yml` inside it
    - Traefik v3.8.0 skips the `.tmp` extension and reloaded the folder on the rename
  - Mark: `fact`, on Docker's own file system; a bind mount from an ext4 host Unverified
- Row [03]: Which network Traefik and an app share
  - Options: The project's bridge network; a network of its own
  - Pick: Environment's network of decision [633] on each machine, each process one service of every replica by container address (decision [635])
  - Mark: `owner`, decided, decisions [633] and [635]
- Row [04]: Whether a Cloudflare record is proxied, corrected at `cfe6a82`
  - Options: Proxied; DNS only
  - Pick (decision [636]):
    - DNS only for an environment whose machines share one region, an A and AAAA record per machine with a public address
    - Under `cloudflare.zone(name, { proxy: true })`, a Tunnel with a CNAME per hostname
  - Mark: `owner`, decided, decision [636]; the default of an environment spanning regions is the owner's
- Row [05]: What a route's record holds
  - Options: The machine's public IPv4 and IPv6; a stated address
  - Pick: An `A` and an `AAAA` record per machine with a public address from S4's outputs (decision [636])
    - For an owned machine, its `host` where it is an address and a `CNAME` to it where it is a name (second round F10)
  - Mark: `default`
- Row [06]: Which certificate a route holds, who renews it, and a machine behind NAT, corrected at `cfe6a82`
  - Options:
    - `tend` on the environment's first proxy machine renewing under the environment unit's lock
    - Traefik's own DNS-01 on each instance
    - Phase [08]'s scheduled run
  - Pick:
    - Engine orders each name once by DNS-01 through the zone's vendor (decision [636]):
      - Holds it in the store under the root key, and writes it to every proxy
      - 2 Traefik instances under HTTP-01 gave one certificate and one 403
      - Helper program runs the order in a one-off container, since no ACME crate passes the bans (section 02.2 [07])
    - Renewer is the owner's (`growth.md:204`, second round F3):
      - `tend` puts the DNS token and the bucket's write key on one machine
      - Traefik's DNS-01 puts the token on every proxy machine and caps an environment at 5 of them by Let's Encrypt's 5 orders per name set a week
      - Scheduled run leaves a company with no CI expiring at 64 days from 2027-02-10
    - Machine with no public address serves through the proxies that have one
    - Environment with no public machine is refused naming the zone's `proxy` (decision [636])
  - Mark: `owner`, the helper program unnamed and Unverified

### [04.13]-[S13_RELEASE]

- Row [01]: How replicas spread across the machines of `place` rows (open row [165]), refreshed at `cfe6a82`
  - Options: One per machine, as Kamal; spread evenly, as Uncloud; `replicas` copies on each
  - Pick, in phase [04]:
    - Decision [527] spreads a total over the machines `on` names, or every machine where it names none
    - `replicas` sits on `place` (decision [623])
    - Decision [630] places what no row constrains
  - Mark: `owner`, decided, decisions [527], [623], and [630]
- Row [02]: Whether a process publishes a host port under `'machine'` (open row [165])
  - Options: Never, behind the proxy alone; when it states one
  - Pick: Never (decision [528]):
    - Its machine's proxy reaches it over the environment's Docker network
    - Process on another machine answers at its container address over the tailnet's routed range
    - 2 holders of one host port on one machine, a proxy instance's 80 and 443 among them, are refused as `Duplicate`
  - Mark: `owner`, decided, decision [528]
- Row [03]: What gates the switch (contradiction 01.1 second list [06])
  - Options: Traefik's health check; the engine's helper of decision [47]
  - Pick: New replica added to every proxy and its check passing on each, or its container's start where it states no `ready` (decision [635])
    - Then the first machine watched 60 s for an exit, a restart, a failed `ready`, or a 5xx share above the old release's
    - Switched back on a failure
  - Mark: `owner`, decided, decision [635], the watch `default`
- Row [04]: How long the old release drains
  - Options: kamal-proxy's 30 s; the stop time of `keep.stop`
  - Pick: `keep.stop.within` of the process, 10 s where unstated, after the file write that drops it, then its stop
  - Mark: `default`
- Row [05]: How a secret reaches a container
  - Options: A variable; a file
  - Pick: A variable, as decision [351] states for every value, read in `docker inspect` by a person with that machine's root
    - Rotated secret changes the config hash, so a new release follows (DESIGN:965)
  - Mark: `fact`: decision [351]
- Row [06]: Whether a process with no port drains
  - Options: Start, gate, stop; overlap
  - Pick: Start, gate, then stop the old, as DESIGN:963 states, a worker's `stop` giving its work time to end
  - Mark: `fact`: DESIGN:963
- Row [07]: What a release records, refreshed at `cfe6a82`
  - Options: Nothing; a record per environment per apply
  - Pick: `releases/<environment>/<id>.json` of the store's bucket form, encrypted to the root key:
    - Revision, tree, document hash, each process's image, config hash, and placement
    - Each share's structure fingerprint before and after, each `once` status, and `released`, `failed`, or `reverted`
  - Mark: `default`
- Row [08]: When `once: 'release'` runs
  - Options: Never; before the switch
  - Pick: After the adding structure changes and before any process is replaced:
    - One copy on the machine decision [630] places it on, with the new variables, under the unit's lock
    - Release stops on a non-zero exit
  - Mark: `default`

### [04.14]-[S14_STRUCTURE]

| [INDEX] | [QUESTION]                       | [MARK]                  |
| :-----: | :------------------------------- | :---------------------- |
|  [01]   | How pgschema reaches a 19 server | `fact`, trial [11] open |

- Row [01]: How pgschema reaches a 19 server
  - Options: A release that accepts 19; a build from its tag with 19 added
  - Pick: A build from its tag with 19 added to its version map (DESIGN:403)
    - Both v2.0.0, a prerelease at `1b7eaf2`, and v1.15.0, the newest stable, map 14 to 18 alone (`pgplex/pgschema@1b7eaf2:internal/postgres/embedded.go:447-461`, section 02.3 [07])

### [04.15]-[S15_BACKUPS]

- Row [01]: pgBackRest's repository options
  - Options: Read from its reference
  - Pick:
    - `repo1-type=s3`, `repo1-s3-bucket`, `-endpoint`, `-region`, `-key`, `-key-secret`, and `repo1-s3-uri-style=path`, its default being `host`, an `http://` endpoint taking plain HTTP
    - Stanza, `check`, a full backup, `expire`, and `verify` ran on 19.0 against SeaweedFS 4.55 (`bucket` 40 to 42)
  - Mark: `fact`
- Row [02]: Which credential writes the `backup` bucket, corrected at `cfe6a82`
  - Options: The store's key; a key per environment; a key with no delete beside one that expires
  - Pick: 2 keys the backend unit makes with the bucket:
    - One the machines hold with no delete capability, B2's `b2_application_key` without `deleteFiles`
    - One the scheduled run holds for `pgbackrest expire`, each kept in the store (contradiction 01.1 second list [09])
  - Mark: `default`, pgBackRest with a key lacking `deleteFiles` Unverified
- Row [03]: What runs a base backup on its timer
  - Options: `docker exec` of the tool in the instance; a one-off container; the engine
  - Pick: A system timer per instance written by the supervisor driver (ARCH:113), running `docker exec <instance> pgbackrest --stanza=<instance> backup` and then `verify`, so the timer needs no engine on its path
  - Mark: `default`
- Row [04]: Cadence, retention, and encryption
  - Options: Daily full; weekly full with daily differential
  - Pick:
    - Daily full backup, WAL archived continuously by `archive_command`
    - Machines' configuration setting `expire-auto=n` and no retention (`pgbackrest@release/2.60.1:build/config.yaml:1195-1202`, second round F2)
      - `expire-auto` defaults to true for `backup`, and the machines' key cannot delete
    - `expire` with `repo1-retention-full=7` run only where the delete key is held
    - `repo1-cipher-type=aes-256-cbc` with a passphrase kept beside the root key
    - Further targets copied by the scheduled run, since `archive-push` fails while any repository fails
  - Mark: `fact` for `archive-push`, `default`
- Row [05]: Valkey's and SeaweedFS's paths (`behind/stores.md` P1, DESIGN:287), corrected at `cfe6a82`
  - Options: Each member's own tool; none
  - Pick:
    - `valkey-cli --rdb` daily from another container as a user `-@all +replconf +sync +ping` for each `kv()` server (decision [568])
    - Cache instance holding nothing
    - `weed filer.backup` as a resident second process of the SeaweedFS instance with `-doDeleteFiles` and `-initialSnapshot` on its first start
    - Decision [279]'s users got `NOPERM` for `sync`, and `filer.backup` never exits
  - Mark: `fact` for the tools, `default`
- Row [06]: A local `backup` with no vendor at step [04]
  - Options: A vendor bucket alone; the SeaweedFS member as a target
  - Pick: A vendor bucket alone, since a backup on the machine it protects protects nothing, and trial [10]'s case runs on a SeaweedFS stand-in
  - Mark: `default`

### [04.16]-[S16_ACTS]

| [INDEX] | [QUESTION]                                                 | [MARK]                     |
| :-----: | :--------------------------------------------------------- | :------------------------- |
|  [01]   | Which crate puts a terminal in raw mode                    | `default`, a feature added |
|  [02]   | What `logs` reads per kind of name, corrected at `cfe6a82` | `default`                  |
|  [03]   | What `connect` runs for a part                             | `default`                  |

- Row [01]: Which crate puts a terminal in raw mode
  - Options: `crossterm`; `rustix`'s `termios` of row [38]
  - Pick: `rustix` at `termios`, a feature of a ledger crate, and `request_pty` with `window_change` on `russh`'s channel
- Row [02]: What `logs` reads per kind of name, corrected at `cfe6a82`
  - Options: Docker's log API, the journal, a daemon's file; the environment's VictoriaLogs
  - Pick: VictoriaLogs over a forward for every name, every replica merged, with `--since` and `--follow` (`DESIGN.md` decision [591])
    - Docker's API, `journalctl -o cat`, or a daemon's file of decision [236] for the telemetry instance and the Collector alone
    - So S16 waits on observation's O1 stores for every other name
- Row [03]: What `connect` runs for a part
  - Options: Its image's own client in its container; a client on this computer
  - Pick: Its image's own client by an attached exec with a terminal (`psql`, `valkey-cli`, `weed shell`), so no client is needed on this computer (`research/parts.md` 05.6)

### [04.17]-[S17_MAJOR_UPGRADE]

| [INDEX] | [QUESTION]                                             | [OPTIONS]                                 | [MARK]  |
| :-----: | :----------------------------------------------------- | :---------------------------------------- | :------ |
|  [01]   | Which phase builds it (contradiction second list [04]) | Phase [07]; phase [10] by ARCH:600        | `owner` |
|  [02]   | How the old major's files reach the one-off container  | Second major in the image; an image mount | `fact`  |

Pick of each question:
- Row [01]:
  - Phase [10], since the catalog keeps no older major to upgrade from and the first upgrade is from 19
  - Phase [07] runs the trial of `behind/docker-api-144-149.md` C1 on the member image alone
- Row [02]: An image mount of the kept image by digest with `subpath`, from API 1.48, as `behind/docker-api-144-149.md` C1 ran

- One-off container mounts `usr/lib/postgresql/18` and `usr/share/postgresql/18` of the kept image by digest, each as `subpath` at that path
- Its command `initdb`s `19/docker`, then as `postgres` runs `pg_upgrade --swap --jobs <n>` with `-b` and `-B` the 2 `bin` folders
- Its `-d` is `/var/lib/postgresql/18/docker` and its `-D` `/var/lib/postgresql/19/docker`, both on the instance's volume at `/var/lib/postgresql`
- Image mount pulls nothing, so the kept image's `Change::Pull` belongs in the upgrade's prepared step
- In `postgres:19` with 2 image mounts of `postgres:18`, `pg_upgrade --swap --jobs 2` upgraded an 18.7 cluster in 3.4 s
- 18's `postgres --version` ran from the mount, and 19.0 read back all 1,000 rows of the upgraded table
- Unverified: that the mount runs on this repository's own PostgreSQL image, settled by `ldd` of the mounted 18 `postgres` under 29.10.0

## [05]-[TRIALS]

### [05.1]-[OWED]

Trials of `ARCHITECTURE.md` section 09 marked for step [04], each a case of `live-tests` that stays, run before the slice it names (ARCH:603, BRIEF decision [65]). No case of `live-tests` holds any of them at `HEAD`, and `image_builds_without_session.rs` holds the quiet route alone. A machine stand-in for this file was a `docker:29.10.0-dind` container with OpenSSH 10.3p1 and a user in group `docker`, reached over SSH on loopback, since Lima refuses a home under the scratch folder whose socket path passes 104 bytes:

| [INDEX] | [TRIAL] | [BEFORE] |
| :-----: | :------ | :------- |
|  [01]   | [04]    | S1       |
|  [02]   | [05]    | S4       |
|  [03]   | [06]    | S3, S10  |
|  [04]   | [10]    | S14, S15 |
|  [05]   | [11]    | S14      |
|  [06]   | [13]    | S9       |
|  [07]   | [14]    | S8       |
|  [08]   | [15]    | S9       |
|  [09]   | [21]    | S6       |
|  [10]   | [22]    | S12, S13 |
|  [11]   | [23]    | S7, S10  |
|  [12]   | [24]    | S9       |
|  [13]   | [26]    | S7       |
|  [14]   | [27]    | S7       |
|  [15]   | [28]    | S8       |
|  [16]   | [29]    | S8       |
|  [17]   | [31]    | S7       |
|  [18]   | [32]    | S9       |
|  [19]   | New     | S18      |
|  [20]   | New     | S20      |
|  [21]   | New     | S15      |
|  [22]   | New     | S3       |

- Row [01]: [04]
  - Ran for this file:
    - On SeaweedFS 4.55 by its pin with `rusty-s3` over `hyper`:
      - Twenty races of 2 `If-None-Match: *` writes each gave one 200 and one 412, a stale `If-Match` on `PUT` and `DELETE` 412, a listing by prefix 200 (`bucket` 30 to 35)
    - On R2 and B2 by `live-tests/tests/bucket_lock_refuses_a_second_holder.rs` on 2026-11-25
      - Where R2 gave one 200 and one 412 in each of twenty races and 412 to a stale `If-Match` on `PUT` and `DELETE`, and B2 answered 501 to every conditional write
  - Left: None for the lock; R2's options through Cloudflare's API (decision [558])
- Row [02]: [05]
  - Ran for this file: Not run
  - Left: Whole, with a DigitalOcean and a Cloudflare account
- Row [03]: [06]
  - Ran for this file: On the stand-in (`ssh` 22 to 30):
    - Host key checked and a wrong one refused, exec, and `bollard` over a socket channel pulling by digest and running a container
    - `ListWorkers` by gRPC over the channel, and a pull from this Mac's `registry:3` through a remote forward on port 0
  - Left: A pull that moves whole layers, a Lima guest or a rented machine with systemd, and the case in `live-tests`
- Row [04]: [10]
  - Ran for this file: Backup half: pgBackRest 2.60.1 in `postgres:19` against SeaweedFS 4.55, stanza, `check`, full backup, `expire`, `verify` (`bucket` 42)
  - Left: A restore to a point in time, the run on the member image, and the structure half
- Row [05]: [11]
  - Ran for this file: Not run: pgschema refuses 19 at `main` and v2.0.0 (gap 04.14 [01])
  - Left: Whole, on a build from its tag with 19 added
- Row [06]: [13]
  - Ran for this file:
    - Git snapshot served by `git daemon` and built 3 ways, quiet `/build` with `remote=`, buildx, and `Control.Solve` from Rust, with a cache mount
    - GRPC and quiet gave one image id (`build` 15 to 18)
  - Left: A pnpm workspace app, Docker 29.10.1, and a machine's daemon over S3
- Row [07]: [14]
  - Ran for this file: Not run
  - Left: Whole
- Row [08]: [15]
  - Ran for this file: 2 gRPC solves of one tree gave one id; buildx's id changed per build by its default provenance attestation (`build` 17, 18)
  - Left: The rebuild hash compared
- Row [09]: [21]
  - Ran for this file: Not run
  - Left: Whole, on a guest with systemd, then a rented machine
- Row [10]: [22]
  - Ran for this file: Not run
  - Left: Whole
- Row [11]: [23]
  - Ran for this file: Not run over a forward; `git daemon` reached from Colima's guest at `host.lima.internal` (`build` 15)
  - Left: A first and a second fetch over a `russh` remote forward on a large repository
- Row [12]: [24]
  - Ran for this file: Not run
  - Left: Peak memory per base on DigitalOcean's smallest size
- Row [13]: [26]
  - Ran for this file: A `gix` probe at `status` and `sha1` wrote the tree `git add -A -- apps` wrote from a copied index, `.git/index` unchanged (`build` 13)
  - Left: Line endings, a large-file path, a clean filter, symlinks, an executable bit, a submodule, and the case in `live-tests`
- Row [14]: [27]
  - Ran for this file: Not run
  - Left: Whole, with `gix`
- Row [15]: [28]
  - Ran for this file: Not run
  - Left: Whole
- Row [16]: [29]
  - Ran for this file: Not run
  - Left: Whole
- Row [17]: [31]
  - Ran for this file: Not run
  - Left: Whole
- Row [18]: [32]
  - Ran for this file: Not run
  - Left: Whole
- Row [19]: New
  - Ran for this file:
    - Not run
    - `growth.md` 05 owes it: 2 machines joined by kernel `tailscaled` with `--snat-subnet-routes=false`, a container reaching a peer's container over `tailscale0` after a `dockerd` and a host restart of each
  - Left: Whole, refreshed at `cfe6a82`
- Row [20]: New
  - Ran for this file: Not run; `growth.md` 05 owes it: `pg-trial.sh` with PgBouncer 1.26.1 in front, `PAUSE` holding writes and `NOLOGIN` with termination fencing direct connections
  - Left: Whole, refreshed at `cfe6a82`
- Row [21]: New
  - Ran for this file: Not run; owed: a stanza, a full backup, and `archive-push` on B2 with a key lacking `deleteFiles`
  - Left: Whole, refreshed at `cfe6a82`
- Row [22]: New
  - Ran for this file: Withdrawn by the second round's F5; an owned machine whose `host` is its tailnet name is reached over the tailnet, as trial [06] ran
  - Left: None

- Trial [07], `tailscaled` from CI, and trial [25], CI's registry cache, are step [05]'s, and phase [07] runs none of them
- S17's upgrade by image mount holds no row of section 09:
  - `build` 25 ran `pg_upgrade --link --jobs 2` in `postgres:19` with 18's files mounted from `postgres:18` over one volume in 7.5 s, 1000 rows read back on 19.0

### [05.2]-[PROBES_RUN_FOR_THIS_FILE]

Each ran on this Mac on 2026-11-24 under Colima with Docker Engine 29.5.2 at API 1.54 and BuildKit v0.30.0 on arm64, every object named `zirbana-trial-...` and removed by that name:
- Row [01]: `russh` 0.65.4 at `aws-lc-rs` against the stand-in, `bollard` 0.21.1 through the transport of `crates/drivers/src/docker.rs` with its stream replaced
  - Result (`ssh` 22 to 25, 31):
    - Connect and host key 0.084 s, key 0.022 s, `/_ping` 0.007 s, and a pull by digest 7.29 s
    - Then create, start, attached exec, wait, logs, and remove
- Row [02]: Remote forward on port 0, the stand-in's daemon pulling from `registry:3.1.2` on this Mac
  - Result: Port 43901 under `GatewayPorts no`, the pull through 2 forwarded channels, no `insecure-registries` set (`ssh` 27)
- Row [03]: `AllowStreamLocalForwarding no`
  - Result: The socket channel answered `ConnectFailed`, and `docker system dial-stdio` on exec served `/_ping` in 0.063 s (`ssh` 28)
- Row [04]: `sshd -T` with each distribution's own `sshd_config`
  - Result: Debian 13 and Ubuntu 26.04 allow TCP and socket forwarding with `GatewayPorts no`, and Alpine refuses TCP forwarding (`ssh` 29)
- Row [05]: `rusty-s3` over `hyper` against SeaweedFS 4.55 by its pin
  - Result: Section 05.1 [01], and SeaweedFS's IAM `CreateUser`, `ListUsers`, and `DeleteUser` signed by `signing::sign` 200, a changed signature 403 (`bucket` 36)
- Row [06]: `Control.Solve` from Rust over h2c on the daemon's socket with `bollard-buildkit-proto` 0.9.2 and `tonic` 0.14.9
  - Result:
    - 3.43 s, then 2.37 s
    - Wrong checksum refused in 1.24 s naming both commits, a secret mount refused `no active sessions`, and a definition with no metadata refused as nil (`build` 5, 6)
- Row [07]: `ImageSummary.Containers`, `DELETE /images/{name}`, and `POST /images/prune` with `dangling=false`, `label`, and `until`
  - Result:
    - `/v1.50` read -1 and `/v1.51` 1, an image mount counting nothing
    - Delete answered 409 for a container's image and an image mount's
    - Prune deleted the mounted image and kept the running one (`build` 20 to 23)
- Row [08]: `cargo deny check` of `hcl-rs` 0.20.0 in an exported copy of `HEAD`
  - Result: Advisories, bans, licenses, and sources pass

## [06]-[OTHER_PHASES]

### [06.1]-[WHAT_PHASE_07_NEEDS]

What each slice needs from work landed or in flight before it starts:

| [INDEX] | [FROM]                                                          | [SLICE]       |
| :-----: | :-------------------------------------------------------------- | :------------ |
|  [01]   | Phase [05], rebuild of the commands                             | S5, S16       |
|  [02]   | Phase [05], `tend` slice                                        | S6            |
|  [03]   | Phase [05], daemons rebuild                                     | S6            |
|  [04]   | Phase [05], Python definition                                   | S5            |
|  [05]   | Phase [06] S4                                                   | S1            |
|  [06]   | Phase [06] S3, S5, S6                                           | S11           |
|  [07]   | Phase [06] S7 to S9                                             | S5, S11       |
|  [08]   | Phase [06] S1                                                   | S11           |
|  [09]   | Phase [06] S10                                                  | S8            |
|  [10]   | Phase [04], owed                                                | S12           |
|  [11]   | Resolver                                                        | S12, S13      |
|  [12]   | Phase [04], growth slices [01] and [02], refreshed at `cfe6a82` | S12, S13, S19 |
|  [13]   | Observation O1, refreshed at `cfe6a82`                          | S6, S11, S16  |
|  [14]   | Phase [06] S1, still owed at `cfe6a82`                          | S11           |

What each source must give:
- Row [01]: The binary moved to `zirbana-cli` in `crates/cli` (open row [178]), so `logs` and `connect` enter that crate and no file moves under a slice
- Row [02]: The engine's own copy at `engine/<version>/zirbana` and the timer's install (decision [488])
  - Timer loaded by `enable --now` of the timer (decision [489], open row [176]), which S6 runs again under system scope over SSH
- Row [03]: Readiness on every start by `ExecStartPost=` and a program looked up along `PATH` (open rows [161], [176]), which a machine's daemon units take unchanged
- Row [04]: The engine starting a Python definition and reading its 2 files (`research/definition-run.md`), since every command of phase [07] starts from the definition
- Row [05]: The `store` crate with its file form, its record, its lock, and its error, which S1 gives a second form of one interface (ARCH:138)
- Row [06]: Each member's `machine` form as data, its create bodies, its volume, and its port, which S11 sends to a machine's Docker
- Row [07]: The share procedure's traits in `types`, `executor`'s lookup, and each member's share driver, which S11 reaches through S3's forwarded channel
- Row [08]: The member image published by its platform manifest digests to GHCR and Docker Hub, since a machine pulls it with no local build
  - Or the tunnelled registry of S10 carrying a local build
- Row [09]: Each app's file of decision [344], which S8 adds to the image (decision [350])
- Row [10]: The reverse proxy member and its instance per machine, and an option a form lacks (STANDARD:168), which S12 builds on
- Row [11]: Placement of decisions [527], [528], [630], and [635], which S12 and S13 test
- Row [12]: Derived placement, `on` as a constraint, `replicas` in `place`, and `HOST` names per form (decisions [623], [630], and [634])
- Row [13]: `json-file` and `OTEL_*` in each container's plan, the Collector's image and configuration, and the stores as one member (decision [579] to `[new-3]`, `[new-5]`)
- Row [14]: The member image published, whose pin `postgres.pin` still names the stock image (decision [512], open row [188])

### [06.2]-[WHAT_OTHER_PHASES_NEED]

| [INDEX] | [PHASE]                                        |
| :-----: | :--------------------------------------------- |
|  [01]   | [08] Delivery                                  |
|  [02]   | [09] Acts and MCP                              |
|  [03]   | [10] Breadth                                   |
|  [04]   | [11] Cluster                                   |
|  [05]   | [W3] Worker surfaces                           |
|  [06]   | [O2], [O3] Observation, refreshed at `cfe6a82` |
|  [07]   | Integrations, refreshed at `cfe6a82`           |

What each phase needs from phase [07]:
- Row [01]:
  - Bucket form and lock of S1, which a CI run applies under
  - S5's plan as data the workflow prints
  - S9's `Control.Solve` exporting `type=gha` in CI and a registry cache elsewhere (amending decision [358])
  - S13's release record and S15's backup targets, which `rollback`, `restore`, and the scheduled run read
  - S4's vendor prices
  - Read and write configs of the bootstrap unit, which replace trial [07], refreshed at `cfe6a82`
- Row [02]: S16's acts as the engine's own calls, which MCP tools wrap, and S3's forward that holds a sandbox on a machine (decision [257])
- Row [03]:
  - S17's upgrade procedure with its kept image, and the machine vendor modules of decision [552] beside DigitalOcean's in S4's form
  - `nginx` beside S12's Traefik, and each vendor form's honoring of `bucket`'s four fields (`research/phase-06-plan.md` section 04.8)
  - Tunnel edge form of decision [636] and `[new-13]`'s Neon and Upstash forms join it (`growth.md` 07)
- Row [04]: S3's connection and S6's baseline, which the K3s baseline replaces under `'cluster'`, and the derived registry (decision [620])
- Row [05]: Nothing: a worker process is a release of S13 like any process
- Row [06]: S8's Dockerfile for the zero-code layer, S12's routes for probes, S11's parts for their telemetry roles, and S3's forward for `connect telemetry` (`observation.md` 07)
- Row [07]: S12's routes and DNS records for `auth`, `hooks`, and `mail.<zone>` (decisions [597] and [625])
  - Declared route on such a host refused by S12's resolver rule
  - S6's daemon form for the relay

Suites that can be written ahead now, because every input is settled by a decision or a run:
- S7: `live-tests/tests/snapshot_equals_git.rs` from trial [26] and decision [354], every case of ARCH:645 against `git add -A -- <pathspec>` from a copied index
- S8: Dockerfile snapshots in `tests/src/bases.rs` for the Node example of DESIGN:877-895 and one app per base, from DESIGN section 09.1
- S4: Terraform JSON snapshots of `digitalocean.server` and `cloudflare.zone` in `tests/src/providers.rs`, from decisions [185] and [187] and the arguments `research/machine-vendors-mechanism.md` 02 and `research/environment.md` 05.3 list
- S6: snapshots of unit and timer bytes for a machine's `tend` under system scope, from decisions [251], [489], and [514], beside `tests/src/supervisor.rs`
- S1, S3, S9, and S10 wait on their ledger rows; S5 on phase [06]'s traits; S11 to S16 on S3

## [07]-[SLICES_TODAY]

Order of the twenty slices at `cfe6a82`, each with what it reads today beside section 03's reading. A draft row it reads is a proposal of its research file, and a slice resting on one starts its tests only once the directing session accepts it:

```mermaid
flowchart LR
    secrets["S2 Secret store"] --> store["S1 Store, bucket form"]
    secrets --> capacity["S4 Capacity"]
    store --> capacity
    ssh["S3 SSH reach"] --> baseline["S6 Machine baseline"]
    baseline --> tailnet["S18 Tailnet join"]
    capacity --> tailnet
    baseline --> names["S19 Names"]
    tailnet --> names
    capacity --> units["S5 Units and plan"]
    ssh --> units
    snapshot["S7 Snapshot"] --> build["S9 Image build"]
    bases["S8 Bases and Dockerfile"] --> build
    ssh --> build
    build --> registry["S10 Registry tunnel"]
    names --> parts["S11 Parts on a machine"]
    names --> proxy["S12 Proxy and routes"]
    parts --> structure["S14 Structure"]
    parts --> backup["S15 Backups"]
    registry --> release["S13 Release"]
    proxy --> release
    structure --> release
    parts --> acts["S16 logs, connect, exec"]
    backup --> moves["S20 Moves"]
    backup --> upgrade["S17 Major upgrade, phase 10"]
```

| [INDEX] | [SLICE]                 | [WAITS_ON]                                                                            |
| :-----: | :---------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | S2 Secret store         | Doppler project and token                                                             |
|  [02]   | S7 Snapshot             | Section 02.1 [06]; gap 04.7 [01] settled by the owner, 2026-11-25                     |
|  [03]   | S8 Bases and Dockerfile | Nothing                                                                               |
|  [04]   | S1 Store, bucket form   | Section 02.1 [04] for `age`, gap 04.1 [06] for B2                                     |
|  [05]   | S3 SSH reach            | `[graph] targets` of `deny.toml`                                                      |
|  [06]   | S4 Capacity             | S1, S2, phase [R] slices [01] and [04], a DigitalOcean and a Cloudflare account       |
|  [07]   | S6 Machine baseline     | S3, phase [05]'s copy and timer                                                       |
|  [08]   | S18 Tailnet join        | S6, S4's backend unit, trial 05.1 [19], phase [R] slice [01]                          |
|  [09]   | S5 Units and plan       | S3, S4, phase [06]'s traits, phase [R] slice [04]                                     |
|  [10]   | S19 Names               | S6, phase [04]'s `HOST` slice; S18 adds the peers' lines alone (second round F8)      |
|  [11]   | S9 Image build          | S7, S8, S3, the `anyhow` wrapper row of decision [595]                                |
|  [12]   | S10 Registry tunnel     | S3, S9                                                                                |
|  [13]   | S11 Parts on a machine  | S6, S19, phase [06] S1 to S9, observation's O1, phase [R] slice [04]                  |
|  [14]   | S12 Proxy and routes    | S4, S6, S19, phase [04]'s proxy member, section 02.1's ACME row, phase [R] slice [04] |
|  [15]   | S14 Structure           | Build of pgschema that accepts 19                                                     |
|  [16]   | S13 Release             | S10, S11, S12, S14                                                                    |
|  [17]   | S15 Backups             | S6, S11, trial 05.1 [21]                                                              |
|  [18]   | S16 Acts                | S3, S11, observation's O1 stores                                                      |
|  [19]   | S20 Moves               | S11, S15, trial 05.1 [20]                                                             |
|  [20]   | S17 Major upgrade       | Phase [10]                                                                            |

- Row [01]: S2 Secret store
  - Reads today: Decisions [191], [192], [335], [577], [622]; `integrations [new-11]`
  - Changed at cfe6a82:
    - Credential is pasted, made, or generated, each made key kept in OpenTofu state or the store's record
    - CI's Doppler token per environment waits for phase [08] (decision [646])
- Row [02]: S7 Snapshot
  - Reads today: Decisions [354], [358]; trial [26]
  - Changed at cfe6a82: None for the slice; the registry cache moves to phase [08]
- Row [03]: S8 Bases and Dockerfile
  - Reads today: Decisions [195], [198], [350]; decision [584]
  - Changed at cfe6a82: `entry` as an argument list (gap 04.8 [04]) and a slot for the zero-code layer (gap 04.8 [05])
- Row [04]: S1 Store, bucket form
  - Reads today: Decisions [162], [178], [188], [286], [366], [455]; ARCH 02.3
  - Changed at cfe6a82: One lock and one record of credentials per unit (gap 04.1 [10]), and `releases/<environment>/` beside the history
- Row [05]: S3 SSH reach
  - Reads today: Decisions [186], [395], [477], [576], [621]; ARCH 02.2
  - Changed at cfe6a82: Machines reached over the tailnet they and CI join, under its Tailscale SSH rules (decision [621], gap 04.3 [09])
- Row [06]: S4 Capacity
  - Reads today: Decisions [140], [148], [184] to [188], [192], [197], [552], [620], [621], [632]; `integrations [new-13]`
  - Changed at cfe6a82:
    - Vendor file holds its Terraform resources and the values it hands an app
    - Backend unit also writes the tailnet policy entries of decision [632] by `If-Match` and makes the auth key
    - DigitalOcean's plans (decision [552])
- Row [07]: S6 Machine baseline
  - Reads today: Decisions [203], [205], [211], [251], [488], [489], [514]; ARCH:105
  - Changed at cfe6a82: `zirbana-network` unit and kernel `tailscaled` (gap 04.6 [08]); CoreDNS and the Collector as containers the plan holds (gap 04.6 [09])
- Row [08]: S18 Tailnet join
  - Reads today: Decisions [190], [621], [632], [633]
  - Changed at cfe6a82: New:
    - Each machine's tag, its `/24` from `10.192.0.0/10` recorded in the policy's `autoApprovers.routes`
    - `--advertise-routes`, `--accept-routes`, `--snat-subnet-routes=false`
    - Policy's grants and Tailscale SSH rules written by `If-Match` with no `tailscale_acl`
    - Each Docker network's `trusted_host_interfaces`, MTU 1280, and the `Before=docker.service` unit's `DOCKER-USER` accept and masquerade chain
- Row [09]: S5 Units and plan
  - Reads today: Decisions [113], [620], DESIGN:1114-1117
  - Changed at cfe6a82:
    - Apps unit writes the release record
    - Units apply as backend, machines, environments, apps
    - Environments apply in list order at phase [08]
- Row [10]: S19 Names
  - Reads today: Decision [634]
  - Changed at cfe6a82: New: CoreDNS on each machine, zone `internal`:
    - Answering `<instance>.part.internal` with its address and `<process>.<app>.internal` with that machine's proxy
    - Every container created with that resolver, search `internal`, and `ndots:1`
- Row [11]: S9 Image build
  - Reads today: Decisions [358], [394], [482]; open row [120]
  - Changed at cfe6a82: Drafted as decision [new-3] of section 09
- Row [12]: S10 Registry tunnel
  - Reads today: Decision [41], DESIGN:949-952
  - Changed at cfe6a82: `tend` keeps each digest of `keep.json`, written from the last 5 `released` records (gap 04.10 [03])
- Row [13]: S11 Parts on a machine
  - Reads today: Decisions [258], [453], [559] to [561], [564], [566], [568], [569], [572], [581], [582], [623], [628], [633], [634]
  - Changed at cfe6a82 (gap 04.11 [03]):
    - Work schema in each database of decision [560], each queue in its home, and role bounds
    - One Valkey server per `kv()` request, and a stream's database on the PostgreSQL instance
    - `json-file`, and no published port across machines
- Row [14]: S12 Proxy and routes
  - Reads today: Decisions [176], [177], [374], [625], [627], [635], [636]; `integrations [new-14]`
  - Changed at cfe6a82:
    - Traefik on every machine over every replica, a `Failover` from its location's replicas to all
    - Certificates the engine orders by DNS-01, and an A and AAAA record per machine with a public address
    - Declared route on a derived host refused
- Row [15]: S14 Structure
  - Reads today: Decisions [317], [337], [339], [355]
  - Changed at cfe6a82: Adding changes at step 2 and removing ones a release later, and an app with no `structure` migrating through its `once: 'release'`
- Row [16]: S13 Release
  - Reads today: Decisions [47], [351], [635]
  - Changed at cfe6a82: Record, `once`, machine by machine with the first watched, every proxy's check before the drain (gaps 04.13 [03], [07], [08])
- Row [17]: S15 Backups
  - Reads today: Decisions [178], [356], [620]
  - Changed at cfe6a82: A list of targets, a key with no delete, encryption, `valkey-cli --rdb`, a resident `filer.backup` (gaps 04.15 [02], [04], [05])
- Row [18]: S16 Acts
  - Reads today: Decisions [236], [257], [591]
  - Changed at cfe6a82: `logs` reads VictoriaLogs but for the telemetry instance and the Collector (gap 04.16 [02])
- Row [19]: S20 Moves
  - Reads today: Decisions [575], [624]; `growth [new-13]`
  - Changed at cfe6a82: New: a move the plan derives from a changed machine or form:
    - PostgreSQL between machines by a physical standby and `PAUSE`, and Valkey by `FAILOVER`
    - `move` of an instance stating another method
    - Source retired until `zirbana delete`
- Row [20]: S17 Major upgrade
  - Reads today: DESIGN 06.6 "Upgrade", 06.7
  - Changed at cfe6a82: Refused without a tried restore since the last full, at phase [10]

Slices that run beside each other at `cfe6a82` with no shared file:
- S2, S7, and S8 start first, as section 03 states
- S1 waits on an `age` that passes (section 02.1), and S3 on `deny.toml`'s targets
- S4, S5, S11, S12, and S18 to S20 wait on the slices of phase [R] that write decisions [620] to [638] into `document`, `types`, `catalog`, and `resolver`
  - S2 takes its secrets from the backend's `forms` there
- S11 now waits on S19 too, since every container takes CoreDNS from its first create
- S12 waits on S19 for the replicas' addresses, and S19 follows S6 and needs no peer
  - So one machine waits on no tailnet
- Observation's O1 runs beside S1 to S8, and its O2 lands before S13, so the first app on a machine reports

Second reader given this refresh and its purpose alone returned twelve faults, each landed here: a machine prunes images from a `keep.json` the apps unit writes, since it holds no key of the store (gap 04.10 [03]); machines back up with `expire-auto=n` (gap 04.15 [04]); the certificate's renewer is the owner's (gap 04.12 [06]); credentials keep one record per unit, since Hetzner refused a correct quoted `If-Match` (gap 04.1 [10]); SSH reaches a machine at its stated or public address alone, the tailnet joining machines (gap 04.3 [09]); a machine-built image is pushed on for the other machines (decision [new-4]); memory is divided among a machine's stateful instances (decision [new-5]); S19 follows S6; the Collector leaves the baseline's list; a named `host` takes a `CNAME`; cloud-init installs `sudo` and a file write ends with `Channel::eof`; and `tailscaled` is pinned from Tailscale's repository. It ran `install -D -m 0640 -o root /dev/stdin` through a container's standard input on `ubuntu:26.04` and `debian:13`, exit 0 with mode 0640 and the bytes back.

## [08]-[UNVERIFIED]

- Unverified: which DigitalOcean sizes a new account can create past its 3 Droplets of decision [552], settled by `GET /v2/account` and `GET /v2/sizes` with the account's token
- Unverified: Traefik's reload on a rename inside a folder bind-mounted from a Linux host
  - Settled by the run of section 02.3 [09] on a stand-in with the folder on its disk
- Unverified: a gRPC build whose `FROM` image the store lacks, and a build over a `russh` channel to a machine's socket
  - Every route on Docker 29.10.1 with BuildKit v0.35.1
  - Settled by the case of S9 on a stand-in at that release
- Unverified: `Control.Session` serving a secret provider over the socket, settled by extending `build` 5's probe with the `X-Docker-Expose-Session-*` headers, needed at phase [08] alone
- Unverified: a remote-forward pull that moves whole layers, and its throughput
  - Settled by trial [23]'s case with an image the machine holds no layer of
- Unverified: `russh`'s keepalive against a dead peer, settled by stopping a stand-in's network while a connection holds
- Unverified: `russh-config` 0.65.3 in source, which no slice calls since a machine's address and user come from the document
- Unverified: a file written through `/dev/stdin` of `sudo -n install` on a `russh` exec channel, settled by one write of a unit file on the stand-in of section 05.1
- Unverified: whether a prune leaves a running container's image mount intact, settled by a prune during a running upgrade container
- Unverified: whether a `gix` release drops the second `hashbrown` and `parking_lot`, settled by `cargo deny check bans` at each release
- Unverified: a Docker network's subnet route across a `dockerd` and a host restart of each machine, settled by trial 05.1 [19]
- Unverified: `pgbackrest backup` under `expire-auto=n` against a key that cannot delete, settled by a stanza and 2 full backups on B2 with such a key
- Unverified: whether DigitalOcean's `debian-13-x64` image holds `sudo` before cloud-init installs it, settled by one machine and `command -v sudo`

## [09]-[DRAFTED_DECISIONS]

Rows in the form of `DESIGN.md` section 16, drafted at `cfe6a82` for the directing session, each naming what it replaces or amends; a row another research file already drafts (`growth [new-6]`, `[new-7]`) is cited, never drafted again here:

> | [new-1] | The store's bucket form takes one lock object per unit, `<backend>/<unit>/lock`, by `PUT` with `If-None-Match: *`, and keeps each unit's generated credentials in `<backend>/<unit>/credentials.age` under that unit's lock, read by later units by a plain `GET`, while decision [455]'s one record per backend stays the file form's; amends decision [455] and ARCH 02.3 | 2 runs holding 2 units' locks would both change one shared record, and a compare-and-swap on it by `If-Match` fails on Hetzner, which answered 412 to a correct quoted ETag in a third party's run (`research/behind/plan-07-vendors.md` row 8, 2026-11-25), where a record per unit needs no conditional write but the lock's; R2 holds the lock by `If-None-Match: *` and refuses a stale `If-Match` with 412, and B2 answers 501 to both (trial [04], 2026-11-25) |

> | [new-2] | The root key encrypts the bucket form alone and sits in the secret store as `ZIRBANA_ROOT_KEY`, and `local` holds no root key and no key file; amends DESIGN:1154 | Decision [366] writes the file form unencrypted at mode 0600, so a key file under home would encrypt nothing (contradiction 01.1 second table [07]) |

> | [new-3] | Each image build is one `Control.Solve` of BuildKit over gRPC on the building daemon's own socket, h2c with prior knowledge through the transport the Docker driver already holds, with the generated Dockerfile sent inline as a frontend input, its snapshot fetched by Git by ref and checksum, and the `moby` exporter, and no session at phase [07]; replaces the open half of decision [394] and ARCH:115, answering open row [120] | One solve from Rust built an inline Dockerfile over a Git snapshot with a cache mount and gave the image id the quiet route gave, refused a wrong checksum naming both commits, and answered over a `russh` channel, where the quiet `/build` takes no inline Dockerfile beside a Git context and buildx v0.39.1's docker driver still dials the deprecated `/grpc` (`research/behind/plan-07-build.md` rows 5 to 7 and 16 to 18, `plan-07-ssh.md` row 26, 2026-11-24) |

> | [new-4] | An app image a machine's own daemon built is created there by the id the solve's `containerimage.digest` and that daemon report, the manifest digest under the containerd image store and the config digest under a graph driver, and the same solve exports it to the tunnelled registry through that machine's remote forward, from which every other machine pulls it by digest; every other app image is a registry reference by digest; amends DESIGN:949 and decision [41] | Architecture-specific stages build on the target machine's daemon (DESIGN:927), whose store holds the image with no registry and names it by either digest per its store (DESIGN:950), and replicas on other machines (`research/growth.md` [new-6]) need it too (second round F6) |

> | [new-5] | PostgreSQL's memory settings are computed by the planner from the instance's memory limit where its plan sets one, else from the memory of its machine a driver read divided among the stateful instances the plan places there, written as server arguments the config hash covers, so a resize plans a recreate and resolving reads no machine; amends decision [63] and DESIGN:425 | ARCH:80 keeps resolving pure, an entrypoint reading its cgroup's limit would hide the settings from the hash, derived placement already reads each machine's memory (`research/growth.md` 03.1), and a machine holds 2 instances under staging and production or 2 backends beside the telemetry stores (second round F7) |

> | [new-6] | A rented machine's host key is an Ed25519 key the engine generates and cloud-init writes, its public half kept in the store's record of the machine; an owned machine's host key is learned at its first `apply`, kept there, and a changed key refused by name; each is compared by key data, never by `PublicKey` equality | `ssh_key::PublicKey` equality takes a `.pub` file's comment, so a key read from a file never equals the wire's (`research/behind/plan-07-ssh.md` row 6), and decision [186] gives `ssh` no field for a host key |

> | [new-7] | A rented machine runs Debian 13 and is reached as `root`, its firewall a resource of its vendor's provider opening 22, 80, and 443; an owned machine is reached as its stated `user`, which needs passwordless sudo, every root step and every file running through `sudo -n` on an exec channel; amends DESIGN:566 | Debian 13 is the image the Mac's guest runs (decision [207]), Kamal, Coolify, and Dokploy log in as `root` (`research/docker-access.md` 08.2), SFTP as a non-root user was refused `/etc` (`plan-07-ssh.md` row 14) and `russh-sftp` fails the bans beside `hcl-rs` (section 02.1 [02]), and a port published on `0.0.0.0` passes ufw (`research/reachability.md` 03[15]) |

> | [new-8] | `tailscaled` runs in kernel TUN mode on a machine alone, joining machines and their container subnets, and the deploying computer and CI join the tailnet and reach a machine by its Tailscale SSH rules (decision [621]); amends ARCH 02.2 row [05], removes row [03] of ARCH section 03, and replaces trial [07] | Machines advertise container subnets, which userspace mode cannot route (`research/growth.md` 03.2), shares and `connect` take SSH channels to a machine, and an owned machine reached only over a tailnet states that address as its `host` (decision [186]) |

> | [new-9] | Files reach a machine on an exec channel's standard input, written by `sudo -n install -D -m <mode> -o <owner> /dev/stdin <path>.tmp` with `Channel::eof` after its bytes and renamed into place by `sudo -n mv -f`, cloud-init of a rented machine installing `sudo`, for `root` and a sudo user alike, and `russh-sftp` does not enter; amends ledger row [23] of `STANDARD.md` and `ARCHITECTURE.md` section 02.2's one SSH client | `russh-sftp` 4.0.0 fails the bans beside `hcl-rs` or `hyper`'s `http2` on `hashbrown` 0.14.5 through `dashmap` 6.2.1, SFTP as a non-root user was refused `/etc` so a root file took an exec step anyway, and a rename keeps Traefik's watcher and systemd from reading half a file (`research/behind/plan-07-crates.md` rows 22 and 23, `research/behind/plan-07-ssh.md` row 14, 2026-11-25) |
