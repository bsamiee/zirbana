BASE: `a51ae49`

**Verdict: retain the crate architecture; rebuild the organization within it.** The main problems are inconsistent ownership of files, misplaced fixtures, oversized modules, and different naming for equivalent operations.

## 1. Repository inventory

Reviewed 424 tracked paths. Brace groups expand to individual files. Every entry is **keep** unless identified for change in the findings below.

### Rust crates

Each of these crates also contains its own `Cargo.toml`.

```text
crates/
  catalog/                         # Members, forms, build bases
    src/
      lib.rs
      bases.rs
      bases/{closure.rs,recipe.rs}
      bases/{dotnet,files,node,python,rust}.pin
      cache.rs
      cache/valkey.rs
      object_storage.rs
      object_storage/seaweedfs.rs
      relational_database.rs
      relational_database/postgres.rs
      stream.rs
      stream/valkey.rs
      valkey.rs
      postgres.{Dockerfile,extensions,pin}
      {rustfs,seaweedfs,traefik,valkey}.pin

  document/                        # Consumer declaration
    src/{lib,account,app,document,environment,local}.rs

  types/                           # Shared vocabulary and decoding
    src/{lib,identity,keep,measure,refusal,tagged}.rs

  providers/                       # Vendor-specific declarations
    src/{lib,backblaze,cloudflare,digitalocean,doppler,github,tailscale}.rs

  resolver/                        # Pure resolution
    src/{lib,environment,local,parts,processes,rules,secrets}.rs

  planner/                         # Pure reconciliation
    src/
      {lib,access,deadline,docker,guest,machine,plan,probe}.rs
      {secrets,session,share,supervisor,tend}.rs
      probe.pin
      supervisor/{launchd,systemd}.rs

  executor/                        # Ordered execution
    src/lib.rs

  drivers/                         # System interactions
    src/
      {lib,docker,fetch,git,machine,postgres,procedure}.rs
      {seaweedfs,secrets,ssh,supervisor,tend,valkey}.rs
      docker/{deadline,guest,install,probe,removal,solve}.rs
      docker/lima.pin

  store/                           # Persistence
    src/{lib,bucket,file,record}.rs

  cli/                             # Engine entry points
    src/{main,commands,resources}.rs
    src/commands/{apply,emit,plan,session,tend}.rs
    src/resources/cargo.rs
    tests/{emit,plan,session,tend}.rs

  codegen/                         # Language generators
    src/
      {lib,csharp,description,python,refusal,rust,schema,typescript}.rs
      description/read.rs
      python/{builders,resources,types}.rs
      typescript/{builders,resources}.rs
    tests/builders.rs

  worker/                          # Independent application library
    src/{lib,decisions,memory,postgres}.rs
    src/postgres.sql
    tests/{main,decisions,memory,messages}.rs
    tests/decisions.proptest-regressions
    tests/messages/
      {cancel-by-shutdown,cancel-by-timeout,completed,diverged,failed,
       open-bare,open-full,open-postgres,retry-after-a-delay,
       retry-with-no-delay,send-bare,send-full,shutdown-asked,
       shutdown,work}.json
```

### Language packages

```text
packages/
  javascript/zirbana/
    package.json
    tsconfig.json
    src/{definition,engine,kernel}.ts
    src/generated/zirbana.ts
    src/generated/zirbana/
      {backblaze,cloudflare,digitalocean,doppler,github,tailscale}.ts

  python/zirbana/
    pyproject.toml
    python/zirbana/{__init__,_kernel,definition}.py
    python/zirbana/py.typed
    python/zirbana/_generated/
      {__init__,backblaze,cloudflare,digitalocean,doppler,github,tailscale}.py
    tests/test_fixtures.py

xtask/
  Cargo.toml
  src/{lib,main}.rs
  tests/check.rs
```

### Tests and fixtures

```text
tests/
  Cargo.toml
  src/
    {lib,access,apps,bases,bucket,catalog,deadline,docker,document,
     environments,executor,guest,local,machine,members,metrics,parts,
     placement,plan,probe,resolver,resources,secrets,session,shares,
     spellings,store,streams,supervisor,tend,users,vendors}.rs
    snapshots/metrics.snap
  fixtures/
    # Each case contains backend.py, backend.ts, document.json:
    {app,bare,container-full,environment-bare,environment-fleet,
     environment-owned,environment-production,keep,local-bare,
     local-full,local,needs-bare,needs-full,portfolio,queue-retention,
     sources,spellings-full,stream-bare,stream-full,vendors-bare,
     vendors-full,daemon-{user,system}-{bare,full-linux,full-mac}}/
    {app,portfolio}/{resources.py,resources.ts,Zirbana.g.cs,backend/mod.rs}
    portfolio/{server.py,server.ts}
    daemon-{user,system}-{bare,full-mac}/launchd.plist
    daemon-{user,system}-{bare,full-linux}/{systemd.env,systemd.service}
    bases-{dotnet,files-node,files,node-stated,node,python,rust-stated,rust}.Dockerfile
    resources-process.{g.cs,py,rs,ts}
    resources-secret.{g.cs,py,ts}
    resources-reserved.py
    store-{full,lock,unstarted}.json
    tsconfig.json
```

```text
live-tests/
  Cargo.toml
  tests/
    {live,here,support}.rs
    here/{answered,unmanaged}.rs
    apply_brings_docker_to_local.rs
    baseline_converges.rs
    bases_build_an_app.rs
    bucket_lock_refuses_a_second_holder.rs
    database_share_holds_its_grants.rs
    docker_answers_at_the_named_version.rs
    docker_installs_on_linux.rs
    engine_binary_arrives.rs
    guest_starts_under_its_home.rs
    image_builds_over_grpc.rs
    image_builds_without_session.rs
    launchd_keeps_a_job.rs
    lima_alone_runs_docker.rs
    local_runs_unchanged.rs
    member_image_reaches_one_digest.rs
    parts_start_under_up.rs
    plan_reads_the_secret_store.rs
    plan_sees_a_hand_change.rs
    postgres_image_holds_its_extensions.rs
    postgres_store_keeps_its_work.rs
    ready_holds_until_the_probe_passes.rs
    session_outlives_its_caller.rs
    shares_of_valkey_and_seaweedfs.rs
    snapshot_equals_git.rs
    ssh_reaches_docker_on_a_machine.rs
    store_locks_a_unit.rs
    supervisor_carries_out_a_plan.rs
    systemd_keeps_a_unit.rs
    tend_sweeps_this_computer.rs
    traffic_renews_a_deadline.rs

    bases_build_an_app/
      dotnet/
        Directory.Build.props
        apps/api/{Api.csproj,Program.cs}
        libs/Other/Other.csproj
        libs/Shared/{Shared.csproj,Word.cs}
      files/{apps/docs/public/index.html,notes.txt}
      node/
        {package.json,pnpm-lock.yaml,pnpm-workspace.yaml}
        apps/portfolio/{package.json,build.js}
        packages/ui/{package.json,index.js}
        packages/unrelated/package.json
      python/services/
        {.python-version,pyproject.toml,uv.lock}
        apps/ingest/{pyproject.toml,src/ingest/__init__.py}
        packages/lib/{pyproject.toml,src/lib/__init__.py}
        packages/other/pyproject.toml
      rust/
        {Cargo.toml,Cargo.lock}
        apps/tiler/{Cargo.toml,src/main.rs}
        crates/{geo,other}/{Cargo.toml,src/lib.rs}

    engine_binary_arrives/
      linux.Dockerfile
      npm/registry.mjs
      nuget/{Engine.cs,EngineTests.cs,Trial.Tests.csproj,Zirbana.csproj,
             Zirbana.props,global.json,nuget.config,zirbana-trial-backend.cs}
      uv/pyproject.toml
    systemd_keeps_a_unit/{apt,dnf}.Dockerfile
```

## 2. Architectural findings

### F1 — Fault: the regression file is dead

`crates/worker/tests/decisions.proptest-regressions` can be deleted.

`.cargo/config.toml:10` disables persistence. Proptest 1.12.0's `config.rs:141–142` confirms this; its default path would also differ following introduction of `tests/main.rs`. The regression itself is already covered explicitly at `worker/tests/decisions.rs:21`.

### F2 — Structure: separate test implementation from materials

Move these complete directories:

| Current | Destination |
|---|---|
| `live-tests/tests/bases_build_an_app/` | `live-tests/fixtures/bases/` |
| `live-tests/tests/engine_binary_arrives/` | `live-tests/fixtures/distribution/` |
| `live-tests/tests/systemd_keeps_a_unit/` | `live-tests/fixtures/systemd/` |

Update the readers at their respective test files' lines 111, 193 and 430, plus `.gitignore:12–13` and `tombi.toml:2`.

The existing location incorrectly counts three specimen Rust files as test implementation through `tests/src/metrics.rs:359–373`.

Also reorganize `tests/fixtures`:

- Definition cases → `definitions/<case>/`.
- `bases-*.Dockerfile` → `bases/<case>.Dockerfile`.
- Resource goldens → `resources/<case>/{resources.ts,resources.py,Zirbana.g.cs,backend/mod.rs}`, as applicable.
- Store goldens → `store/{full,lock,unstarted}.json`.

Update CLI fixture discovery (`emit.rs:70–79`), Python discovery (`test_fixtures.py:15–18,178`), Rust fixture references, and supervisor fixture globs. Otherwise the CLI mistakes every newly introduced fixture directory for a backend definition.

### F3 — Structure: catalog assets and registration

`catalog/src/lib.rs:203–255` separates member assets from their owners.

- Move `postgres.{Dockerfile,extensions,pin}` beside `relational_database/postgres.rs`.
- Move `seaweedfs.pin` and `rustfs.pin` into `object_storage/`.
- Move `traefik.pin` into `reverse_proxy/`.
- Keep shared `valkey.pin` beside `valkey.rs`.

Update `include_str!` readers in catalog, `tests/src/{parts,spellings}.rs`, and `live-tests/tests/postgres_image_holds_its_extensions.rs`.

Additionally, `Built` has a PostgreSQL-specific Dockerfile default (`lib.rs:187`). Change `Pin::Built` to hold the decoded `Built` metadata and its member's Dockerfile separately. Update `planner::docker::image`, `tests/src/catalog.rs` and `member_image_reaches_one_digest.rs`.

This removes a PostgreSQL assumption that would otherwise affect every future built member.

### F4 — Structure: complete actual module ownership

| Current owner | Change |
|---|---|
| `catalog/lib.rs:26–336` | Extract `interface.rs`, `image.rs`, `machine.rs`; keep crate-root exports. |
| `catalog/bases/{closure,recipe}.rs` | Give Node, Python, Rust, .NET and files their existing base-specific code in their respective modules. Retain common closure and recipe assembly. |
| `document/local.rs:53–261` | Move shared containers and daemons into `workload.rs`. |
| `document/account.rs:34–46,101–108` | Move capacity and member selection beside their environment machine and instance owners. |
| `document/app.rs` | Extract `app/source.rs` and `app/request.rs`. |
| `types/refusal.rs:314–329` | Move `Os` and `Supervisor` into `host.rs`. |
| `resolver/lib.rs:25–75` | Move resource/keep declarations into renamed `rules.rs` → `resources.rs`; member selection into `parts.rs`; `runs` into `processes.rs`. |

Preserve public crate-root exports throughout.

### F5 — Structure: mirror planning and driving

The same concerns should be discoverable through equivalent paths.

| Concern | Recommended placement |
|---|---|
| Docker access | `planner/docker/access.rs`, `drivers/docker/access.rs` |
| Guest, deadline, probe | Corresponding `docker/` modules in both crates |
| Docker builds | `drivers/docker/build.rs`, absorbing `solve.rs` and `docker.rs:400–417` |
| Session removal | `drivers/docker/session.rs` |
| Share reconciliation | `planner/share/{postgres,valkey,seaweedfs}.rs`, matching `drivers/share/` |
| Supervisor | `supervisor/{launchd,systemd,probe,file}.rs` where applicable |
| Engine-owned paths | `planner/paths.rs`, from `supervisor.rs:78–99,303–322` |

Rename driver `procedure.rs` → `share.rs`; move its `Plan` enum to the planner. In each share planner, use `planned`, `Observed`, and `Step` instead of unrelated names for equivalent roles.

Do not introduce a common implementation trait: the member protocols genuinely differ.

### F6 — Reduction: duplicated operations

- `planner/plan.rs:51–59` and `supervisor.rs:277–284`: one action selector over loaded status, file differences and whether loading is requested. Preserve manual jobs and absent supervisors.
- `store/record.rs:226–234` and `planner/share.rs:117–125`: one length-framed hashing function. Move `structure_hash` to the planner as `template_hash`; its fixture-template inputs remain distinct from applied SQL.
- `drivers/tend.rs:145–187`: move `current` and `copied` to `supervisor/file.rs`; they serve installation independently of tending.
- `drivers/docker/solve.rs:101` and `docker.rs:410`: share the build timeout and exporter configuration.

### F7 — Structure: CLI and code generation

- Extract `cli/error.rs` from `main.rs:108–332`.
- Extract `cli/host.rs` from `main.rs:92–106` and host operations in `commands/plan.rs:40–44,117–151`. Session and tend should not depend on the plan command for runtime access.
- Rename the tend entry point to `run`, matching other commands.
- Move codegen's app records (`lib.rs:20–56`) into `app.rs`.
- Align `csharp/resources.rs` and `rust/resources.rs` with Python and TypeScript.
- Extract `typescript/types.rs` from `typescript/builders.rs:64–167`, matching Python's existing concern.
- Separate builder assembly (`description/read.rs:13–272`) from whole-description validation.

### F8 — Structure: oversized tests

Move `codegen/tests/builders.rs` into `tests/src/builders/`, grouping tests by capability: modules, forms, references, fields, maps, documentation and refusals. Remove its separate test target and now-unused codegen dev-dependencies.

Split `tests/src/resources.rs` into its four language sections. Split CLI `emit.rs` by failure and resource-generation cases, preserving its integration target.

Move the shared live-test target to `tests/live/main.rs` with its modules. Keep independent targets and their nextest identities. Adjust affected relative pin includes.

### F9 — Structure: worker and xtask

- Separate worker wire messages from `decisions.rs`; split PostgreSQL sender and mover operations.
- Move `postgres.sql` to `postgres/schema.sql`, retaining one canonical SQL file.
- Move worker message goldens to `tests/fixtures/messages/`.
- Split worker memory tests by sending, leases, completion and shutdown.
- Move xtask implementation into `commands.rs`, retaining root exports; rename `tests/check.rs` to `tests/commands.rs`.

## 3. What must stay

- **Executor:** its small size does not invalidate its distinct execution boundary.
- Category module roots and language folders: legitimate namespaces that will grow.
- Catalog pins, Dockerfiles and SQL: independent, purposeful release inputs, not junk.
- `py.typed`, language manifests, lockfiles and goldens: required consumer or verification assets.
- Separate worker tests: preserve stable-Rust compilation.
- Separate file and bucket stores, and separate Docker and supervisor probes: their mechanisms differ.

The precedents are recorded in `docs/research/rust-architecture.md:83–159`, including Cargo, uv, Zed, Materialize, Vector, nixpacks and UniFFI.

## 4. Landing order and decisions

1. Fixture topology and test targets.
2. Catalog and document ownership.
3. Planner/driver symmetry and duplicate reductions.
4. CLI, codegen and worker organization.

**Exact specification amendments:**

- DESIGN [223]: `crates/planner/src/probe.pin` → `crates/planner/src/docker/probe.pin`.
- DESIGN [299]: `crates/worker/src/postgres.sql` → `crates/worker/src/postgres/schema.sql`.
- DESIGN [443]: `crates/catalog/src/postgres.Dockerfile` → `crates/catalog/src/relational_database/postgres.Dockerfile`.
- DESIGN [461]: `drivers::procedure` → `drivers::share`.
- DESIGN [497]: replace “per category its app requests” with “per key of `needs`”.
- ARCHITECTURE:519: specify one folder per **category** and driver, one member file until its second form.
- STANDARD open row [38]: update the xtask implementation path to `xtask/src/commands.rs`.

**Contradictions:** DESIGN [560] and [568] supersede the Valkey stream assignment at `catalog/src/lib.rs:320–321`. Do not consolidate those rows as equivalent capabilities. ARCHITECTURE:535's single-error-type rule also needs reconciliation with the independently callable driver and worker error contracts.

**What changed:** No files, public shapes, or snapshots were changed in this read-only review.

**Breaks:** None applied before or after; compilation and runtime preservation remain unverified.

**Unverified:** After landing, run the isolated check workflow across affected workspace packages, `cargo xtask check`, the stable-worker check, TypeScript and Python fixture checks, and affected live-test cases. The directing gate owns regeneration of `metrics.snap`.

