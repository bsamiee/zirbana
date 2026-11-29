# [ARCHITECTURE]

Pieces of the product, the language each is written in, how one implementation reaches every language, and where each piece sits in the repository.

## [01]-[FORM]

One engine holds all logic. Each language gets a declaring package that writes one document for the engine, a typed file each app reads, and a worker library for code inside an app:

```mermaid
flowchart TB
    subgraph languages["Per language, generated or thin"]
        declaring["Declaring package: kernel by hand, builders generated"]
        reading["App file per app: typed names of its variables"]
        worker["Worker library: builder, dispatch, cancellation"]
    end
    subgraph rust["Written once, in Rust"]
        types["Types: every shape a consumer can state"]
        engine["Engine: resolve, plan, apply, build, lifetimes, operations"]
        store["Store: record, OpenTofu state, history, locks"]
        core["Worker core: polling, leases, retry, acknowledgment, shutdown"]
    end
    subgraph tools["Programs the engine fetches and drives"]
        tofu["OpenTofu, for vendor resources"]
        guest["Lima, for Docker on a Mac"]
    end
    types -->|generates builders| declaring
    declaring -->|one written document| engine
    engine -->|names and types| reading
    core -->|native binding| worker
    engine --> store
    engine --> tofu
    engine --> guest
    engine --> docker["Docker Engine API"]
    engine --> machines["Machines, over SSH"]
    engine --> cluster["K3s, through the Kubernetes API"]
```

Language integrations stay thin:
- Declaring packages hold a hand-written kernel and generated plain-data builders
- App code reads environment variables through names its app file types in its own language
- Worker bindings hold the only per-language code: calling handlers, limiting concurrency, and cancelling in that language's own way
- Bindings sit over a core that holds polling, retry, and leases

Forms real projects use, and the verdict here:

| [INDEX] | [FORM]                             | [USED_BY]              | [VERDICT]                                                                 |
| :-----: | :--------------------------------- | :--------------------- | :------------------------------------------------------------------------ |
|  [01]   | Engine, schema, generated packages | Pulumi, Dagger, Aspire | Chosen: logic sits in engine, and a language's package holds none         |
|  [02]   | Live protocol to its engine        | Pulumi, Aspire         | Refused for declaring: handles and callbacks, where a declaration is data |
|  [03]   | Program that writes one document   | AWS CDK, synthesizing  | Chosen for declaring: nothing stays open between definition and engine    |
|  [04]   | Library carried by a host          | AWS CDK through jsii   | Refused: every language needs Node underneath, and imports are slow       |
|  [05]   | Native core bound in process       | Temporal, Encore       | Chosen for worker library alone, where code runs inside an app            |
|  [06]   | Library in one language            | SST, Alchemy           | Refused: other languages get nothing, or a second implementation          |
|  [07]   | WebAssembly component              | None read              | Refused: no subprocess, and no .NET host exists                           |

Forms [01], [03], and [05] meet in one Rust workspace. An engine as its own program suits declaring and acting, where a consumer's program runs briefly and Docker, SSH, and vendor APIs do the work. A core bound into a process suits workers, where code runs as long as its app does and a second program beside each app is a burden.

Files call that program the engine. Its binary is `zirbana` of package `zirbana-cli` in `crates/cli`, as Typst, Wasmtime, SQLx, and Diesel name theirs: `zirbana` on crates.io is the Rust development package, and `engine` names a library in Rust.

## [02]-[ENGINE]

### [02.1]-[STAGES]

Stages a document passes through, each a crate or a module of the binary with one job:

| [INDEX] | [STAGE]    | [CRATE]              | [TAKES]                       | [GIVES]                            | [IGNORES]                      |
| :-----: | :--------- | :------------------- | :---------------------------- | :--------------------------------- | :----------------------------- |
|  [01]   | Emit       | `zirbana-cli`        | Definition file               | Document its own language wrote    | What a document means          |
|  [02]   | Check      | `document`           | Document                      | Typed model, or refusals by field  | Any real system                |
|  [03]   | Resolve    | `resolver`           | Model, catalog, providers, OS | Resources of each environment      | How a resource is made real    |
|  [04]   | Plan       | `planner`            | Resources, live state         | Units, changes per unit in order   | Which language wrote the model |
|  [05]   | Apply      | `executor`           | Plan                          | Changes carried out in order       | Catalog and providers          |
|  [06]   | Operations | `zirbana-cli`        | Name                          | Session, logs, or a sandbox        | Declarations not yet applied   |
|  [07]   | Lifetimes  | `planner`, `drivers` | Things with a stated end      | Removal at that end, run by `tend` | What a thing is for            |

Check and resolve:
- `document` holds the document type, `decoded`, `DocumentError`, and every rule across fields, which runs in one pass after decode
- Resolve holds the product's value: member defaults, the form per environment, placement on machines, and refusal of an option a form lacks
- `resolver` is pure, one model giving one set of resources with no network call, and every rule is tested without a machine
- `resolver` links no driver, and the compiler holds that
- Part versions come from this release's catalog, never from a registry read
- Values needing a machine fact (a part's memory tuning) are computed as their container starts
- `resolver` takes this computer's OS as a value, and returns an apply-time value (a password, an address) as a typed reference, never as text
- Stages declare only the fields they decide, a default needing no context being the stated type's own
- Absences a later owner fills stay absent (a stop signal, which each supervisor sends itself)
- Resolved containers and daemons are the document's types with each field `resolver` decides as a type parameter: `keep`, `scope`, and machine
- Resolved `keep` is `Keep<Start, Restart, NonZero<u16>>`, its last parameter the port of an `{ http }` probe

Plan and apply:
- Units belong to `planner`: a unit is what one plan can change, and `resolver` returns resources per environment
- `planner` takes live state as a value a driver read and names each change as data, a share step among them
- `planner` judges what a driver read: a registry's answer, Docker's version, info, and untyped refusals, `launchctl` text, and what `tend` removes
- `drivers` sends each request and returns what it read, and judges none of it
- Planning sits apart from execution, as Omicron and Polars keep them
- `planner` holds each container's create body, config hash, and networks, each daemon's property list or unit, and the plan
- `planner` holds the proxy's files, and the pooler's limits file compared by its bytes with the one a driver read
- `executor` orders a plan's changes, bounds how many run at once, and calls each through its `Drivers` trait, which the binary implements over `drivers`
- `applied` of `executor` takes the one container call its stages make, so a caller reaching Docker alone hands it that call
- `executor` carries the engine's own copy, the `tend` timer, each container stage, then each daemon stage, and a login agent before its guest
- `executor` looks up no procedure: the binary carries a share's steps through `share` of `drivers`
- `drivers` carries out one change from the planner's own `Change`, whose Docker bodies are `bollard`'s models by re-export, with no conversion

Engine keeps no copy of a document between commands. Each command that starts from a definition emits again, and an act by name finds its backend and store by running the definition again; `sandbox`, a bare fixture, and `tend` run without a definition.

### [02.2]-[DRIVERS]

Drivers make resources real: each reads a live system and changes it, and `planner` compares what it read with what is wanted:

| [INDEX] | [DRIVER]     | [REACHES]                             | [THROUGH]                                     | [RECORD]                         |
| :-----: | :----------- | :------------------------------------ | :-------------------------------------------- | :------------------------------- |
|  [01]   | `docker`     | Containers, volumes, networks, images | Engine API, local or by `dial-stdio` over SSH | Labels on each object            |
|  [02]   | `machine`    | Linux host's baseline                 | SSH, one converge path                        | Its files and reports, read back |
|  [03]   | `supervisor` | Daemons, timers, here or on a machine | Property lists of launchd, units of systemd   | Those files                      |
|  [04]   | `vendor`     | Anything behind a vendor API          | OpenTofu, driven as a program                 | OpenTofu state in store          |
|  [05]   | `network`    | Machines and subnets on the tailnet   | `tailscaled` in kernel TUN mode               | None                             |
|  [06]   | `ssh`        | Every machine                         | One `russh` client for drivers [01] to [03]   | None                             |
|  [07]   | `git`        | Consuming repository's working tree   | `gix`, and `git daemon` serving a snapshot    | Snapshot ref                     |
|  [08]   | `secrets`    | Secret store of an environment        | HTTPS download of its config                  | Secret store                     |
|  [09]   | `share`      | Shares inside a running part          | SQL, Valkey ACL, signed S3 calls, at loopback | Part itself                      |
|  [10]   | `registry`   | Image manifests at their registry     | HTTPS `HEAD` with Basic or Bearer             | None                             |
|  [11]   | `cluster`    | K3s                                   | Kubernetes API by `kube`, no controller loop  | Cluster objects                  |

Modules:
- `docker` holds `access`, `context`, `guest`, `probe`, `registry`, `solve`, and `sweep`, which removes what has ended
- `supervisor` holds `launchd` and `systemd`, and reads and removes the files its daemons leave
- `share` holds `postgres`, `valkey`, `seaweedfs`, and `traefik`, one file per member
- `error` holds the crate's one `DriverError`, and `fetch` the download of each pinned program, each HTTP call taking `store`'s one bounded request and read

Reading live systems:
- `docker`, `machine`, and `supervisor` keep no second copy of reality: a live system is asked what exists, and labels and marked files say what the product owns
- Docker objects hold a project label, a config-hash label, and an image-digest label, which is Docker Compose's model
- Config hashes are taken over RFC 8785 bytes of the create request in place of Compose's Go encoding
- `planner` builds each create body, takes its config hash, and compares both with labels `docker` read, and `docker` sends that body
- `docker` reads a running container's file through Docker's archive API, and writes one staged beside its path, then moved into place by an exec of `mv -f`
- `vendor` keeps a record, since no vendor API is certain to say which resources a backend owns, and OpenTofu keeps it
- `cluster` plans over the objects it reads as every driver's observed state, and no controller loop runs inside the engine
- `tend` reads through `docker::sweep` and `supervisor::held`, `planner`'s `tend` decides each removal, and `sweep::cleared` and `supervisor::tidied` carry it out
- Helper containers of the engine, a probe's and a closure reading's, state their own end in a label, and `tend` removes each past that end

Machines:
- Machine baselines under `scheduling: 'machine'` are fixed: Docker Engine, Git, `tailscaled`, the engine's `tend` timer, and daemon units the engine writes
- `machine` installs Docker by Docker's own convenience script at a pinned version, and offers no general package or file management
- One SSH converge path serves rented and owned machines, and the baseline rises with each release of the product
- Cloud-init on a rented machine installs the access key, the host key the engine generated, and `sudo`, at its first boot alone
- Google Cloud's Debian image runs Google's guest agent and no cloud-init, and the agent writes and publishes the machine's host keys
- Vendor machine resources hold their first-boot fields (`user_data`, `ssh_keys`) under `ignore_changes`, and a later key is a marked file of the baseline
- Machines join the tailnet with their container subnets through their auth key
- Deploying computer and CI join the tailnet and reach a machine by its Tailscale SSH rules
- Files reach a machine on an exec channel's standard input, staged by `mktemp` beside their path, checked for their byte count, then moved into place by `mv -f`
- Steps needing root run through one wrapper of `ssh`: as written under `root`, through `sudo -n` under any other user, and no SFTP client enters
- `ssh` is one client for everything: `bollard`'s own SSH route starts the system `ssh` program
- Engine hands `bollard` a custom transport, a local Unix stream or `docker system dial-stdio` on a `russh` exec channel per request, naming the API version on each path
- `supervisor` writes property lists and units itself: `service-manager` runs on the local host alone, loads through the legacy `launchctl load`, and reads no drift
- `planner` gives the bytes of each property list and unit, property lists through `quick-xml`'s writer since `plist` requires `time`, and `supervisor` writes the files
- `supervisor` writes the `tend` timer

Builds:
- `docker` builds each image from a multi-stage Dockerfile the engine generates in memory, and no consumer writes a build file
- Each build is one `Control.Solve` of BuildKit over gRPC on the building daemon's own socket, its Dockerfile sent inline, with no helper program and no session
- `git` writes a working tree's snapshot as one Git tree object limited by pathspecs to the paths builds need
- Snapshots touch no index, branch, or stash of a user
- `git` writes ref `refs/zirbana/snapshots/<tree>` and serves the repository on a loopback port with `git daemon`, and a machine's daemon reaches it by an SSH remote forward
- `gix` writes that snapshot through its own filter pipeline, where `git2` runs no external filter
- Folders inside a Git repository are snapshotted within it, a Jujutsu workspace through `jj`, and other folders under their ignore files
- Build requests hold the Dockerfile alone, and the builder fetches the snapshot with Git from the `git://` URL of build argument `SOURCE`
- Closures of pnpm and Cargo are read from the snapshot's manifests and lockfile, of uv and .NET by that tool's command in a container of its base
- `docker/context.rs` runs that command in a helper container with the files it reads uploaded under `repo/`, `REPO` of `catalog`
- Container readings of a closure are kept under a hash of the image, the command, and the bytes of each file read
- Under `'machine'` an app image reaches a machine through a registry on the deploying computer, tunnelled by an SSH remote forward

Shares:
- Share procedures take no trait: `share` of `drivers` chooses each member's by a `match` over `Procedure`, which a member serving no share fails to convert into
- `share` reads each share a running part holds, hands it to `planner`, and runs the steps `planner` names
- PgBouncer's limits file and the proxy's routers file are read and written in their running containers through Docker's archive API

### [02.3]-[STORE]

Stored state has one owner, the `store` crate:

| [INDEX] | [STORED]                                                 | [WHY_NO_LIVE_SYSTEM_ANSWERS]                                           |
| :-----: | :------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Record of each instance: shares, ports, credentials made | No live system hands out a credential                                  |
|  [02]   | OpenTofu state, per unit                                 | No vendor API says which resources a backend owns                      |
|  [03]   | History                                                  | Retired marks, held majors, and which unit was applied at which commit |
|  [04]   | Lock per unit                                            | Concurrent runs must be refused                                        |

Forms and keys:
- Stored state takes one record in either form: files under the user's home, or one S3-compatible bucket
- File form serves `local` alone
- Environments with machines keep their state in a bucket at the backend's object storage form, since a CI run holds no person's files
- Bucket form seals each object to the root key's X25519 recipient through `age`, and the root key sits in the secret store
- Generated credentials and provider state belong to their owning unit

Locks and reconciliation:
- Locks are conditional writes (`If-None-Match`) on the bucket, and a bucket answering with neither 200 nor 412 (B2 answers 501) is refused at planning by name
- Reconciliations hold the lock of each unit they change until they publish one release outcome of their environment
- Interrupted reconciliations record their unfinished generation, which a later reconciliation resumes before advancing it

Docker objects, daemons, shares, and cluster objects are read from the systems that hold them, and vendor resources and secrets are stored. A container's expiry is a label on it and its renewed deadline a file of the engine's folder, never a record of the store.

### [02.4]-[OPENTOFU]

OpenTofu sits beneath `vendor` alone, unseen by consumers:
- Engine writes Terraform JSON for one unit, runs `tofu` with JSON output, and reads its plan and result as data
- OpenTofu persists each unit's state through a remote backend during its run, under the engine's lock
- Engine keeps each unit's state lineage and serial, and a failed state write is an unfinished reconciliation
- No person reads or writes a Terraform file
- Each file of `providers` maps one vendor's typed values to its Terraform provider, and pins that provider's version and lock hashes
- Vendor credentials are read from the secret store under the variable names their provider reads (`DIGITALOCEAN_TOKEN`) and passed to `tofu` under them
- Rented machines are such resources, created and destroyed through their vendor's provider
- Values of one unit reach the next as known values, which meets OpenTofu's limit on provider settings unknown before apply
- State encryption is off until configured, and the engine passes a key provider on every run, fed by the store's root key
- Containers and daemons never pass through OpenTofu: their live systems answer what exists, and a second record would drift from them

## [03]-[HELPER_PROGRAMS]

Rust is the engine's language, and some things exist only as programs in another. Each is a separate program one driver stands on behind a thin adapter, never linked into the engine and never rewritten:

| [INDEX] | [PROGRAM]  | [WRITTEN_IN] | [DOES]                                 | [SITS_IN]                    | [ADAPTER_SPEAKS]              |
| :-----: | :--------- | :----------- | :------------------------------------- | :--------------------------- | :---------------------------- |
|  [01]   | `tofu`     | Go           | Plan, state, and every vendor provider | `drivers`, `vendor/tofu.rs`  | JSON files in, JSON lines out |
|  [02]   | `limactl`  | Go           | Linux guest that runs Docker on a Mac  | `drivers`, `docker/guest.rs` | Arguments and exit codes      |
|  [03]   | Own helper | Any          | Library with no program of its own     | Driver that needs it         | JSON-RPC over stdio           |

Process boundaries and fetching:
- Process boundaries are how projects join languages: Terraform and Pulumi providers and language servers are separate programs
- Linking Go or C++ into a Rust binary through a C header works, at the cost of one runtime inside another and a harder build per platform
- `fetch` of `drivers` fetches each program on first need at a pinned version with a checked hash, into the engine's own folder, with no tool manager of a consumer
- Lima alone runs the guest from a file the engine writes, with no `docker` client and no Docker context on the Mac
- Row [03] serves anything that exists only as a library: a small program in that library's language, built and released from this repository

Programs that are no helper:
- Catalog members' tools sit in that member's image: PostgreSQL's structure-diff tool, backup tool, and pooler
- `tailscaled` is part of a machine's baseline, never fetched by the engine
- `git` driver writes a snapshot through `gix` and runs `git daemon` to serve it, since `gix` has no server side, and the deploying computer holds that program of Git
- `uv` and `dotnet` run in a container of their base to read an app's closure, and no app tool is needed on the deploying computer

## [04]-[SCHEMA_AND_PACKAGES]

### [04.1]-[SCHEMA]

Every shape a consumer can state is one Rust type, and everything a language sees is generated from those types:

```mermaid
flowchart LR
    core["Document type of crate document"] --> description["zirbana.schema.json, at the repository root"]
    owned["Option types of catalog and providers"] --> description
    description -->|builder generator of codegen| builders["Builders, committed in each declaring package"]
    kernel["Kernel per language, written by hand"] --> package["Declaring package"]
    builders --> package
    core -->|same types| engine["Engine reads documents with them"]
    core -->|each decoded app, through the app file writers of codegen| generated["File each app reads, never committed"]
```

Types and their homes:
- Shapes that `catalog` or `providers` must name sit in `types`, with a daemon's scope, which `drivers` reads: names, identities, categories, `keep`, lifetimes, measures, refusals, secrets
- `types` holds `Text`, the decoder refusing a NUL in text a shell line takes, `VariableName`, the name a base's `env` holds, and `ContainerVariable`, the name a container's `env` holds
- `types` holds registry hosts and the credentials `DOCKER_AUTH_CONFIG` decodes to, since a refusal names a registry
- Each vendor and member owns its option types in its own file of `providers` or `catalog`, and `document`, above both, holds the document type that names them
- `document` holds every other shape of the document, each slot a plain enum of its forms
- Engine and schema cannot disagree: they are the same types

Interface description:
- `zirbana.schema.json` is the description every generator reads, derived from the Rust types by schemars with `extend` annotations
- Per builder it states its name, the module that holds it (`zirbana/digitalocean`), its positional fields, and which fields reference which kind
- Per builder it states closed sets, the defaults its type holds with no context, and the forms that support each option
- Shapes with no builder of their own are exported by the first module
- `codegen` reads a member's outputs from `catalog`'s `Property`, and the description holds no outputs
- Vendor modules `zirbana/<vendor>` are a vendor object in TypeScript, a module the root re-exports in Python, and a static class in C#
- Data-shape schemas have no place for those, as Pulumi's package schema and Dagger's are purpose-built descriptions
- Description sits at the repository root under the product's name, as `uv.schema.json` and `ruff.schema.json` do
- `cargo xtask write` writes it, `cargo xtask check` fails it stale, and a change to it is a visible change in review

Declaring packages and app files:
- Declaring packages hold a kernel written by hand and builders generated from the description
- Kernels hold the value and reference model, writing the document, starting the engine, the fixture client, and act calls
- Generated builders are committed inside each package's source apart from hand-written files, as Dagger, Biome, and oxc commit theirs
- Generated TypeScript and Python files open with a header comment naming `cargo xtask write`
- `.gitattributes` marks every generated file `linguist-generated`, `zirbana.schema.json` among them
- No template holds logic, and no general client generator is used: a consumer writes builders (`postgres({...})`), which no such generator writes
- App file writers cover TypeScript, Python, C#, and Rust, each taking one decoded app of `document`, whose `given` yields each key's record
- No build of an app runs the definition

Every language declares alike:
- Every document holds a schema version field, and no engine meets a document it cannot date
- Fixtures, definition to document, are the test contract, and each language writes every one through its own test runner
- No function or generic trick carries meaning in a document, and no shape is one only TypeScript can state
- Fixture documents are plain JSON a person wrote under `tests/fixtures/definitions`, one folder per case with a definition per language and its document

### [04.2]-[DEFINITION]

Definitions run with no host for any language inside the engine:

| [INDEX] | [LANGUAGE] | [CONSUMER_RUNS]          | [WHAT_RUNS_THE_FILE]                                                                     |
| :-----: | :--------- | :----------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | `npx zirbana plan`       | Node on `PATH`, started by the engine with runner `zirbana/definition` on `backend.ts`   |
|  [02]   | Python     | `uv run zirbana plan`    | `python3` on `PATH`, started by the engine as `python3 -m zirbana.definition backend.py` |
|  [03]   | C#         | `dotnet backend.cs plan` | .NET runs `backend.cs` as one file, and `Zirbana` starts the engine it holds             |
|  [04]   | Any        | `zirbana logs <name>`    | Same: a command that starts from a definition emits again                                |

Engine and runtimes:
- Runners write the definition's backend value as `document.json` into a folder `ZIRBANA_OUTDIR` names, and the engine reads it after the definition exits 0
- Engine imports the runner `ZIRBANA_RUNNER` names, else `zirbana/definition`, and npm's `bin` launcher names its own copy, so `npx` runs a definition with no `node_modules` above it
- Nothing a definition prints reaches the engine
- Declaring needs no live protocol: a declaration is plain data and passes no handle or callback
- Act calls from a declaring package start the engine with arguments and read JSON back
- Node strips types from a project's own files and refuses files under `node_modules`, and a declaring package publishes JavaScript with type declarations
- Definition files hold erasable syntax alone, a closed set of words being a union passed as text, never an `enum`
- `backend.cs` names `Zirbana` and its version on its first line, since a one-file program has no project file
- `Zirbana` includes `build/Zirbana.props` with static usings, and a one-file definition compiles with no `using` line

Session process and MCP:
- One detached engine process per user, the session process, cleans up fixtures and ephemeral things
- Session process speaks JSON-RPC 2.0, one message per line, on a Unix socket in the engine's folder
- Declaring packages start `zirbana session attach`, an engine child that holds the connection and speaks the same form over its stdio
- Commands `session serve` and `session attach` are that process, over the label and counts of `planner::session`
- Testcontainers' Ryuk and Aspire's detached orchestrator are its precedent
- Engine serves its operations to agents as MCP tools, each request answered alone

### [04.3]-[PACKAGES]

Each language has a declaring package and a worker package, named by role:

| [INDEX] | [PACKAGE]             | [NAMED]                                               | [HOLDS]                               |
| :-----: | :-------------------- | :---------------------------------------------------- | :------------------------------------ |
|  [01]   | Declaring             | `zirbana` on npm and PyPI, `Zirbana` on NuGet         | Declaring, test fixtures, CLI, engine |
|  [02]   | Development, Rust     | `zirbana` on crates.io                                | Test fixtures, engine                 |
|  [03]   | Worker                | `@zirbana/worker`, `zirbana-worker`, `Zirbana.Worker` | Worker builder, sending, native core  |
|  [04]   | Engine, per platform  | `@zirbana/cli-<platform>`, a crate per platform       | One engine binary                     |
|  [05]   | Binding, per platform | `@zirbana/worker-<platform>`                          | One native library                    |

Dependents:
- Declaring and development packages are a dependency of a repository's root, for development
- `zirbana-worker` publishes on PyPI and crates.io, and worker packages are a dependency of an app that receives or sends work
- Platform packages are a dependency of their parent package, and no consumer names one

Engine binaries arrive through each ecosystem's registry:

| [INDEX] | [ECOSYSTEM] | [BINARY_ARRIVES_AS]                                                               | [FOUND_BY]                         |
| :-----: | :---------- | :-------------------------------------------------------------------------------- | :--------------------------------- |
|  [01]   | Node        | Exact-version per-platform `optionalDependencies` with `os` and `cpu` alone       | Resolving the platform package     |
|  [02]   | Python      | One platform wheel, the binary under `<name>.data/scripts/` by `bindings = "bin"` | Scripts path of its environment    |
|  [03]   | .NET        | `runtimes/{rid}/native/` inside `Zirbana`, an ordinary library package            | `AppContext.BaseDirectory`         |
|  [04]   | Rust        | One crate per platform, a dependency under `[target.'cfg(...)'.dependencies]`     | Platform crate of the build target |

Commands and precedents:
- `npx zirbana` runs the `bin` launcher, as SST and Biome publish theirs, and `uv run zirbana` runs the wheel's script, as uv publishes its own
- `dotnet backend.cs plan` runs a definition with no launcher, as `Selenium.WebDriver` and `Temporalio` hold their native files
- Rust tests start the engine of their platform crate, as `protoc-bin-vendored` publishes its binary
- Release writes the platform packages into the published `package.json`, and the repository's manifest holds none

Engine packages:
- Installs by pnpm resolve each optional dependency from the registry, excluding one no registry holds, and no registry holds one before a release
- Apps with no workers add no production dependency, and a C# app's project file then names nothing of the product
- No install script runs: pnpm and Bun refuse them by default
- One package with subpaths would put the engine binary in every production image: optional dependencies install with whatever imports them
- NuGet refuses a tool package as a reference, and `Zirbana` is one library package that holds the engine, as `Selenium.WebDriver` holds its Rust tool
- Engine platforms are macOS arm64, and Linux x64 and arm64, each Linux build a static musl one that runs on any libc
- Both npm and pnpm skip in silence a package stating `libc` of `musl` on a glibc host, and an engine package states no `libc`
- Registry crates.io refuses a `.crate` over 10 MB, and one crate per platform keeps each binary far below it
- Cargo downloads the building target's platform crate alone under `cargo build`, `check`, `tree`, and `fetch --target`
- Cargo downloads every platform's crate under a plain `cargo fetch`, `cargo vendor`, and `cargo metadata`, `cargo deny` among its readers
- `zirbana` on PyPI publishes platform wheels and no source distribution, since the engine's crates enable nightly feature gates
- Installers on a platform with no wheel answer with their own "no matching distribution"
- `Zirbana` on NuGet holds the engine of every runtime identifier, and a build copies each into its consumer's output
- Packages of npm and PyPI on a Mac hold the Mac binary alone
- For a machine, the deploying computer takes the Linux engine from its installed package where that package holds it, NuGet's
- Elsewhere it fetches its registry's Linux platform package (npm's package, PyPI's wheel), checks its hash, and copies the binary over SSH

Worker packages:
- Worker platform packages are five, in napi-rs spelling: `darwin-arm64`, `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`
- Per-platform packages are release output, and no source folder holds them
- `@zirbana/worker` states no `engines`, and the worker wheel is one per platform, built at `abi3t-py315` and tagged `cp315-abi3.abi3t`
- CPython 3.15 and its free-threaded build both load that wheel
- Both Python packages state `requires-python = ">=3.15"`

Names follow role, as Temporal names its packages: `-sdk` names an in-app library on npm, PyPI, and crates.io and a build-time package on NuGet, and `-runtime` a compiler's part. These files say declaring package and worker library.

### [04.4]-[RELEASE]

One version serves every package:
- Cargo workspace version is its source
- Worker's Python package reads it through maturin, and `zirbana` reads `_generated/_version.py`, which `cargo xtask write` writes, so its tests build no binary
- `cargo xtask write` writes it into `Directory.Build.props` for .NET, and `cargo xtask check` refuses each other manifest whose version differs
- Per-platform packages publish before the packages that name them
- Per-platform packaging is this repository's own matrix job in one workflow file written by hand, and no release tool's configuration exists
- Engine's workflow generator serves consumers' backends alone, never this repository's release
- `zirbana-worker`, `zirbana`, and the engine's platform crates publish to crates.io under the MIT license of `LICENSE`
- `[workspace.package]` states that license once a published member inherits it, since Cargo's lints refuse a workspace field no member inherits
- Every other crate states `publish = false`

## [05]-[WORKER_LIBRARY]

Code inside an app cannot be a declaration, and it has a library of its own. Its core is Rust, bound into each language as a native library, as Temporal binds one core under each of its SDKs:

| [INDEX] | [LAYER]         | [WRITTEN]                        | [HOLDS]                                                                             |
| :-----: | :-------------- | :------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Core            | Once, in crate `worker`          | Poll and complete on serialized messages, leases, acknowledgment, stores, decisions |
|  [02]   | Rust API        | Once, in crate `worker`          | Typed queues, closures, and concurrency for a Rust program, over the core           |
|  [03]   | C interface     | Once, in crate `worker-c`        | Core for .NET and any other caller of a C interface                                 |
|  [04]   | Binding         | Per language, beside its package | Node-API for Node, PyO3 for Python, and the C interface for .NET                    |
|  [05]   | Idiomatic layer | Per language                     | Builder, dispatch, concurrency primitives, cancellation, sending, trace span        |

Crates and modules:
- Core and Rust API are modules of one crate, `worker`, since no direction of use separates them, where Temporal and Apalis publish them apart
- No `-core` crate exists
- Every binding uses the core's serialized interface alone
- Core does its own I/O, as Temporal's does
- Decisions (retry and backoff, lease schedule, dead-lettering, cron arithmetic, shutdown order) are one core module with no I/O, clock, or runtime
- Stores are modules of the core: `postgres` over the work schema behind a Cargo feature, and `memory` with none
- Stores keep that name, and "driver" names an engine crate alone
- One C interface crate serves every caller of a C interface, as Temporal's C bridge does
- Node and Python binding crates sit beside their language packages, each folder holding a `Cargo.toml` and that language's manifest
- Binding folders keep Rust in `src` and the language's source in a sibling folder, as oxc, Turso, Temporal, and Polars keep theirs
- Nothing here depends on the engine: a program with no backend uses workers alone
- Layers [04] and [05] are all a new language costs

Binding contract is defined once, as serialized messages, each one JSON value:

| [INDEX] | [MESSAGE]   | [HOLDS]                                                                                               |
| :-----: | :---------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | Envelope    | Store's own row (id as text, delivery, attempt, enqueued time, headers) and its payload as JSON       |
|  [02]   | Poll result | Work to a poll stating `{ "lease": true }`, a cancel with its reason, or a shutdown                   |
|  [03]   | Complete    | Work's id and delivery, and completed, retry after a delay, failed without retry, or diverged         |
|  [04]   | Send        | Payload with a dedup key, a delay, and headers its language's layer fills                             |
|  [05]   | Shutdown    | Phases before and after a grace period, sent as `{ "grace": <text> }`                                 |
|  [06]   | Worker      | `source` of its kind, `timeout` as stated text, `retry` as `{ attempts, cap }`, one per opened worker |
|  [07]   | Calls       | `{ step }`, `{ sleep }`, `{ wait }`, `{ emit }`, and `{ key }` of a running handler, each answered    |

Worker's `source` holds a queue's link, a stream's link and `from`, or a schedule's `cron` and `into`.

Where each concern runs:
- Cancellation and shutdown reach a language through the one poll a binding keeps open, as Temporal's activity task does
- Core's task per worker renews and cancels whether or not a binding polls
- Dispatch, concurrency primitives, and cancellation belong to each language, and `timeout` is cooperative
- Envelopes hold `traceparent` in their headers, and each language's layer opens the span through its own OpenTelemetry API
- Core exports no spans, since a span the core exported could not parent a handler's own
- `send` goes through the core, and with the default store it is one public SQL function too
- Engine installs a queue's SQL in a backend, and the library's `install` call does so in a program with no backend
- One tokio runtime serves one process
- Each language's `run` listens for `TERM` and `INT` and asks the core to shut down, the Rust API's in module `run` of `worker` among them
- Core a binding calls installs no signal handler

Runtimes the core reaches:

| [INDEX] | [RUNTIME]     | [ROUTE]                                           | [STANDING]                              |
| :-----: | :------------ | :------------------------------------------------ | :-------------------------------------- |
|  [01]   | Node, Bun     | Node-API                                          | Target                                  |
|  [02]   | Python        | PyO3                                              | Target                                  |
|  [03]   | .NET          | C interface                                       | Target                                  |
|  [04]   | Rust          | `worker` crate                                    | Target                                  |
|  [05]   | Ruby          | Native binding, by the same route                 | Later                                   |
|  [06]   | Deno          | None                                              | No target: its runtime development ends |
|  [07]   | Go            | C interface through purego, or a WebAssembly host | Not promised                            |
|  [08]   | Java          | None: both precedents wrote Java separately       | Not promised                            |
|  [09]   | Edge runtimes | None: they forbid native modules                  | Not promised                            |

Worker library serves self-hosted backends and workers of any program, and runs no worker as a vendor's function.

## [06]-[REPOSITORY]

One repository, `github.com/bsamiee/zirbana`, private under the MIT license of its `LICENSE`, holds one Cargo workspace at one version for the engine, the declaring packages, and the worker library. No workspace tool (Nx, Turbo, Bazel) sits above Cargo: each language's own tool builds its packages. Every name is an ordinary one that named Rust projects use.

### [06.1]-[TREE]

```text
zirbana
├── crates
│   ├── types           # names, identities, keep, lifetimes, measures, refusals, secrets, text, registry credentials
│   ├── document        # document type, its slots over catalog and providers, decode, rules across fields
│   ├── resolver        # model to resources of each environment: defaults, forms, placement, refusals; pure
│   ├── planner         # units, ordering, wanted against live: bodies, hashes, share steps, sessions, judgments
│   ├── executor        # apply: orders and bounds a plan's changes through its Drivers trait
│   ├── drivers         # docker, machine, supervisor, ssh, git, secrets, share, registry, fetch, error
│   ├── catalog         # a file per member until its second form, bases, pins
│   ├── providers       # a file per vendor: typed vendor values to provider resources
│   ├── store           # everything stored: record, OpenTofu state, history, locks
│   ├── codegen         # builders of each declaring package, and the file each app reads
│   ├── cli             # binary zirbana of zirbana-cli: src/commands, and resources writing app files
│   ├── zirbana         # Rust development package: fixtures, engine by platform crate; published
│   ├── worker          # core, stores, decisions, and Rust API; published
│   └── worker-c        # C interface over worker
├── packages
│   ├── javascript      # zirbana, worker (with its Node-API binding crate: Cargo.toml, src, src-js)
│   ├── python          # zirbana, worker (with its PyO3 binding crate: Cargo.toml, src, python)
│   └── dotnet          # Zirbana, Zirbana.Worker
├── tests               # one Cargo package; fixtures holds each definition beside the document it prints
├── live-tests          # one Cargo package against real Docker and real machines
├── xtask               # write, check, and bump: schema, generated source, versions, image pins
├── docs
├── zirbana.schema.json # generated, committed, checked
├── Cargo.toml  Cargo.lock  rust-toolchain.toml  rustfmt.toml  clippy.toml
├── .cargo              # config.toml, deny.toml
├── .config             # nextest.toml, and mise.toml: runtimes, tools, and tasks
├── .vscode/settings.json  .gitattributes  LICENSE  README.md
├── package.json  pnpm-workspace.yaml  pnpm-lock.yaml
└── pyproject.toml  uv.lock
```

### [06.2]-[CRATES]

Crates, what each holds, and whose name and boundary it follows:

| [INDEX] | [CRATE]     | [HOLDS]                                                         | [PRECEDENT]                                             |
| :-----: | :---------- | :-------------------------------------------------------------- | :------------------------------------------------------ |
|  [01]   | `types`     | What `catalog` and `providers` name, `Tagged`, `Text`           | `uv-types`, `restate-types`, Omicron `nexus-types`      |
|  [02]   | `document`  | Document type, slot enums, `decoded` failing at each field      | `biome_configuration`, `rspack_binding_api`             |
|  [03]   | `resolver`  | Model to resources, pure                                        | `uv-resolver`, `biome_resolver`, `rolldown_resolver`    |
|  [04]   | `planner`   | Units, ordering, wanted against live, judgments of reads        | Omicron's reconfigurator planning, `polars-plan`        |
|  [05]   | `executor`  | Order and bound of a plan's changes, its `Drivers` trait        | Omicron's reconfigurator execution, `polars-mem-engine` |
|  [06]   | `drivers`   | Driver modules with their programs, share steps, `fetch`, error | Vector `sinks`, `restate-metadata-providers`, diesel    |
|  [07]   | `catalog`   | Member files, `bases`, pins                                     | Biome and oxc rules, testcontainers-modules             |
|  [08]   | `providers` | File per vendor, with its provider's version and lock hashes    | `restate-metadata-providers`, nixpacks `providers`      |
|  [09]   | `store`     | Everything stored                                               | `restate-metadata-store`, `uv-state`, Omicron `ledger`  |
|  [10]   | `codegen`   | Builder generator, and app file writers per language            | `uniffi_bindgen`, `typeshare-core`                      |
|  [11]   | `cli`       | Package `zirbana-cli`, binary `zirbana`, a file per command     | `typst-cli`, `wasmtime-cli`, `sqlx-cli`, `diesel_cli`   |
|  [12]   | `zirbana`   | Fixture client for a Rust app, the engine by platform crate     | `typst`, `wasmtime`, `sqlx` beside their `-cli`         |
|  [13]   | `worker`    | What every binding uses, and the Rust API over it               | `temporalio-sdk`, `apalis`                              |
|  [14]   | `worker-c`  | C interface                                                     | `temporalio-sdk-core-c-bridge`, `bitwarden-c`           |

Names:
- Crate folders drop the product's prefix and packages keep it (`crates/types` is `zirbana-types`), as Restate and Temporal name theirs
- Consumer's kind stays Vendor and the crate is `providers`: in Rust "vendor" means vendored source
- "Driver" is the infrastructure ecosystem's own word (Docker, Nomad), and "catalog" is platform engineering's word for a set of ready parts
- `packages` is the ordinary folder for language packages (Biome, Rolldown, Rspack, Temporal's TypeScript SDK), and `javascript` is Turso's folder name

Catalog and providers:
- Catalog members are one file at the crate's root (`catalog/src/postgres.rs`) until a second form, then a folder with one file per form named by the value that selects it
- Form files are `machine`, `cluster`, or a vendor's name
- `Postgres`, a request's options, and `Structure` sit in the member's file, and `Request::Postgres` of `document` names that type
- Products filling more than one category keep what their members share (pin, image) in one module, as `catalog/src/valkey.rs` serves `cache` and `key_value`
- Vector keeps `kafka.rs` beside `sources/kafka` and `sinks/kafka` the same way
- Categories are values of `Category` in `types`, `queue` and `stream` among them, and no module stands for one
- Each base (`node`, `python`, `dotnet`, `rust`, `files`) owns its option types in `catalog/src/bases.rs`, and a base with a Dockerfile generator is a module of `bases`
- `bases` states names its builds share with `document` and `drivers`: build arguments `SOURCE` and `SOURCE_DATE_EPOCH`, and `REPO`, the folder a closure reading uploads into
- `catalog/src/seaweedfs.rs` states `REGION`, the region each SeaweedFS call is signed in and an app's variable holds
- Each member's pin is a typed constant of its file in `catalog/src`, read at compile time, and the PostgreSQL image's Dockerfile sits beside its file
- Vendor option types sit in `providers/src/<vendor>.rs`, each with a Rust name like `cloudflare::Zone` and a schema name like `CloudflareZone`
- Schema names join vendor and type through `#[schemars(rename)]`, since schemars numbers a repeated name and `module_name_repetitions` refuses `cloudflare::CloudflareZone`

Tests:
- `tests` is one Cargo package that reads every engine crate but `drivers` as a consumer does, each library's own harness off
- `tests/fixtures` holds the fixtures, and `tests/src/snapshots` the `insta` snapshots
- `live-tests` sits apart and outside the default build, as Omicron keeps its own, each case a trial of a real system that stays
- Gate runs the `here::` cases of `live-tests` alone, which reach nothing outside their process

### [06.3]-[TOOLS_AND_TASKS]

Workspace and tasks:
- Root manifest is virtual, with `resolver = "3"`, `[workspace.package]`, and each internal crate in `[workspace.dependencies]`
- `default-members` leaves out `live-tests` and each binding crate, and a root `cargo check` needs no Python
- `rust-toolchain.toml` holds an exact Rust channel, its components, and the release targets
- `.config/mise.toml` holds Node, pnpm, Python, uv, .NET, zig as the C compiler of each musl build, the Cargo tools the gate runs, and hk
- Git's hooks run through hk from `.config/hk.pkl`, as Rasm's do, and Renovate opens each update from `.github/renovate.json`
- `.config/mise.toml` pins no OpenTofu: tests use the engine's fetched copy
- Toolchain files pin this repository's own tools, and no consumer meets either
- `cargo xtask` does the work that needs the Rust types: `write` writes the schema, generated source, and versions, and `check` fails each one stale or orphaned
- `cargo xtask bump` rewrites each image pin of the engine's crates from `regctl`'s reads of each registry the pin names, and `regctl` sits in `.config/mise.toml`
- Biome runs `xtask` crates for codegen, and Restate's `xtask` writes its config schema and docs
- `mise` tasks drive pnpm, uv, maturin, and dotnet, as Temporal's sdk-dotnet does, and `mise run gate` runs every check as one `depends` graph
- Workspaces of pnpm and uv sit at the root beside their lockfiles, as Biome and Rspack keep pnpm's and Turso and pydantic keep uv's
- Both Python packages build with maturin: `bindings = "bin"` for `zirbana`, and `bindings = "pyo3"` for the worker
- Each tool's own lockfile is committed, since this repository builds a binary: `Cargo.lock`, `pnpm-lock.yaml`, and `uv.lock`
- `deny.toml` names which crate may name which, and an edge enters it with the manifest row that makes it

### [06.4]-[CRATE_DIRECTIONS]

Crates may use crates as drawn, and a crate boundary exists where a direction must hold:

```mermaid
flowchart BT
    types["types"]
    catalog["catalog"] --> types
    providers["providers"] --> types
    document["document"] --> types
    document --> catalog
    document --> providers
    resolver["resolver"] --> types
    resolver --> catalog
    resolver --> providers
    resolver --> document
    planner["planner"] --> types
    planner --> catalog
    planner --> document
    planner --> resolver
    executor["executor"] --> types
    executor --> planner
    store["store"] --> types
    store --> providers
    drivers["drivers"] --> types
    drivers --> catalog
    drivers --> document
    drivers --> planner
    drivers --> store
    codegen["codegen"] --> types
    codegen --> catalog
    codegen --> document
    cli["zirbana-cli, the binary"] --> resolver
    cli --> executor
    cli --> drivers
    cli --> codegen
    xtask["xtask"] --> codegen
    xtask --> document
    c["worker-c"] --> worker["worker"]
    node["Node-API binding"] --> worker
    python["PyO3 binding"] --> worker
```

Edges:
- `zirbana-cli` uses every engine crate, and the diagram draws its direct edges to the top of each chain
- `drivers` and `store` alone reach a real system, every crate below them pure
- `executor` names `planner` and `types` alone and calls drivers through its `Drivers` trait, which `zirbana-cli` implements over `drivers`
- `planner` takes the resources `resolver` gives and live state as values
- `planner` holds Docker's request bodies through `bollard-stubs`, the models crate `bollard` re-exports, at the exact release `bollard` pins
- `kube-core` holds `k8s-openapi` apart from `kube-client` the same way, and Omicron holds sled-agent's types apart from its client
- `drivers` alone names `bollard` and `russh`, beside the trials of `live-tests`
- `codegen` reads the description for builders and each decoded app for its file, naming `document` for the app and its records, and `catalog` for `Member`, `Property`, and `Widening`
- `xtask` derives the description through `codegen`, `document`, which names each crate owning option types, and `types`, and no crate names `xtask`
- No worker crate uses an engine crate or the reverse, `tests` can use both, and `live-tests` alone uses a worker crate with `drivers`
- `drivers` is named by `zirbana-cli` and `live-tests` alone, so a judgment `tests` checks sits in `planner`
- Work schema's script and version are files of `worker`, `postgres.sql` and `postgres.version`, and `catalog` includes both by path with no crate edge
- `zirbana` names no engine crate and reaches the engine as a binary, building on stable Rust as a consumer's app does

### [06.5]-[RULES]

Rules of the repository's form:

| [INDEX] | [RULE]                                                                               | [PREVENTS]                                  |
| :-----: | :----------------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | Crates exist for a direction of use, and modules for everything else                 | Dozens of crates with no boundary to defend |
|  [02]   | File per vendor, base, member, and command, folder per driver                        | Files that grow with every addition         |
|  [03]   | New members and vendors edit their own files and one list, owning their option types | Engine code changed for each new part       |
|  [04]   | `resolver` is pure, and only a driver reaches a real system                          | Rules testable only against a machine       |
|  [05]   | No worker crate uses an engine crate, and no engine crate uses a worker crate        | Workers coupled to infrastructure           |
|  [06]   | No crate or module is named for a grab bag (`utils`, `common`, `helpers`)            | Homes for code with no owner                |
|  [07]   | Declaring packages generate every builder, and only their kernels are hand-written   | Languages that drift apart                  |
|  [08]   | Everything stored passes through `store`                                             | Second records with their own lock and key  |
|  [09]   | Crates, folders, and files take a word of the specs or their ecosystem, none coined  | Names a newcomer must learn                 |

Conventions inside a crate:
- Modules are `name.rs` with a `name/` folder, and no `mod.rs` exists, as Zed, Materialize, and rust-analyzer keep theirs
- `lib.rs` holds crate docs, module declarations, re-exports, and the crate's root shapes
- `build.rs` exists only for napi-build, and `cargo xtask write` writes the C# of the C interface through csbindgen
- Option annotations name the forms that support each option, reaching each generated builder's doc comment and each refusal at planning

## [07]-[TARGETS]

Versions the code is shaped for, where each constrains a piece of the architecture. Runtimes a consumer's app runs on target their newest stable release, every other row the newest release that exists, and nothing is written for an older version:

| [INDEX] | [TARGET]        | [SHAPED_FOR]          | [CONSTRAINS]                                                             |
| :-----: | :-------------- | :-------------------- | :----------------------------------------------------------------------- |
|  [01]   | Node            | 26                    | Definition files of erasable syntax, worker binding at Node-API 10       |
|  [02]   | Bun             | 1.4                   | Worker binding through Node-API                                          |
|  [03]   | Python          | 3.15                  | One `abi3t` worker wheel per platform (PEP 803), `PyModExport` (PEP 793) |
|  [04]   | .NET, C#        | 11, 15                | `#:package` in `backend.cs`, native files under `runtimes/{rid}/native`  |
|  [05]   | `napi`          | 3.16                  | Per-platform packages by `optionalDependencies`, `os`, `cpu`, `libc`     |
|  [06]   | PyO3, maturin   | 0.30, 1.16            | `abi3t` feature, and `bindings = "bin"`                                  |
|  [07]   | `schemars`      | 1.2                   | JSON Schema 2020-12, with `extend` annotations                           |
|  [08]   | `bollard`       | 0.21.1                | Engine API 1.53 named on every request, an older daemon refusing it      |
|  [09]   | OpenTofu        | 1.13                  | State encryption on every run                                            |
|  [10]   | Kubernetes, K3s | 1.37                  | Gateway API alone, no Ingress                                            |
|  [11]   | MCP             | Revision 2026-07-28   | Stateless: no `initialize`, `server/discover` required, logs to stderr   |
|  [12]   | Mac             | Newest, Apple silicon | One Mac engine build, arm64                                              |
|  [13]   | Linux           | Arm64 and x86-64      | Units of systemd, the one Linux supervisor form                          |

- Row [08] alone lets a dependency bound the newest: the engine names `bollard`'s API version, where newer Docker Engines serve newer ones
- Manifests state the runtime their package is built for (`requires-python = ">=3.15"`, `TargetFramework` of `net11.0`), and that ecosystem's installer reads it
