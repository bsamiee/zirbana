# [PHASE_08_PLAN]

Plan of phase [08] of `STANDARD.md` section 06, "Delivery", step [05] of `ARCHITECTURE.md` section 08, read on 2026-11-25 while phase [07] is built with slices S2, S3, S7, and S8 landed, before a line of phase [08] is written. It places beside it `research/phases-after-07.md` (`after`), which orders the phases after [07]. It holds each governing line a fact read or run today makes false or stale, the crates the phase first calls tried against `deny.toml`, the slices in build order with the type of phase [07] each reads named by its slice, the gaps each slice's tests meet, the trials owed with those run for this file, the open rows of `STANDARD.md` section 08 the phase answers, and drafted decisions. Specs, research, and code were read at `BASE` `a014a77` through `git show`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs` and a spec line is `FILE:line` at `BASE`. One reading agent took `growth.md`, `observation.md`, `integrations.md`, `work-model.md`, and `shape-whole.md` sections 02.4 to 05 for every line delivery reads; one read BuildKit `v0.35.1` and moby `docker-v29.10.1` in source for cache, push, session, and image save; one read GitHub's pages, images, and repositories on 2026-11-25. Crates were tried in an export of `BASE` with one probe member per candidate under cargo-deny 0.22.1 and the repository's `deny.toml`, and runs on this Mac used Docker Engine 29.5.2 at API 1.54 on arm64 with the containerd image store, Node 26.13.1, and maturin 1.16.0, each object named `zirbana-trial-research-plan-08-...` and removed by that name. It decides nothing: each pick is a proposal the directing session accepts or refuses.

## [01]-[CONTRADICTIONS]

### [01.1]-[SPECS]

Each governing line a fact read or run today makes false or stale, with replacement text:
- [01]: ARCH:602, STANDARD:178
  - Stale because: step [05] builds "Workflow file, drift run", where more belongs there
  - Placed there: release manifests, operations, rollback, restore, tried restores, previews, cost, and a runner daemon
  - Open rows [89], [116], [155], and [174] and ARCH:281 place this repository's own publish of its packages at phase [08]
  - Replacement: "Workflow file per code host, release manifests and operations, rollback and restore, tried restores, previews, drift, cost"
  - Replacement goes on: "and this repository's own publish of every package", with section 03's slices
- [02]: BRIEF decision [24], DESIGN:1130, SHAPE:882
  - Stale because: one file "plans on a pull request and applies on merge", where a job holds one `runs-on`
  - Merge group, preview, release, and maintenance differ in effect
  - Replacement: "One generated workflow file per code host, a job per environment and per kind of effect"
- [03]: SHAPE:884, ARCH:572 row [17]
  - Stale because: `.github/workflows/actions.lock` is generally available since 2026-10-28
  - File is written by the `gh actions-lock` extension (v0.5.1, 2026-11-19) under a "Require lockfile" policy
  - File pins each action's commit, `owner_id`, and `repo_id`, transitive ones included
  - SHAPE names no writer
  - Replacement: "`generate` writes `actions.lock` beside the workflow from the catalog's pin of each action's commit and ids"
  - Replacement goes on: "so no extension runs and a repository requiring a lockfile accepts the file" (gap 04.2 [03])
- [04]: DESIGN:1151-1153, ARCH 02.3 "The root key"
  - Stale because: decision [577] has a named plan read Doppler with `DOPPLER_TOKEN` alone
  - Root key sits among its secrets as `ZIRBANA_ROOT_KEY`, so CI's one credential is that token
  - Under `doppler.project()`, decision [577] reads the root key through the token
  - Replacement: "CI's credential is a repository secret the repository unit writes:"
  - Replacement goes on: "under `doppler.project()`, one Doppler token per environment's config, `DOPPLER_TOKEN_<ENVIRONMENT>`;"
  - Replacement ends: "under the self-hosted form, CI's own age key; every other credential is read from the secret store by name"
  - Gap 04.3 [01], decision [646]
- [05]: ARCH:630 trial [07], ARCH:96 row [05]
  - Stale because: decision [576] reaches every machine at `(host, 22)` over SSH with the store's key
  - Tailscale SSH refuses the socket forward Docker needs (`tailscale@v1.104.7 ssh/tailssh/fwdmonitor.go:64-90`)
  - Replacement: trial [07] becomes "A CI job joins the tailnet by workload identity and reaches a machine over it"
  - Trial is one command and one image-sized transfer, run before slice D1, since every machine and CI join the tailnet
  - Decisions [621] and [647], gap 04.1 [04]
- [06]: ARCH:648 trial [25], decisions [358], [394]
  - Stale because: `type=gha` cache export and import take `token` and `url_v2` attributes and no session
  - Source: `buildkit@v0.35.1 cache/remotecache/gha/gha.go:42-131`, `:136-141`
  - `type=registry` cache and a push resolve credentials from the session's `moby.filesync.v1.Auth` alone
  - Both fail on a basic-auth registry with `no active sessions` (`util/resolver/pool.go:204-206`, `authorizer.go:229-232`)
  - Replacement of trial [25]: "Builds in CI are fast with the code host's cache:"
  - Trial [25] goes on: "cold and warm `Control.Solve` per base with `type=gha`, `mode=max`"
  - Replacement of decision [394]'s "registry cache" half: "a registry cache and a push to a registry with credentials"
  - Decision [394] goes on: "take a session that serves `Auth`"
- [07]: CI cache export
  - Stale because: Moby registers the `gha` exporter and importer under the containerd image store alone
  - Graph driver store exports `inline` alone (`moby@docker-v29.10.1 daemon/internal/builder-next/controller.go:229-239`, `:515-521`)
  - Replacement: "… exports its cache to GitHub's cache service where the runner's daemon uses the containerd image store,"
  - Replacement goes on: "which `zirbana ci` reads from `/info` and refuses by name otherwise"
- [08]: STANDARD:219 open row [151]
  - Stale because: `actions/runner-images` maps `ubuntu-latest` to 26.04 since commit `e015a08e76` of 2026-11-24
  - GitHub's runners page still lists `ubuntu-latest` under 24.04
  - `ubuntu26/20261122.9` holds Docker 29.4.2 and Buildx 0.39.1
  - `ubuntu-24.04` and `ubuntu-24.04-arm` hold 28.0.4, which refuses API 1.53
  - Sources: `Ubuntu2604-Readme.md:71-74`, `Ubuntu2404-Arm64-Readme.md:70-73`
  - Replacement: "Hosted jobs name `ubuntu-26.04`, and `ubuntu-26.04-arm` where every machine is arm64, never `ubuntu-latest`,"
  - Replacement goes on: "whose image moves under a label"; open row [151] closes
- [09]: STANDARD section 03
  - Stale because: `serde-saphyr` 3.0.0-rc.1 is in use at `BASE` in `catalog` for `pnpm-lock.yaml` with no ledger row
  - Sources: `Cargo.toml:131`, `crates/catalog/src/bases/closure.rs:113`; phase [08] writes YAML with it
  - Replacement: row "YAML: `serde-saphyr` at its release candidate", section 02.1 [01]
- [10]: ARCH:640 trial [17], open row [89]
  - Stale because: Maturin 1.16.0 built the source distribution from `manifest-path = "../../../crates/cli/Cargo.toml"`
  - Archive holds `Cargo.toml`, `Cargo.lock`, ten crates, and every `include_str!` pin
  - Archive leaves out `rust-toolchain.toml` and `.cargo/config.toml`
  - `crates/cli/src/main.rs:3` and `crates/drivers/src/lib.rs:2` enable nightly feature gates (run 05.2 [05])
  - Replacement: gap 04.11 [02]: the trial's claim holds, and what an installer builds from that archive does not
- [11]: DESIGN decision [505]
  - Stale because: engines measure 6,836,064 bytes on `aarch64-apple-darwin` and 7,128,992 on `aarch64-unknown-linux-musl`
  - Engine on `x86_64-unknown-linux-musl` measures 9,313,392 bytes, 93% of crates.io's 10 MB, where [505] gives 2.2 and 2.9 MB
  - Of the macOS engine's 5.2 MiB of text, TLS takes about 0.9 MiB
  - `regex` under `tracing-subscriber`'s `env-filter` takes 195 KiB
  - Replacement: [505]'s reason gives the 3 sizes and the x64 musl engine's margin under crates.io's limit

Lines of research files that delivery reads, each made stale by a decision or a reading of the same day:
- [01]: Release watch
  - Stale because: `service.version` stays out of the promoted labels (`observation.md:394`, decision [580])
  - No series carries `service.version` as a matcher, and only a `current` rule takes `for` (`observation.md:406`)
  - Replacement: batch is watched by reading vmalert's `/api/v1/alerts` for alerts whose labels name the batch's new `service.instance.id`
  - `service.instance.id` is promoted (`observation.md:116`)
  - Bake is the longest `for` or `over` among the rules selecting the process
- [02]: 10 s sampled watch
  - Stale because: `observation.md:417-421` holds one evaluator, vmalert, in every environment
  - Replacement: watch reads vmalert's state every 10 s for 60 s and fails at a firing alert, so no second evaluator exists
- [03]: Restore across apps
  - Stale because: decision [569] already restores one database beside its instance
  - Decision [569] runs decision [562]'s reopening for each source
  - Decision [562] keeps outbox rows past the larger of both windows and reopens them by high-water
  - Numbers `[new-2]`, `[new-5]`, `[new-7]` the row amends are of `work-model.md`'s third round
  - Replacement: reconciliation after a restore reads "as decision [569] states"
- [04]: Tried restore's machine
  - Stale because: `growth [new-14]` keeps a tried restore inside the environment's jurisdiction on an expiring machine of its vendor
  - Where a vendor bills by the prepaid month, the tried restore runs on the machine with most room (`growth.md:274-277`)
  - Replacement: as `growth [new-14]` reads, a hosted runner serving only an environment with no stated jurisdiction
- [05]: Scheduled workflow, decision [587]
  - Stale because: GitHub disables a scheduled workflow after 60 days with no activity in a public repository alone
  - Source: `disable-and-enable-workflows`; a disabled workflow runs none of its jobs
  - `observation.md:472`'s drift job cannot enable the file it sits in
  - Replacement: "In a public repository the relay enables the workflow again by `PUT /repos/{owner}/{repo}/actions/workflows/{id}/enable`"
  - No job of the file enables it
- [06]: Generated workflow's job list
  - Stale because: decision [587] adds an outside probe as a scheduled job of the generated workflow on `ubuntu-slim` (`observation.md:472`)
  - Replacement: list gains `probe`, generated where an environment holds a route
- [07]: Moves between instances
  - Stale because: `after` 01 [08] and its `[new-2]` replace it with `move` on an instance, from `behind/answers.md` 02 [06]
  - Replacement: `after [new-2]`, which this file does not draft again
- [08]: Task as "one Job … under `'cluster'`"
  - Stale because: `growth [new-9]` turns no lifetime or restart value into a Job (`growth.md:206`, `:430`)
  - Replacement: settled at phase [11]: a task is a Pod with no controller, rerun by the engine
- [09]: `shape-whole.md:277`, `:297`, `:313`, `shape-whole [new-13]`
  - Stale because: PgBackRest rewrites its manifests in place, which R2's locks refuse
  - Versioned bucket under a governance lock held both on B2
  - Replacement: Versioned bucket under a governance lock
- [10]: `shape-whole.md:311` row [20]
  - Stale because: no derived rule of `observation.md:427-438` reads backup age or tried-restore age
  - Replacement: derived rule per stateful instance, `zirbana_backup_age_seconds` and `zirbana_restore_tried_age_seconds`
  - Rule fires above 26 hours at severity `page`, and slice D9's driver exports both (gap 04.9 [03])
- [11]: `growth [new-15]`
  - Stale because: `growth.md:442` adds a repository variable `ZIRBANA_STATE`
  - Decision [620] derives the state bucket from the backend's `forms`
  - Replacement: neither: the workflow names CI's credential secrets of decision [646], row [04] of the first list

### [01.2]-[CODE_AGAINST_SPECS]

What code at `BASE` holds against what phase [08] builds, each settled by its slice:
- `crates/cli/src/main.rs:52-85` holds `emit`, `plan`, `apply`, `session`, and `tend`, and no `generate`, `ci`, `rollback`, or `restore`: D1, D2, D7, D9
- `crates/providers/src/github.rs:18-46` holds `visibility` and `merge` of a repository and the provider's credential sets, and no environment, secret, variable, runner, or App: D3, D13
- `crates/document/src/environment.rs:57` holds `backup: Option<Bucket>` per environment, where backups name one vendor on the backend, and no `each` or `label`: D12 after phase [R]
- `crates/document/src/app.rs` holds `entry` as text and no `once` or `test`, which change before phase [07] S8 and S13 read them
- `crates/store/src/lib.rs:7-8` holds the file form alone, with no delivery record kind: phase [07] S1, then D4 and D5
- `crates/drivers/src/docker.rs` `built` sends the quiet `/build` alone, so no cache option reaches BuildKit: phase [07] S9, then D8

## [02]-[LEDGER]

### [02.1]-[ROWS]

Each crate phase [08] first calls, read at its newest release on 2026-11-25, tried in an export of `BASE` with one probe member, beside every version `Cargo.lock` holds:
- [01]: YAML of the workflow file
  - Crate: `serde-saphyr` at `deserialize`, `serialize`, and `comments`; newest 3.0.0-rc.1, in use
  - Deny: pass as the workspace row's features, one row added, `nohash-hasher`
  - As a member's own row it fails `workspace-duplicate`
- [02]: YAML, refused
  - Crate: `serde_yaml_ng`; newest 0.10.0
  - Deny: fails RUSTSEC-2024-0449, `unsafe-libyaml` unmaintained
- [03]: YAML, refused
  - Crate: `serde_yml`; newest 0.0.13
  - Deny: fails RUSTSEC-2025-0068, unsound, and RUSTSEC-2026-0333
- [04]: YAML, passing and unneeded
  - Crate: `serde_norway`, `yaml-rust2`, `saphyr`; newest 0.9.42, 0.13.2, 0.4.1
  - Deny: pass, each a second YAML crate beside row [01]
- [05]: GitHub App's JWT
  - Crate: `aws-lc-rs` at `aws-lc-sys` and `alloc`, `rustls-pki-types` at `alloc`, `base64` 0.22.1 at `alloc`
  - Newest: 1.19.0, 1.16.0, 0.22.1, each locked
  - Deny: pass, no row added: each is in the lockfile through `rustls`, `russh`, and `bollard`
- [06]: GitHub App's JWT, refused
  - Crate: `jsonwebtoken` at `aws_lc_rs`; newest 12.0.0
  - Deny: fails on `base64` 0.23.1 beside 0.22.1 and `untrusted` 0.7.1 through `aws-lc-rs`'s defaults
  - With `use_pem`, `num-bigint` 0.4 beside 0.5 too
- [07]: GitHub's API, refused
  - Crate: `octocrab` at `rustls`, `rustls-aws-lc-rs`, `default-client`; newest 0.54.9
  - Deny: fails on `chrono` and its advisory RUSTSEC-2026-0543, and `time` with `jwt-aws-lc-rs`
  - Deny fails too on `digest`, `sha2`, `hmac`, `block-buffer`, `crypto-common`, `getrandom` pairs; 37 to 47 crates
- [08]: Actions secrets' sealed box
  - Crate: `crypto_box` at `seal`; newest 0.10.0-pre.0
  - Deny: resolves no `curve25519-dalek`; unneeded, since GitHub's provider seals `plaintext_value` itself
  - Source: `terraform-provider-github` `resource_github_actions_environment_secret.go:101-157`

Members the phase calls, each read at that release:

| [INDEX] | [CRATE]            | [SOURCE]                                                                                     |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `serde-saphyr`     | `serde-saphyr-3.0.0-rc.1/src/ser/api.rs:21`, `src/wrappers.rs:11`, `:196`; run 05.2 [02]     |
|  [02]   | `aws-lc-rs`        | `aws-lc-rs-1.19.0/src/rsa/key.rs:205`, `:240`; run 05.2 [03]                                 |
|  [03]   | `rustls-pki-types` | `rustls-pki-types-1.16.0/src/pem.rs:21`, `:83`                                               |
|  [04]   | `bollard`          | `moby@docker-v29.10.1 daemon/containerd/image_exporter.go:36-206`, `:242-287`; run 05.2 [04] |
|  [05]   | `rusty-s3`         | Ledger row [24]                                                                              |

Members of each crate of that table:
- `serde-saphyr`: `to_string` over `serde` records, `Commented<T>` writing `<value> # <comment>` on a scalar of a block mapping, `FlowMap` for a one-line mapping
- `aws-lc-rs`: `RsaKeyPair::from_der` reading RFC 8017's `RSAPrivateKey`, the form of GitHub's `BEGIN RSA PRIVATE KEY`
  - `sign` with `RSA_PKCS1_SHA256` and `SystemRandom`
- `rustls-pki-types`: `PrivatePkcs1KeyDer::from_pem_slice` through `PemObject`
- `bollard`: `export_image` streaming `GET /images/{name}/get`, an OCI layout with `oci-layout` and `index.json`
  - `import_image` for `POST /images/load`
- `rusty-s3`: multipart actions presigned per part
  - Image archive streams into the backup bucket under rule [09] of section 02 of `STANDARD.md`

- GitHub's REST calls of the phase are `hyper` requests over `hyper-rustls` of ledger rows [35] and [39] with `serde_json`:
  - Calls are compare, issues, a pull request's comment, a run's state, a workflow enabled again, a runner's just-in-time configuration
  - Doppler's calls take the same form, since no client passes
- In a job, GitHub's job token serves every call of the job's repository
  - App's JWT signs only for the relay and for a person's computer (gap 04.3 [02])
- Repository environments, their secrets, variables, and settings go through OpenTofu's GitHub provider
  - Provider's newest is `v6.13.0` of 2026-07-08, so the engine writes no sealed box

### [02.2]-[PROGRAMS_AND_VENDORS]

Read on 2026-11-25 through `gh api repos/<repository>/releases` and each vendor's own pages:

| [INDEX] | [SUBJECT]                       | [BEARS_ON]        |
| :-----: | :------------------------------ | :---------------- |
|  [01]   | Actions the catalog pins        | D2                |
|  [02]   | Runner and images               | D1, D13           |
|  [03]   | Concurrency                     | D2, D5            |
|  [04]   | Anchors                         | D2                |
|  [05]   | Pricing                         | D11               |
|  [06]   | Cache service                   | D8                |
|  [07]   | Environments                    | D3                |
|  [08]   | OIDC                            | D3, trial [07]    |
|  [09]   | Doppler                         | D3                |
|  [10]   | Tailscale                       | Trial [07]        |
|  [11]   | Self-hosted runner registration | D13               |
|  [12]   | GitHub App manifest flow        | Integrations [I2] |
|  [13]   | GitHub's provider               | D3                |

Fact read for each subject of that table:
- Actions the catalog pins:
  - `actions/checkout` v7.0.1 (2026-07-20), `actions/setup-node` v7.1.0 (2026-10-08), `actions/github-script` v9.0.0 (2026-04-09)
  - `astral-sh/setup-uv` v10.4.0 (2026-11-20), `actions/setup-dotnet` v6.1.0 (2026-11-03)
- Runner and images:
  - `actions/runner` v2.338.2 (2026-10-26); `ubuntu-26.04` and `ubuntu-26.04-arm` images exist
  - `/run/docker.sock` is `root docker 0770` (`install-docker.sh:78` at `ubuntu26/20261122.9`)
- Concurrency:
  - `queue: max` keeps up to 100 pending runs and cancels new ones past that, refused beside `cancel-in-progress: true`
  - Runs are ordered by when each began waiting, "ordering is not guaranteed"
- Anchors: supported since 2025-09-18; the merge key `<<` is refused by `@actions/workflow-parser` 0.3.62
- Pricing:
  - Linux 2-core x64 $0.006 a minute, arm64 $0.005, $12 of compute a month on Free, self-hosted runners free
  - $0.002 charge announced 2025-12-16 was postponed that day and not announced again
- Cache service:
  - 10 GB per repository, an entry unused 7 days removed, the oldest by last access first past the limit, more bought at $0.07 per GB
  - `ACTIONS_RUNTIME_TOKEN` and `ACTIONS_RESULTS_URL` reach JavaScript and container actions alone
  - Source: `actions/runner` `NodeScriptActionHandler.cs:57-78`
- Environments:
  - On Free, environments, their secrets, and protection rules serve public repositories alone
  - Environment secrets of a private repository need Pro, Team, or Enterprise
- OIDC:
  - `sub` is `repo:<owner>/<repository>:environment:<name>` or `:ref:refs/heads/<branch>`
  - Repository made after 2026-07-15 takes `repo:<owner>@<owner-id>/<repository>@<repository-id>:…`
- Doppler:
  - OIDC by service account identities on Team and Enterprise alone, `POST /v3/auth/oidc`
  - Provider v1.23.2 (2026-11-17) holds `doppler_service_token` and `doppler_service_account_identity`
- Tailscale:
  - Workload identity federation generally available since 2026-02-19
  - `tailscale/github-action` v4.4.0 (2026-10-29) starts `sudo -E tailscaled --state=mem:` in kernel mode (`src/main.ts:751-771`)
- Self-hosted runner registration:
  - `generate-jitconfig` needs administration of the repository and serves one job
  - GitHub states a self-hosted runner "should almost never be used for public repositories"
- GitHub App manifest flow:
  - Form posted to `https://github.com/settings/apps/new`, then a redirect with `code`
  - `POST /app-manifests/{code}/conversions` within an hour returns `id`, `pem`, and `webhook_secret`
  - Person clicks Create in a browser
- GitHub's provider: `terraform-provider-github` v6.13.0 (2026-07-08)

Which vendor takes a GitHub OIDC token in place of a stored credential, for D3:
- AWS takes one through `configure-aws-credentials` v6.3.0, and Google Cloud through Workload Identity Federation and `google-github-actions/auth` v3
- 1Password takes one in public preview through `load-secrets-action` v5's Workload Identity, and `OP_INTEGRATION_KEY` stays a secret
- Docker Hub takes one for organization accounts alone, through `docker/login-action` 4.5.0 or later and `DOCKERHUB_OIDC_CONNECTIONID`
- Backblaze B2 takes one in Early Access through 2027-01-31, by request to its sales team, issuing S3-compatible credentials alone
- Cloudflare has no OIDC exchange for API tokens, and the `cloudflare/oidc-auth-action` a blog names answers 404
- Stripe's OIDC login is a private preview for AWS and Google Cloud alone, and Hetzner, Fly.io, Resend, and Postmark take no OIDC token
- `secrets: inherit` passes secrets to a reusable workflow only within one organization or enterprise
- `actions.lock` pins no reusable workflow called at `jobs.<id>.uses`, which a full SHA pins, and locks no container image
- Composite action cannot carry a lockfile of its own yet
- `github_actions_secret` keeps its value out of OpenTofu state through `value_encrypted`, sealed to the repository's public key

## [03]-[SLICES]

Slices in build order, each named `D<n>`, each type of phase [07] it reads named by its slice. Landed at `BASE` and read: S2's `drivers::secrets::downloaded` and `planner::secrets::unheld`, S3's `drivers::ssh::{Machine, connected, ran, written, forwarded}`, S7's `drivers::git::{Snapshot, snapshot, Served, served}`, and S8's `catalog::bases::{Base, Build, dockerfile, rebuild}` with `Closure`, `pnpm`, and `cargo`. Owed by phase [07] and read: S1's bucket form and lock, S4's `tofu` driver, S5's units and plan as data, S9's `Control.Solve` client, S10's registry tunnel, S13's release, and S15's backups.

```mermaid
flowchart LR
    ci["D1 zirbana ci"] --> workflow["D2 Workflow"]
    repo["D3 Repository unit"] --> workflow
    ci --> artifacts["D4 Artifacts"]
    artifacts --> operations["D5 Operations"]
    operations --> watch["D6 Tasks and watch"]
    operations --> rollback["D7 Rollback"]
    artifacts --> rollback
    ci --> cache["D8 Tests and cache"]
    restore["D9 Restore"] --> maintain["D10 Maintenance"]
    ci --> maintain
    ci --> cost["D11 Cost"]
    operations --> previews["D12 Previews"]
    workflow --> runner["D13 Runner daemon"]
    publish["D14 Own publish"]
```

| [INDEX] | [SLICE]               | [READS]                                         |
| :-----: | :-------------------- | :---------------------------------------------- |
|  [01]   | D1 `zirbana ci <job>` | [07] S2, S5, S3                                 |
|  [02]   | D2 Workflow           | D1, D3's environment names                      |
|  [03]   | D3 Repository unit    | [07] S4, S2                                     |
|  [04]   | D4 Artifacts          | [07] S1, S9, S10, S13                           |
|  [05]   | D5 Operations         | D4, [07] S1, S13                                |
|  [06]   | D6 Tasks and watch    | D5, observation O2                              |
|  [07]   | D7 Rollback           | D4, D5                                          |
|  [08]   | D8 Tests and cache    | D1, [07] S8, S9                                 |
|  [09]   | D9 Restore            | [07] S15, [W2] slices of decisions [562], [569] |
|  [10]   | D10 Maintenance       | D1, D9, [07] S4, S5                             |
|  [11]   | D11 Cost              | [07] S4                                         |
|  [12]   | D12 Previews          | D5, phase [R], [07] S11, S12                    |
|  [13]   | D13 Runner daemon     | D2, D3, [07] S6                                 |
|  [14]   | D14 Own publish       | Decisions [482], [483], [505] to [507], [557]   |

Files each slice of that table owns:

| [INDEX] | [SLICE]               | [OWNER]                                                                        |
| :-----: | :-------------------- | :----------------------------------------------------------------------------- |
|  [01]   | D1 `zirbana ci <job>` | `crates/cli/src/commands/ci.rs` (new), `crates/drivers/src/github.rs` (new)    |
|  [02]   | D2 Workflow           | `crates/codegen/src/workflow.rs` (new), `crates/catalog/src/actions.pin` (new) |
|  [03]   | D3 Repository unit    | `crates/providers/src/github.rs`, `doppler.rs`                                 |
|  [04]   | D4 Artifacts          | `crates/store/src/record.rs`, `crates/drivers/src/docker.rs`                   |
|  [05]   | D5 Operations         | `crates/planner/src/release.rs`, `crates/executor/src/lib.rs`                  |
|  [06]   | D6 Tasks and watch    | `crates/planner/src/release.rs`, `crates/drivers/src/docker.rs`                |
|  [07]   | D7 Rollback           | `crates/cli/src/commands/rollback.rs` (new)                                    |
|  [08]   | D8 Tests and cache    | `crates/drivers/src/docker.rs`, `crates/catalog/src/bases.rs`                  |
|  [09]   | D9 Restore            | `crates/drivers/src/postgres.rs`, `crates/cli/src/commands/restore.rs` (new)   |
|  [10]   | D10 Maintenance       | `crates/cli/src/commands/ci.rs`                                                |
|  [11]   | D11 Cost              | `crates/providers/src/digitalocean.rs`, `backblaze.rs`                         |
|  [12]   | D12 Previews          | `crates/resolver/src/environment.rs`                                           |
|  [13]   | D13 Runner daemon     | `crates/providers/src/github.rs`, `crates/planner/src/supervisor.rs`           |
|  [14]   | D14 Own publish       | `.github/workflows/release.yml` (new), `xtask`                                 |

What each slice of that table gives:
- D1 `zirbana ci <job>`: Event and job read from `GITHUB_EVENT_NAME`, `GITHUB_EVENT_PATH`, and `GITHUB_JOB`
  - One plan comment per pull request kept by its marker, and the stale check
- D2 Workflow: Workflow file by `generate`, each action a commit the catalog pins with its tag as a comment, through row [01] of section 02.1
- D3 Repository unit: Repository secrets of decision [646] and decision [189]'s settings, through GitHub's provider
  - Secrets are a Doppler token per environment or CI's age key
- D4 Artifacts: `artifacts/<tree>.json`, each image's OCI archive streamed to its environment's backup bucket, a later environment reading the first's
- D5 Operations: Manifest and operation records, the ancestor check by GitHub's compare, resume from receipts, a lock whose CI run ended taken over
- D6 Tasks and watch: `once` tasks with receipts, each batch watched through vmalert's alerts, the bake
- D7 Rollback: `zirbana rollback`, the pin, the dispatch job
- D8 Tests and cache: `test` of a source run in the build stage's container, `type=gha` cache attributes on `Control.Solve`
- D9 Restore: Both restore acts, a staged restore and its cutover record, decision [569]'s reopening, each member's recovery lines and its age metrics
- D10 Maintenance: Drift issue, tried restores where `growth [new-14]` places them, expiry
- D11 Cost: Committed and modeled cost from DigitalOcean's sizes and dated data
- D12 Previews: `each`, copies, their buckets and instances, the wildcard certificate
- D13 Runner daemon: `github.runner()` registered by a just-in-time configuration and kept as a daemon
- D14 Own publish: This repository's release: one version written and the platform build matrix
  - Registries npm, PyPI, NuGet, and crates.io in order, and the member image pushed and signed

| [INDEX] | [SLICE] | [TRIAL]                      | [WAITS_ON]               |
| :-----: | :------ | :--------------------------- | :----------------------- |
|  [01]   | D1      | None                         | [07] S5                  |
|  [02]   | D2      | Trial 05.1 [01]              | D1, D3                   |
|  [03]   | D3      | None                         | [07] S4                  |
|  [04]   | D4      | None beyond 05.2 [04]        | [07] S1, S9, S13         |
|  [05]   | D5      | Release lock takeover        | D4                       |
|  [06]   | D6      | Trial [22]                   | D5, observation O2       |
|  [07]   | D7      | None                         | D4, D5                   |
|  [08]   | D8      | Trials [25], [30]            | [07] S9                  |
|  [09]   | D9      | Restore trial                | [07] S15, [W2]           |
|  [10]   | D10     | Every event's job            | D9                       |
|  [11]   | D11     | None                         | [07] S4                  |
|  [12]   | D12     | Previews trial               | Phase [R], [07] S11, S12 |
|  [13]   | D13     | Runner daemon trial          | D2, [07] S6              |
|  [14]   | D14     | Trials [01], [17]; row [116] | Open rows [174], [177]   |

Tests of each slice of that table:
- D1: Rows in `tests/src/commands/ci.rs` over recorded event files of each event; a stale file refused by its exit status
- D2: Workflow snapshots per backend shape in `tests/fixtures`, each parsed by GitHub's `@actions/workflow-parser` under gate row [08]'s `pnpm` run, and a wrong `queue` refused
- D3: Terraform JSON snapshot of the repository unit in `tests/src/providers.rs`
- D4: `live-tests/tests/artifacts_restore_an_image.rs`: an image archived by id, removed, loaded, and created by id, as run 05.2 [04] ran
- D5: Rows of each receipt's resume in `tests/src/release.rs`; a release killed at each step and resumed on a stand-in
- D6: Rule fired on the second machine's batch, its batch and the first returned, on stand-ins
- D7: Rollback from archives on a stand-in holding no image
- D8: `live-tests/tests/build_cache_reaches_the_code_host.rs` in CI alone, and a refusal row for a graph driver store
- D9: Share restored to a time with a queue to another app
- D10: One drift issue opened, replaced, and closed by recorded answers
- D11: Cost line snapshots from a recorded `GET /v2/sizes`
- D12: Ten copies on one 4 GB stand-in, memory read
- D13: Registered runner's idle memory
- D14: Trial [01]'s case on the packed packages (open row [155]), trial [17]'s case, and one prerelease publish to each registry

Slices that run beside each other with no shared file:
- D1, D3, D11, and D14 start first: D1 and D11 once phase [07] S5 and S4 land, D3 with S4, and D14 with nothing of phase [07]
- D2 follows D1 and D3, D8 follows D1 and phase [07] S9, and D13 follows D2
- D4 to D7 follow phase [07] S13 in order, D6 waits on observation's O2 too
- D9 follows phase [07] S15 and the work schema's restore of decision [569], and D10 follows D9
- D12 follows D5 and phase [R], since `each` and `label` are its fields
- `after` 03 [03]'s S14 of people and grants rests on decision [622]: the repository's owners and collaborators, `access` narrowing an environment by `grant(team, role)`

Open rows of `STANDARD.md` section 08 that phase [08] answers, each placed:

| [INDEX] | [ROW] | [SLICE] |
| :-----: | :---: | :------ |
|  [01]   | [89]  | D14     |
|  [02]   | [116] | D14     |
|  [03]   | [151] | D1      |
|  [04]   | [155] | D14     |
|  [05]   | [174] | D14     |

Answer to each open row of that table:
- Row [89]: Trial [17]'s build of the source distribution ran (section 01.1 [10]); whether one is published is gap 04.11 [02]
- Row [116]: Musl host, Bun, a build with a runtime identifier, and a prerelease publish to each real registry
  - Each runs as a case of D14 before its first release, the registries' names claimed first (open row [177])
- Row [151]: Closed: hosted jobs name `ubuntu-26.04`, whose Docker 29.4.2 serves API 1.53, and no job installs Docker (section 01.1 [08])
- Row [155]: Change the row names is D14's first commit
  - `packages/javascript/zirbana` takes `bin`, `files`, the launcher, and `optionalDependencies`, packed in place of the stand-in
  - Projects of uv and dotnet change as the row states
- Row [174]: Member image's index of both platforms with its attestations, built on a native amd64 runner in D14's workflow
  - Owner pushes it once under decision [557], then a route is stopped mid-pull and Docker Hub's window read

## [04]-[GAPS]

Each behavior a slice's tests need that no decision states, with the pick this file proposes. Marks: `fact` (a named source or a run settles it), `default` (this product chooses), `owner` (only the owner holds it).

### [04.1]-[D1_CI]

| [INDEX] | [QUESTION]                                  | [OPTIONS]                                     | [MARK]                    |
| :-----: | :------------------------------------------ | :-------------------------------------------- | :------------------------ |
|  [01]   | How `zirbana ci` knows its event and job    | Arguments of each job; the runner's variables | `default`                 |
|  [02]   | Which token posts the plan and opens issues | Job's token; the App's                        | `default`                 |
|  [03]   | How one comment per pull request is kept    | New comment per push; one edited              | `default`                 |
|  [04]   | How a CI job reaches a machine              | Its public address; the tailnet               | Decisions [621] and [647] |

Pick for each question of that table:
- Pick [01]: `GITHUB_EVENT_NAME`, `GITHUB_EVENT_PATH`'s JSON, and `GITHUB_JOB`, so one step line serves every job
- Pick [02]: Job's token under the job's `permissions`, since it holds `pull-requests: write` and `issues: write` for its own repository and needs no stored key
- Pick [03]: One comment carrying a hidden marker of the environment set, found by listing the pull request's comments and edited in place
- Pick [04]: Tailnet, joined first by Tailscale's workload identity under CI's tag (trial [07] amended)
  - Then `(host, 22)` of decision [576] with the store's key under the Tailscale SSH rule `accept`

### [04.2]-[D2_WORKFLOW]

| [INDEX] | [QUESTION]                           | [OPTIONS]                                                      |
| :-----: | :----------------------------------- | :------------------------------------------------------------- |
|  [01]   | What writes the file                 | `serde-saphyr`'s serializer; JSON, a subset of YAML 1.2; genco |
|  [02]   | Anchors and aliases                  | Written; each job's steps whole                                |
|  [03]   | Where action commits are pinned      | Pin file of the catalog; `gh actions-lock`                     |
|  [04]   | Pending runs of one environment      | `queue: single`; `queue: max`                                  |
|  [05]   | How a test checks the generated file | By text alone; by GitHub's parser                              |

Pick and mark for each question of that table:
- Pick [01]: `serde-saphyr` of row [01] of section 02.1, whose `Commented` writes each tag beside its commit
  - GitHub's parser read both a YAML and a JSON form of the workflow file with no error (run 05.2 [01])
  - JSON holds no comment
  - Mark: `fact` for both, `default`
- Pick [02]: Each job's steps whole, since `serde` writes no alias and the file is never read by a person, where GitHub's parser accepted `&run` and `*run`
  - Mark: `fact`, `default`
- Pick [03]: `crates/catalog/src/actions.pin`, one JSON object per action holding its tag, commit, `owner_id`, and `repo_id`
  - `generate` writes each `uses:` and `actions.lock` from the file, and a release of this product raises them
  - Lockfile's exact form is read from `github/gh-actions-lock` v0.5.1 before D2's snapshot
  - Mark: `fact` for the lockfile, `default`
- Pick [04]: `queue: max`, which GitHub's schema holds with `single` as its default
  - Source: `@actions/workflow-parser` 0.3.62 `workflow-v1.0.min.json`, `concurrency-queue`
  - No merge's run is cancelled, and the operation's ancestor check holds the order
  - Mark: `fact`
- Pick [05]: Snapshots, each parsed by `@actions/workflow-parser` in `tests/fixtures` under gate row [08]'s `pnpm`
  - JSON imports of its `dist` need an import attribute Node 26 asks and a test runner's bundling supplies (run 05.2 [01])
  - Mark: `default`, a gate row added

### [04.3]-[D3_REPOSITORY_UNIT]

| [INDEX] | [QUESTION]                              | [OPTIONS]                                                        |
| :-----: | :-------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | What credential CI holds                | Doppler token per environment; OIDC to Doppler; an age key       |
|  [02]   | Whether phase [08] makes the GitHub App | At the first apply, `shape-whole [new-11]`; at the relay's slice |
|  [03]   | Where each environment's secret sits    | Repository secret per environment; a GitHub environment's secret |

Pick and mark for each question of that table:
- Pick [01]: Doppler service token per environment's config, made by `doppler_service_token` and written by `github_actions_secret`
  - Decision [577] reads every secret through that token
  - OIDC to Doppler needs a service account identity of its Team plan and stores nothing
  - Under the self-hosted form, CI holds its own age key of decision [622]
  - Mark: Directing session, 2026-11-25: one token per environment in a repository secret, on Doppler's free plan (decision [646])
- Pick [02]: At the relay's slice [I2], since every call of phase [08] in a job takes the job's token
  - Person's computer reads a token from the `GITHUB_TOKEN` of decision [192]'s first set
  - App's JWT signs by row [05] of section 02.1 where [I2] makes it
  - Mark: `default`
- Pick [03]: Repository secret `DOPPLER_TOKEN_<ENVIRONMENT>`, upper-cased by `heck`, each job passing its own as `DOPPLER_TOKEN`
  - Private repository on GitHub Free holds no environment or environment secret
  - Mark: `fact` for the plan, `default`

### [04.4]-[D4_ARTIFACTS]

| [INDEX] | [QUESTION]             | [OPTIONS]                     | [MARK]    |
| :-----: | :--------------------- | :---------------------------- | :-------- |
|  [01]   | What an archive is     | `docker save` by tag; by id   | `fact`    |
|  [02]   | Which daemon writes it | Building daemon; each machine | `default` |

Pick for each question of that table:
- Pick [01]: `GET /images/{id}/get` by id, an OCI layout with no name annotation, which `POST /images/load` loads as a dangling image created by that id (run 05.2 [04], `image_exporter.go:195-197`, `:250-259`)
- Pick [02]: Daemon that built it, streamed by `bollard` into a multipart upload of `rusty-s3`, part by part, so no archive is held whole (STANDARD section 02 rule [09])

### [04.5]-[D5_OPERATIONS]

| [INDEX] | [QUESTION]                       | [OPTIONS]                                       | [MARK]    |
| :-----: | :------------------------------- | :---------------------------------------------- | :-------- |
|  [01]   | What decides a run is superseded | `git merge-base` on the clone; GitHub's compare | `fact`    |
|  [02]   | Who reads a holder's run         | Job's token; the App                            | `default` |

Pick for each question of that table:
- Pick [01]: `GET /repos/{owner}/{repo}/compare/{released}...{revision}` answering `behind` or `identical`, of `diverged`, `ahead`, `behind`, and `identical`, since a hosted job's clone is shallow; `diverged` is refused by name
- Pick [02]: Job's token at `actions: read`, `GET /repos/{owner}/{repo}/actions/runs/{id}` with `status` `completed` taking the lock over

### [04.6]-[D6_TASKS_AND_WATCH]

| [INDEX] | [QUESTION]                 | [OPTIONS]                                         | [MARK]                    |
| :-----: | :------------------------- | :------------------------------------------------ | :------------------------ |
|  [01]   | What a batch's watch reads | Its own evaluation of each rule; vmalert's alerts | `default`                 |
|  [02]   | How long the bake is       | Longest `for`; longest `for` or `over`            | `fact` for the rule kinds |

Pick for each question of that table:
- Pick [01]: Vmalert's `/api/v1/alerts` every 10 s for 60 s, failing at an alert whose labels name a new `service.instance.id` of the batch (section 01.1 second list [01], [02])
- Pick [02]: Longest `for` of a `current` rule or `over` of a `count`, `ratio`, or `percentile` rule selecting the process, since only `current` takes `for` (`observation.md:406`)

### [04.7]-[D8_TESTS_AND_CACHE]

| [INDEX] | [QUESTION]                                    | [OPTIONS]                                         | [MARK]                          |
| :-----: | :-------------------------------------------- | :------------------------------------------------ | :------------------------------ |
|  [01]   | How the cache's token reaches `Control.Solve` | Exported by a JavaScript step; read by the engine | `fact`                          |
|  [02]   | Runner daemon with a graph driver store       | Inline cache; refuse                              | `fact`, `default`               |
|  [03]   | Registry cache and pushes of other code hosts | No session; a session serving `Auth`              | `fact` for the route, `default` |

Pick for each question of that table:
- Pick [01]: `ACTIONS_RUNTIME_TOKEN` and `ACTIONS_RESULTS_URL`, exported by the `github-script` step of the workflow file, passed as `token` and `url_v2` with `version=2`, `scope` the app's name, and `mode=max` (`gha.go:42-131`, `control.go:478-503`)
- Pick [02]: Refused by name from `/info`'s `driver-type`, since moby registers `gha` under the containerd store alone
- Pick [03]: `Control.Session` the engine serves with `moby.filesync.v1.Auth`, its id in `SolveRequest.Session`
  - Session comes at slice S13 in phase [10] (`after` 03 [06])
  - Phase [08] under GitHub pushes only to the tunnelled registry, which asks no credential

### [04.8]-[D9_RESTORE]

| [INDEX] | [QUESTION]                                | [OPTIONS]                                               | [MARK]    |
| :-----: | :---------------------------------------- | :------------------------------------------------------ | :-------- |
|  [01]   | Which slice restores one database         | Phase [08] D9; `work-model.md` slice [15] in phase [09] | `default` |
|  [02]   | What a restore across apps reconciles     | Decision [569]                                          | `fact`    |
|  [03]   | Which metrics a member's recovery exports | None; age gauges per stateful instance                  | `default` |

Pick for each question of that table:
- Pick [01]: D9, as `after` 01 [04] reads, since decision [569] is its rule and the act is delivery's
- Pick [02]: Decision [569]'s reopening (section 01.1 second list [03])
- Pick [03]: `zirbana_backup_age_seconds` and `zirbana_restore_tried_age_seconds`, exported by the driver to the environment's metrics store at each backup and tried restore, read by a derived rule

### [04.9]-[D11_COST]

| [INDEX] | [QUESTION]                         | [OPTIONS]                                   | [MARK]    |
| :-----: | :--------------------------------- | :------------------------------------------ | :-------- |
|  [01]   | Where a machine's price comes from | Hetzner's pricing API; DigitalOcean's sizes | `default` |
|  [02]   | CI's price                         | Stated data; read                           | `fact`    |

Pick for each question of that table:
- Pick [01]: `price_monthly` of DigitalOcean's `GET /v2/sizes` with the plan's own token, since decision [552] removed Hetzner, `shape-whole.md:569` naming Hetzner
- Pick [02]: Dated data of the `github` module, since GitHub publishes no price API
  - Prices are $0.006 a minute on x64 and $0.005 on arm64 less $12 once per account, a runner daemon's minutes free

### [04.10]-[D13_RUNNER]

| [INDEX] | [QUESTION]               | [OPTIONS]                                        | [MARK]                            |
| :-----: | :----------------------- | :----------------------------------------------- | :-------------------------------- |
|  [01]   | How the runner registers | Registration token; a just-in-time configuration | `fact` for both routes, `default` |

Pick for each question of that table:
- Pick [01]: Once, by a registration token the repository unit reads with GitHub's credential of decision [192]
  - Command is `config.sh --unattended --replace --labels zirbana-<environment>`, then a daemon of decision [30]
  - Just-in-time configuration serves one job and needs a repository administrator's credential on the machine at each restart
  - Refused in a public repository

### [04.11]-[D14_OWN_PUBLISH]

| [INDEX] | [QUESTION]                                        | [OPTIONS]                                                        |
| :-----: | :------------------------------------------------ | :--------------------------------------------------------------- |
|  [01]   | Who writes this repository's release workflow     | By hand; generated by the engine                                 |
|  [02]   | Whether `zirbana` publishes a source distribution | None; one holding `rust-toolchain.toml` and `.cargo/config.toml` |
|  [03]   | Where the platform builds run                     | One Mac; a matrix of hosted runners                              |

Pick and mark for each question of that table:
- Pick [01]: By hand, the one YAML file of this repository
  - Engine's own generator serves a consumer's backend, and this repository's release publishes packages, which no backend declares
  - Mark: Directing session, 2026-11-25
- Pick [02]: None: the engine is a static binary per platform (ARCH:276-278)
  - Archive maturin writes builds only on the dated nightly it leaves out
  - Installer on another platform meets a failed build in place of PyPI's "no matching distribution"
  - Trial [17]'s case holds that maturin writes it
  - Mark: `default`
- Pick [03]: Matrix of hosted runners per target, the musl builds with zig as ledger row [39] states
  - Build of macOS arm64 on a macOS runner, and the member image's amd64 half on a native amd64 runner (open row [174])
  - Mark: `default`

Package managers as D14 meets them:
- NuGet extracts a zip entry of mode 0644 as 0744, owner-execute alone, so the engine in `Zirbana` starts for the user who restored it
- `pnpm add <tgz>` writes an absolute `file:` path into `package.json`, where npm writes a relative one
- `pnpm` takes a registry document with no `time` field and no `integrity` and refuses neither
- `pnpm` resolves `optionalDependencies` from the registry on each install not frozen, excluding one no registry holds as `could not be resolved`

## [05]-[TRIALS]

### [05.1]-[OWED]

Trials of `ARCHITECTURE.md` section 09 and of delivery the phase owes, each a case of `live-tests` that stays where it runs on this computer:

| [INDEX] | [TRIAL]               | [BEFORE] |
| :-----: | :-------------------- | :------- |
|  [01]   | Every event's job     | D2       |
|  [02]   | Release lock takeover | D5       |
|  [03]   | [07], amended         | D1       |
|  [04]   | [25], amended         | D8       |
|  [05]   | [30]                  | D8       |
|  [06]   | [17]                  | D14      |
|  [07]   | [01] rest, row [116]  | D14      |
|  [08]   | [22]                  | D6       |

Standing of each trial of that table:
- Trial Every event's job: every event's job on a throwaway repository, the dispatch included
  - File's schema ran here (05.2 [01]), and GitHub's server-side reading did not
- Trial Release lock takeover: cancelled release job's lock taken over by the next; not run
- Trial [07], amended: owed before slice D1 as decision [647] states (section 01.1 [05]); not run
- Trial [25], amended: cold and warm builds per base with `type=gha` on a hosted runner; not run, since no cache service answers off GitHub
- Trial [30]: held outside the repository on 2026-11-24 with a `mode=max` registry cache; owes the CI half over `type=gha`
- Trial [17]: ran for this file (05.2 [05]): the archive is written, its build not run
- Trial [01] rest, row [116]: musl host, Bun, a runtime identifier build, and a prerelease publish to each registry; not run
- Trial [22]: phase [07]'s, read again here with a rule fired on a second machine

### [05.2]-[RUN_FOR_THIS_FILE]

- Run [01]: The workflow file, a commit in place of each `<sha>`, and its JSON form
  - Both went through `parseWorkflow` and `convertWorkflowTemplate` of `@actions/workflow-parser` 0.3.62
  - Result: both parsed with no error into seven jobs, anchors, `queue: max`, and the `runs-on` expression included
  - `queue: forever` was refused "Unexpected value"
  - Package's JSON imports needed `with { type: "json" }` under Node 26.13.1
- Run [02]: `serde` record written by `serde-saphyr` 3.0.0-rc.1 at `serialize` and `comments`
  - Result: `- uses: actions/checkout@<commit> # v7.0.1` and `concurrency: {group: zirbana-production, queue: max}`
  - Same parser read both with no error
- Run [03]: JWT over an RSA key of `openssl genrsa -traditional`, signed by `aws-lc-rs` 1.19.0 from `PrivatePkcs1KeyDer::from_pem_slice`
  - Result: `openssl dgst -sha256 -verify` answered `Verified OK`
- Run [04]: image built `FROM scratch`, saved by tag and by id, removed, loaded, and created by id
  - Result: archive of `oci-layout`, `index.json`, `manifest.json`, and blobs
  - Image loaded by tag at the same id, and by id as a dangling image a container was created from
- Run [05]: `maturin sdist` of `packages/python/zirbana` in an export of `BASE`
  - Result: 131 entries: the workspace manifest and lock, ten crates, the pins, and the Python package
  - Archive holds no `rust-toolchain.toml` or `.cargo/config.toml`
- Run [06]: `cargo deny check` of each probe of section 02.1
  - Result: as section 02.1 states

## [06]-[OTHER_PHASES]

What phase [08] needs from work landed or owed before it, and what it gives later:
- From [07] S1: bucket form, its lock, and records, waiting on an `age` that passes the bans (ledger row [25])
  - Every delivery record is encrypted to the root key
- From [07] S5: plan as data `zirbana ci check` posts, its units, and `executor`'s order
- From [07] S9, S13: `Control.Solve` with its options open to D8, and the release D5 records
- From [07] S15: PgBackRest's generations, which D9 restores
- From phase [R]: `each`, `label`, the backend's `backup` vendor, `entry` as a list, `once`, and `test`, each before the slice that reads it
- From observation O2: vmalert in every environment and the derived rules, which D6 reads
- From integrations [I2]: relay and the App, which dispatch a rollback in a bake and enable a disabled workflow
- To [09]: `zirbana ci`, `rollback`, and `restore` as acts an MCP tool wraps
- To [10]: S13 for Forgejo and GitLab with the session of gap 04.7 [03], and hosted forms' restores
- To [11]: release under `'cluster'` as a rolling update, and tasks as Pods with no controller (section 01.1 second list [08])

## [07]-[UNVERIFIED]

- Unverified: GitHub's server reading the generated file as `@actions/workflow-parser` does, settled by trial 05.1 [01]
- Unverified: a `type=gha` export from `Control.Solve` with only `url_v2`, settled by one job running the probe of `research/behind/plan-07-build.md` row 5 with the cache attributes
- Unverified: the error a bearer registry answers to an anonymous push with no session, settled by one `Control.Solve` with `push=true` to a private GHCR repository
- Unverified: a build of `zirbana`'s source distribution, settled by `uv build` of the archive under a stable default toolchain
- Unverified: why a one-file restore with a local `Zirbana` takes 8.7 to 22.7 s beside nuget.org, settled by one restore with NuGet audit off
- Unverified: whether a hosted runner's daemon uses the containerd image store, settled by `docker info --format '{{.DriverStatus}}'` in one job
- Unverified: the runner user's access to `/run/docker.sock` with no `sudo` on `ubuntu-26.04`, settled by `id; docker info` in one job
- Unverified: the form of `actions.lock`, settled by `gh actions-lock` v0.5.1 on a generated workflow before D2's snapshot
- Unverified: an OIDC token refused to a fork's pull request, inferred from its read-only permissions, settled by one such job calling `getIDToken`
- Unverified: the runner's idle memory, ten preview copies on one machine, and a lock taken over from a cancelled run
  - Each is settled by its trial of section 05.1

## [08]-[DRAFTED_DECISIONS]

Rows [new-1] to [new-11] became decisions [644] to [654] of `DESIGN.md` section 16 on 2026-11-25.
