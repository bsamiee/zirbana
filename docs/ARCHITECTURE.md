# [ARCHITECTURE]

How this repository builds the product of `BRIEF.md`: its pieces, what each is written in, how one implementation reaches every language, how the repository is laid out, in which order it is built, and which trials it owes. `SHAPE.md` states what a consumer sees, and `DESIGN.md` states the model those pieces implement. Facts cited as `[E]` rest on `research/engine-and-sdk.md`, `[P]` on `research/packaging-and-workers.md`, `[V]` on `research/versions.md`, `[B]` on `research/builder-review.md`, `[R]` on `research/rust-architecture.md`, `[G]` on `research/postgres-19.md`, and `[I]` on `research/build-input.md`.

## [01]-[FORM]

One engine holds all logic. Each language gets a declaring package whose definition writes one document for that engine, a typed reading of each app's variables in that language, and a worker library for code that runs inside an app:

```mermaid
flowchart TB
    subgraph languages["Per language, generated or thin"]
        declaring["Declaring package: kernel by hand, builders generated"]
        reading["Typed reading per app: names, read from environment variables"]
        worker["Worker library: builder, dispatch, cancellation"]
    end
    subgraph rust["Written once, in Rust"]
        types["Types: every shape a consumer can state"]
        engine["Engine: resolve, plan, apply, build, lifetimes, operations"]
        store["Store: state, history, credentials, locks, root key"]
        core["Worker core: polling, leases, retry, acknowledgment, shutdown"]
    end
    subgraph tools["Programs the engine fetches and drives"]
        tofu["OpenTofu, for vendor resources"]
        guest["Lima, for Docker on a Mac"]
        tailnet["tailscaled, for a private network"]
    end
    types -->|generates builders| declaring
    declaring -->|one printed document| engine
    declaring -->|names and types| reading
    core -->|native binding| worker
    engine --> store
    engine --> tofu
    engine --> guest
    engine --> tailnet
    engine --> docker["Docker Engine API"]
    engine --> machines["Machines, over SSH"]
    engine --> cluster["K3s, under cluster scheduling"]
```

Each language integration is thin:
- The declaring package is a small hand-written kernel and generated plain-data builders
- App code reads environment variables, with names typed in its own language
- The worker binding is the one place with per-language code: calling handlers, limiting concurrency, and cancelling, in that language's own way
- That binding sits over a core that holds polling, retry, and leases

Why this form, against the others real projects use `[E]`:

| [INDEX] | [FORM]                                            | [USED_BY]              | [VERDICT_HERE]                                                                                            |
| :-----: | :------------------------------------------------ | :--------------------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | Engine, schema, generated packages                | Pulumi, Dagger, Aspire | Chosen: logic sits in the engine, and a package of one language needs none                                |
|  [02]   | Live protocol between a definition and its engine | Pulumi, Aspire         | Refused for declaring: those definitions pass handles and callbacks, and a declaration here is plain data |
|  [03]   | Program that writes one document                  | AWS CDK, synthesizing  | Chosen for declaring: nothing stays open between a definition and the engine                              |
|  [04]   | Library carried by a host                         | AWS CDK through jsii   | Refused: every language needs Node underneath, and imports are slow                                       |
|  [05]   | Native core bound in process                      | Temporal, Encore       | Chosen for the worker library alone, where code runs inside an app                                        |
|  [06]   | Library in one language                           | SST, Alchemy           | Refused: other languages get nothing, or a second implementation                                          |
|  [07]   | WebAssembly component                             | None read              | Refused: no subprocess, and no .NET host exists                                                           |

Rows [02] and [03] rest on pages outside `[E]`: Pulumi's language host sends registrations while a program runs, and a CDK app runs and is synthesized into templates — <https://www.pulumi.com/docs/iac/concepts/how-pulumi-works/>, <https://docs.aws.amazon.com/cdk/v2/guide/apps.html>

Forms [01], [03], and [05] meet in one Rust workspace. An engine as a separate program suits declaring and acting, where a consumer's program runs briefly and Docker, SSH, and vendor APIs do the work. A core bound into a process suits workers, where code runs for as long as an app does and a second program beside each app would be a burden.

"The engine" is the word of every file for that program. Its binary is `zirbana`, built by the package `zirbana-cli` in `crates/cli`, as Typst, Wasmtime, SQLx, and Diesel build theirs, since the package `zirbana` is the Rust development package of `DESIGN.md` decision [393], and `engine` names libraries `[R]`.

## [02]-[ENGINE]

### [02.1]-[STAGES]

Stages a document passes through, each one a crate or a module of the binary with one job:

| [INDEX] | [STAGE]    | [CRATE]             | [TAKES]                   | [GIVES]                                       | [KNOWS_NOTHING_OF]             |
| :-----: | :--------- | :------------------ | :------------------------ | :-------------------------------------------- | :----------------------------- |
|  [01]   | Emit       | `cli`               | A definition file         | Document, printed by that file's own language | What a document means          |
|  [02]   | Check      | `cli`, with `types` | Document                  | Typed model, or errors by field               | Any real system                |
|  [03]   | Resolve    | `resolver`          | Model, catalog, providers | Concrete resources grouped into units         | How a resource is made real    |
|  [04]   | Plan       | `planner`           | Resources, live state     | Changes per unit, in order                    | Which language wrote the model |
|  [05]   | Apply      | `executor`          | Changes                   | Reality changed, and a record                 | Catalog and providers          |
|  [06]   | Operations | `cli`               | A name                    | A session, logs, or a new sandbox             | Declarations not yet applied   |
|  [07]   | Lifetimes  | `cli`               | Things with a stated end  | Removal at that end                           | What a thing is for            |

Resolve is where this product's value sits: defaults of each catalog member, choice of form per environment, placement on machines, and refusal of an option a form lacks. It is pure: same model in, same resources out, with no network call, and every rule of `DESIGN.md` is tested without a machine. `resolver` links no driver, and the compiler holds that. A part's version for that reason comes from the catalog of this release, never from a registry read, and a value that needs a machine fact (memory tuning of a part) is computed when its container starts.

Planning is apart from execution, as Omicron and Polars keep them `[R]`: `planner` takes live state as a value a driver read and names each change, a procedure among them, as data, and `executor` carries a plan out through drivers and looks each procedure up.

Emit runs for each command that starts from a definition: `plan`, `apply`, `up`, `emit`, `generate`, `exec`, `logs`, and `connect`. The engine keeps no copy of a document between commands, and an act by name finds its backend and its store by running the definition again. `sandbox`, a bare fixture, and `tend` run without a definition.

### [02.2]-[DRIVERS]

Drivers make resources real. Each one reads a live system and changes it, and `planner` compares what it read with what is wanted:

| [INDEX] | [DRIVER]     | [REACHES]                                        | [THROUGH]                                                                   | [RECORD_OF_WHAT_EXISTS]                                                           |
| :-----: | :----------- | :----------------------------------------------- | :-------------------------------------------------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | `docker`     | Containers, volumes, networks, images, builds    | Docker Engine API, on a local socket or `docker system dial-stdio` over SSH | Labels on each object                                                             |
|  [02]   | `machine`    | The baseline of a Linux host                     | SSH, one converge path                                                      | The files it writes, and what Docker, `id`, and Git report, read back on each run |
|  [03]   | `supervisor` | Daemons and timers on this computer or a machine | launchd property lists and systemd units it writes                          | Those files                                                                       |
|  [04]   | `vendor`     | Anything behind a vendor API                     | OpenTofu, driven as a program                                               | OpenTofu state, held by the store                                                 |
|  [05]   | `network`    | Machines on the backend's tailnet                | `tailscaled` in userspace mode, driven as a program                         | None                                                                              |
|  [06]   | `ssh`        | Every machine                                    | One SSH client, `russh`, shared by drivers [01] to [03]                     | None                                                                              |
|  [07]   | `git`        | The working tree of a consuming repository       | `gix`, in process, and `git daemon` to serve a snapshot                     | A snapshot ref                                                                    |

- Drivers [01] to [03] keep no second copy of reality: a live system is asked what exists, and labels and marked files say what this product owns
- Docker objects hold a project label, a config-hash label, and an image-digest label, which is Docker Compose's model `[B]`
- The config hash is taken over RFC 8785 bytes of the create request in place of Compose's Go encoding
- `planner` builds each create body, takes its config hash, and compares both with the labels driver [01] read, and driver [01] sends that body
- Driver [04] keeps a record, since no vendor API is certain to say which resources a backend owns, and OpenTofu keeps that record
- A machine's baseline under `scheduling: 'machine'` is fixed: Docker Engine, Git, the tailnet join, the product's `tend` timer, and daemon units this product writes
- Driver [02] installs Docker with Docker's own convenience script at a pinned version, and offers no general package or file management
- One SSH converge path serves rented and owned machines, and the baseline rises with each release of this product
- Cloud-init on a rented machine installs the access key and nothing else
- Driver [06] is one client for everything, since `bollard`'s own SSH route starts the system `ssh` program `[B]`
- The engine hands `bollard` a custom transport over a local Unix stream or, to a machine, `docker system dial-stdio` on a `russh` exec channel per request, naming the API version on each path
- Driver [03] writes property lists and units itself: the `service-manager` crate runs on the local host alone, uses the legacy `launchctl load`, and reads no drift `[B]`
- `planner` gives the bytes of each property list and unit, property lists through `quick-xml`'s writer since `plist` requires `time`, and driver [03] writes the files
- Driver [03] writes the `tend` timer and the backup timer of each stateful instance
- Driver [01] builds an image from a multi-stage Dockerfile the engine generates in memory, and no consumer writes a build file
- Each build runs as a quiet call of Docker's build API or through `docker buildx` driven as a helper, as phase [07] decides under decision [394]
- Driver [07] reads a working tree and writes its snapshot as one Git tree object, limited by pathspecs to the paths builds need, and it touches no index, branch, or stash of a user `[I]`
- Driver [07] writes the ref `refs/zirbana/snapshots/<tree>` and serves the repository on a loopback port with `git daemon`, and a machine's daemon reaches that port through an SSH remote forward `[I]`
- `gix` writes that snapshot, since `git2` runs no external filter and the `ignore` crate drops tracked files that match an ignore pattern `[I]`
- Driver [01] reads an app's paths in `docker/context.rs`, "context" being Docker's word, and its build request holds the Dockerfile alone, since the builder fetches the snapshot with Git `[I]`
- A pnpm or Cargo closure is read from the snapshot's manifests and lockfile, and a uv or .NET closure by that tool's own command in a container of that base, kept under the tree ids of those manifests `[I]`
- Under `'machine'` an app image reaches a machine through a registry on the deploying computer, tunnelled by an SSH remote forward
- Drivers implement the traits of procedures that `types` defines, against which each form of a catalog member writes its backup, restore, and upgrade, and hold each form's share procedure, chosen by a `match` over its member form with no trait (`DESIGN.md` decision [461])
- A cluster driver joins this table at step [08] of section 08: it reaches K3s through the Kubernetes API, and cluster objects are its record
- No cluster module exists before that step: the word sits in `types`, and a plan refuses it by name

### [02.3]-[STORE]

Stored state has one owner, the `store` crate:

| [INDEX] | [STORED]                        | [WHY_NO_LIVE_SYSTEM_ANSWERS]                                           |
| :-----: | :------------------------------ | :--------------------------------------------------------------------- |
|  [01]   | OpenTofu state, per unit        | No vendor API says which resources a backend owns                      |
|  [02]   | History                         | Retired marks, held majors, and which unit was applied at which commit |
|  [03]   | Generated credentials of a part | A live system must never hand one out                                  |
|  [04]   | One engine lock per unit        | Two runs at once must be refused                                       |
|  [05]   | One root key                    | Everything the bucket form holds is encrypted with it                  |

- One interface has two forms: files under the user's home, and one S3-compatible bucket
- The file form serves `local` alone
- Any environment with machines keeps stored state in a bucket at the backend's object storage form (`DESIGN.md` decision [620]), since a CI run that applies on merge holds no file from a person's home
- The root key sits in the secret store
- The engine's lock per unit is the one lock, taken by a conditional write (`If-None-Match`) on the bucket, and a store whose bucket answers that write with neither 200 nor 412, as B2 answers 501, is refused at planning by name (`DESIGN.md` decision [548])
- What is read live and what is stored: Docker objects, daemons, shares, and cluster objects are read from the systems that hold them, and vendor resources and secrets are stored
- A container's expiry is no part of the store: `DESIGN.md` section 11 states where it sits

### [02.4]-[OPENTOFU]

OpenTofu sits beneath the vendor driver alone:
- Engine writes Terraform JSON for one unit, runs `tofu` with JSON output, and reads its plan and result as data `[E]`
- `tofu` runs with a local backend in a work folder: the engine copies a unit's state from the store, runs, and copies it back, which is SST's pull, run, push around Pulumi `[B]`
- That run sits under the engine's own lock, and `tofu` takes none
- No person reads or writes a Terraform file, as decision [06] of `DESIGN.md` section 16 states for every tool file
- Each file of `providers` maps one vendor's typed values to that vendor's Terraform provider, and pins that provider's version and lock hashes
- A vendor's credential is read from the secret store under the variable names its provider reads (`DIGITALOCEAN_TOKEN`) and passed to `tofu` under them
- A rented machine is such a resource, created and destroyed through its vendor's provider
- Values of one unit reach the next as known values, which meets OpenTofu's limit on provider settings unknown before apply `[E]`
- State encryption is off until configured `[E]`, and the engine passes a key provider on every run, fed by the store's root key
- Containers and daemons never pass through OpenTofu: their live systems answer what exists, and a second record would drift from them

## [03]-[HELPER_PROGRAMS]

Rust is the engine's language, and some things exist only as programs in another one. Each such thing is a separate program that one driver stands on, never linked into the engine and never rewritten:

| [INDEX] | [PROGRAM]    | [WRITTEN_IN] | [DOES]                                    | [SITS_IN]                          | [ADAPTER_SPEAKS]              |
| :-----: | :----------- | :----------- | :---------------------------------------- | :--------------------------------- | :---------------------------- |
|  [01]   | `tofu`       | Go           | Plan, state, and every vendor provider    | `drivers`, `vendor/tofu.rs`        | JSON files in, JSON lines out |
|  [02]   | `limactl`    | Go           | Linux guest that runs Docker on a Mac     | `drivers`, `docker/guest.rs`       | Arguments and exit codes      |
|  [03]   | `tailscaled` | Go           | Joins a private network in userspace mode | `drivers`, `network/tailscaled.rs` | Arguments and exit codes      |
|  [04]   | Own helper   | Any          | A library with no program of its own      | The driver that needs it           | JSON-RPC over stdio           |

- A process boundary is how serious projects join languages: Terraform and Pulumi providers and language servers are separate programs `[E]`
- Linking Go or C++ into a Rust binary through a C header works, and it costs one runtime inside another and a harder build for each platform
- One module of `drivers`, `fetch`, fetches each program on first need at a pinned version with a checked hash, into the engine's own folder, with no tool manager of a consumer involved
- Lima alone runs the guest from a file the engine writes, with no `docker` client and no Docker context on the Mac `[B]`
- Row [04] is the route for anything that exists only as a library: a small program in that library's language, built and released from this repository
- The engine's own Linux binary is fetched the same way when a Mac deploys, as section 04.3 states
- Tools of a catalog member are no helper programs: the structure-diff tool, the backup tool, and the pooler of PostgreSQL sit in that member's image `[G]`
- `git` is no fetched helper: the `git` driver writes a snapshot in process through `gix`, and no `git` program runs
- The engine runs `git daemon` to serve a snapshot, since `gix` has no server side, and it is a program of Git itself that the deploying computer holds, never fetched `[I]`
- `uv` and `dotnet` are no helper programs and are never fetched: each runs in a container of its base to read an app's closure, and no tool of an app is needed on the deploying computer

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
    engine -->|writers of codegen| generated["Code an app reads, never committed"]
```

- Shapes that `catalog` or `providers` must name sit in `types`: names, identities, `keep`, lifetimes, measures, refusals
- Each member, base, and vendor owns its option types in `catalog` and `providers`
- `document` holds the document type, every other shape it holds, and each slot as a plain enum of its forms
- Engine and schema cannot disagree, since they are the same types
- `zirbana.schema.json` is the interface description every generator reads, derived from the Rust types by schemars with `extend` annotations
- It states, per builder: its name, the module that holds it (`zirbana/digitalocean`), its positional fields, which fields are references to which kind, closed sets, defaults, the forms that support each option, and the outputs a member gives an accessor
- A vendor's module `zirbana/<vendor>` is a vendor object in TypeScript, a module the root re-exports in Python, and a static class in C#
- A data-shape schema alone has no place for those, and Pulumi's package schema and Dagger's are purpose-built descriptions for the same reason `[B]`
- It sits at the repository root under its product's name, as `uv.schema.json` and `ruff.schema.json` do `[R]`
- `cargo xtask` writes it, with a check mode in CI, and a change to it is a visible change in review
- A declaring package has two parts: a kernel written by hand, and builders generated from that description
- The kernel holds the value and reference model, printing the document, starting the engine, the fixture client, and act calls, in a few hundred lines
- Generated builders are committed inside each package's source, apart from hand-written files, and checked in CI, as Dagger, Biome, and oxc commit theirs `[B]`
- Each generated file has a header comment and is marked `linguist-generated` `[R]`
- No template holds logic, and no general client generator is used, since a consumer writes builders (`postgres({...})`) and no such generator writes those `[E]`
- Writers of the file an app reads take one record per app that the binary builds from a resolved document, and no build of an app runs the definition

Declaring is built for TypeScript first. Decision [27] of `BRIEF.md` records that order. What the first build holds so that a later language costs a kernel and a generator target:

| [INDEX] | [HELD_FROM_THE_FIRST_BUILD]                                                      | [KEEPS_OUT]                                       |
| :-----: | :------------------------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | A schema version field in every document                                         | A document no engine can date                     |
|  [02]   | Golden documents, definition to document, as the test contract                   | A second language that prints something else      |
|  [03]   | No function and no generic trick that carries meaning in a document              | A shape only TypeScript can state                 |
|  [04]   | Python builders, generated and unpublished, printing every golden document in CI | TypeScript habits found only when Python is built |

Golden documents are data under `tests/fixtures`, one folder per case holding a definition and the document it must print as plain JSON, written by hand from these specs. The engine's tests compare what `emit` prints with that file, and each language prints every one through its own test runner. Python and C# declaring follow TypeScript, and Rust declaring comes fourth.

### [04.2]-[DEFINITION]

How a definition runs, with no host for any language inside the engine:

| [INDEX] | [LANGUAGE] | [A_CONSUMER_RUNS]        | [WHAT_RUNS_THE_FILE]                                                                                 |
| :-----: | :--------- | :----------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | `npx zirbana plan`       | Node on `PATH`, started by the engine with the package's runner `zirbana/definition` on `backend.ts` |
|  [02]   | Python     | `uv run zirbana plan`    | `python3` on `PATH`, started by the engine as `python3 -m zirbana.definition backend.py`             |
|  [03]   | C#         | `dotnet backend.cs plan` | .NET runs `backend.cs` as one file, and `Zirbana` starts the engine it holds                         |
|  [04]   | Any        | `zirbana logs <name>`    | The same: a command that starts from a definition emits again                                        |

- A definition is a module whose backend value its declaring package's runner writes as `document.json` into a folder the engine names in `ZIRBANA_OUTDIR`, and the engine reads it after the definition exits 0, so what a definition prints never reaches it
- Beside it the runner writes `written.json`, a map from a document path to the file and line of the writer's source that wrote it, and a refusal of a path names the nearest one that map holds, and a refusal of a relation the record that holds its subject (`DESIGN.md` decision [451]); a runtime that writes no map gets the refusal's sentence alone
- A TypeScript definition's backend is its default export, and a Python definition's is the one module-level value `backend(...)` returned; neither calls `emit`
- A folder holds `backend.ts` or `backend.py`, and both is refused
- The engine prints a document unchanged once its shape accepts it, and tells failures apart by exit status: no definition 66, an unreadable one 77, a folder in its place 74, a runtime not startable 69, a definition that fails or writes no document 78, a refused document 65
- A reader that closes stdout early ends any command as a success, and any other failed write exits by its `io::Error`
- What a definition itself writes to stdout goes to stderr
- `zirbana emit` prints that same document for tests and for CI
- Declaring needs no live protocol, since a declaration is plain data and passes no handle or callback
- A call of an act from a declaring package starts the engine with arguments and reads JSON back
- Fixtures and ephemeral things are cleaned up by one detached engine process per user, speaking JSON-RPC 2.0 one message per line `[E]`
- That process listens on a Unix socket in the engine's folder
- A declaring package starts an engine child, `zirbana session attach`, which holds the connection and speaks the same form over its stdio
- That process is keyed by engine version, counts connections per session label, removes by label after the last closes, and exits when idle
- Commands `session serve` and `session attach` of the binary are that process, over the label and counts of `planner::session`, and Testcontainers' Ryuk and Aspire's detached orchestrator are its precedent `[B]`
- Engine serves its operations to agents as MCP tools, each request alone
- Revision 2026-07-28 of the Model Context Protocol is stateless: no `initialize` handshake, `server/discover` required, and logs to stderr `[V]`
- Node strips types from a project's own files and refuses files under `node_modules`, and a declaring package is published as JavaScript with type declarations
- A definition file holds erasable syntax alone `[E]`, and a closed set of words is a union a writer passes as text, never an `enum`
- `backend.cs` names `Zirbana` and its version on its first line, since a one-file program has no project file
- `Zirbana` includes `build/Zirbana.props` with static usings, and a one-file definition compiles with no `using` line `[B]`

### [04.3]-[PACKAGES]

Two packages per language, named by role, as decision [32] of `BRIEF.md` records:

| [INDEX] | [PACKAGE]                    | [NAMED]                                                                     | [HOLDS]                               | [DEPENDENCY_OF]                                   |
| :-----: | :--------------------------- | :-------------------------------------------------------------------------- | :------------------------------------ | :------------------------------------------------ |
|  [01]   | Declaring                    | `zirbana` on npm and PyPI, `Zirbana` on NuGet                               | Declaring, test fixtures, CLI, engine | A repository's root, for development              |
|  [02]   | Worker                       | `@zirbana/worker`, `zirbana-worker` on PyPI and crates.io, `Zirbana.Worker` | Worker builder, sending, native core  | An app that receives or sends work, in production |
|  [03]   | Engine, per platform         | `@zirbana/cli-<platform>` on npm                                            | One engine binary                     | `zirbana`, and never named by a consumer          |
|  [04]   | Worker binding, per platform | `@zirbana/worker-<platform>` on npm                                         | One native library                    | `@zirbana/worker`, and never named by a consumer  |

How the engine binary arrives through each registry `[B]`:

| [INDEX] | [REGISTRY] | [BINARY_ARRIVES_AS]                                                                            | [COMMAND]                                           | [LIBRARY_FINDS_IT_BY]               | [PRECEDENT]                        |
| :-----: | :--------- | :--------------------------------------------------------------------------------------------- | :-------------------------------------------------- | :---------------------------------- | :--------------------------------- |
|  [01]   | npm        | Exact-version per-platform `optionalDependencies`, with `os` and `cpu` fields alone            | `bin` launcher of `zirbana`, run as `npx zirbana`   | Resolving the platform package      | SST, Biome                         |
|  [02]   | PyPI       | One platform wheel, the binary under `<name>.data/scripts/` through maturin `bindings = "bin"` | The script itself, run as `uv run zirbana`          | The scripts path of its environment | uv                                 |
|  [03]   | NuGet      | `runtimes/{rid}/native/` inside `Zirbana`, an ordinary library package                         | None: a definition runs as `dotnet backend.cs plan` | `AppContext.BaseDirectory`          | `Selenium.WebDriver`, `Temporalio` |

- Apps with no workers add no production dependency, and the project file of such a C# app names nothing of this product
- No install script runs, since pnpm and Bun refuse them by default `[E]`
- One package with subpaths would bring that engine binary into every production image, since per-platform optional dependencies install with whatever imports them
- NuGet refuses a tool package as a reference, and no .NET tool package exists here: `Zirbana` holds the engine as `Selenium.WebDriver` holds its Rust tool
- Engine platform packages are three: macOS arm64, and Linux x64 and arm64, each one static musl build that runs on any libc
- crates.io refuses a `.crate` over 10 MB, so the engine's three binaries publish as three crates, and a Rust test finds the engine on `PATH` until phase [08] publishes them (`DESIGN.md` decision [505])
- npm and pnpm skip in silence a package that states `libc` of `musl` on a glibc host, so an engine package states no `libc`
- Worker platform packages are five, in napi-rs spelling: `darwin-arm64`, `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`
- Per-platform packages are release output, and no source folder holds them
- `@zirbana/worker` states no `engines`, and the worker wheel is one per platform, built at `abi3t-py315` and tagged `cp315-abi3.abi3t`, which CPython 3.15 and its free-threaded build both load (`DESIGN.md` decision [642])
- Both Python packages state `requires-python = ">=3.15"`
- `zirbana` on PyPI and NuGet is published early as CLI, engine, and fixtures, before it holds declaring
- `Zirbana` on NuGet holds the engine of every runtime identifier, and a build copies each into its consumer's output
- npm and PyPI packages on a Mac hold the Mac binary alone
- For a machine, the deploying computer fetches the sibling Linux platform package, checks its registry integrity hash, and copies the binary over SSH
- Peers that split one manifest this way: Prisma, Drizzle, Trigger.dev, and Dagster `[P]`
- Temporal names its packages by role, and `-runtime` as a name appears in compilers and code generators alone `[P]`
- `-sdk` names the in-app library on npm, PyPI, and crates.io, and `Sdk` names a build-time package on NuGet `[P]`, and these files say declaring package and worker library

### [04.4]-[RELEASE]

One version serves every package:
- The Cargo workspace version is the source
- maturin reads it for both Python packages, and locking them needs Cargo
- `cargo xtask write` writes it into `Directory.Build.props` for .NET once the first .NET project enters, and `check` compares that file byte for byte
- One task writes it into the other manifests
- Per-platform packages publish before the packages that name them
- Per-platform packaging is this repository's own matrix job, and no release tool's configuration is carried
- `zirbana-worker`, the Rust fixture package `zirbana` of `DESIGN.md` decision [393], and the engine's platform crates of decision [505] publish to crates.io under the MIT license of the repository's `LICENSE`, which `[workspace.package]` and that crate's manifest state in the commit that first publishes it, since Cargo's lints refuse a workspace field no member inherits
- Every other crate states `publish = false`

## [05]-[WORKER_LIBRARY]

Code inside an app cannot be a declaration, and it has a library of its own. Its core is Rust, bound into each language as a native library, as Temporal binds one core under each of its SDKs `[E]`:

| [INDEX] | [LAYER]         | [WRITTEN]                        | [HOLDS]                                                                                     |
| :-----: | :-------------- | :------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Core            | Once, in crate `worker`          | Poll and complete on serialized messages, leases, acknowledgment, the stores, and decisions |
|  [02]   | Rust API        | Once, in crate `worker`          | Typed queues, closures, and concurrency for a Rust program, over the core                   |
|  [03]   | C interface     | Once, in crate `worker-c`        | The core for .NET and any other caller of a C interface                                     |
|  [04]   | Binding         | Per language, beside its package | Node-API for Node, PyO3 for Python, and the C interface for .NET                            |
|  [05]   | Idiomatic layer | Per language                     | Builder, dispatch, concurrency primitives, cancellation, sending, the trace span            |

- The core and the Rust API over it are modules of one crate, `worker`, since no direction of use separates them, where Temporal and Apalis publish the two apart `[R]`
- Every binding uses the core's serialized interface alone
- The core does its own I/O, as Temporal's does `[P]`
- Decisions (retry and backoff, lease schedule, dead-lettering, cron arithmetic, shutdown order) are one module of the core with no I/O, no clock, and no async runtime, tested alone
- Stores are modules of the core: `postgres`, the work schema of `DESIGN.md` decision [560], behind a Cargo feature, and `memory` with none
- A store is called a store, and "driver" names an engine crate alone
- One C interface crate serves every caller of a C interface, as Temporal's C bridge does `[B]`
- The Node and Python binding crates sit beside their language packages: a folder holds a `Cargo.toml` and that language's manifest, with Rust in `src` and the language's source in a sibling folder, as oxc, Turso, Temporal, and Polars keep theirs `[B]`
- Nothing here depends on the engine: a program with no backend uses workers alone
- Layers [04] and [05] are all a new language costs

The binding contract is defined once, as serialized messages, each one JSON value:

| [INDEX] | [MESSAGE]   | [HOLDS]                                                                                                                                              |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Envelope    | The store's own row (id as text, delivery, attempt, enqueued time, headers) and its payload as JSON                                                  |
|  [02]   | Poll result | Work to a poll stating `{ "lease": true }`, a cancel with its reason (`timeout` or `shutdown`), or a shutdown                                        |
|  [03]   | Complete    | The work's id and delivery, and completed, retry after a delay, or failed without retry                                                              |
|  [04]   | Send        | A payload with a dedup key, a delay, and headers its language's layer fills                                                                          |
|  [05]   | Shutdown    | Two phases, with a grace period between them, sent as `{ "grace": <text> }`                                                                          |
|  [06]   | Worker      | `source` as its link, `timeout` as stated text, and `retry` as `{ attempts, cap }`, one per worker a binding opens                                   |
|  [07]   | Calls       | `{ step }`, `{ sleep }`, `{ wait }`, `{ emit }`, and `{ key }` of a running handler, each answered by its call's result (`DESIGN.md` decision [640]) |

- Cancellation and shutdown reach a language through the one poll a binding keeps open, as Temporal's activity task does `[B]`, and the core's task per worker renews and cancels whether or not a binding polls (`DESIGN.md` decision [639])
- Handlers receive a context of id, delivery, and attempt, and attempt counts its job's leases that no sleep or wait ended (`DESIGN.md` decision [95])
- Lease renewal stops when a handler's `timeout` passes, and the old handler can still be running
- Dispatch, concurrency primitives, and cancellation belong to each language, and `timeout` is cooperative
- The envelope holds `traceparent` in its headers, and each language's layer opens the span through its own OpenTelemetry API
- The core exports no spans, since a span the core exported could not parent a handler's own
- `send` goes through the core, and with the default store it is also one public SQL function `[G]`
- The engine installs a queue's SQL in a backend, and the library's `install` call in a program with no backend
- One tokio runtime serves one process
- Each language's `run` listens for `TERM` and `INT` and asks the core to shut down, the Rust API's in module `run` of `worker` among them, and the core a binding calls installs no signal handler

Which runtimes that core reaches `[P]`:

| [INDEX] | [RUNTIME]     | [ROUTE]                                               | [STANDING]                                                          |
| :-----: | :------------ | :---------------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Node, Bun     | Node-API                                              | In the first build                                                  |
|  [02]   | Python        | PyO3                                                  | In the first build                                                  |
|  [03]   | .NET          | The C interface                                       | In the first build                                                  |
|  [04]   | Rust          | The `worker` crate                                    | In the first build                                                  |
|  [05]   | Ruby          | A native binding, by the same route                   | Later                                                               |
|  [06]   | Deno          | None                                                  | No target: its runtime development ends, announced 2026-10-09 `[V]` |
|  [07]   | Go            | The C interface through purego, or a WebAssembly host | Not promised                                                        |
|  [08]   | Java          | None: both precedents wrote Java separately           | Not promised                                                        |
|  [09]   | Edge runtimes | None: they forbid native modules                      | Not promised                                                        |

Running a worker as a vendor's function is outside the first spec, by decision [34] of `BRIEF.md`: the worker library is for self-hosted backends and for general worker creation in any program.

The worker library is a track of its own that needs no engine: its decisions and memory store beside step [01] of section 08, then its other stores, the Rust API, and the Node, Python, and .NET bindings beside steps [02] to [04].

## [06]-[REPOSITORY]

One repository, one Cargo workspace, one version. It is a single product released as one. No workspace tool (Nx, Turbo, Bazel) sits above Cargo: each language's own tool builds its packages. Every name below is an ordinary one that named Rust projects use, as `[R]` records from 31 repositories.

### [06.1]-[TREE]

```text
zirbana
├── crates
│   ├── types           # names, identities, keep, lifetimes, measures, refusals, and the traits of procedures
│   ├── resolver        # model to resources: defaults, forms, placement, refusals; pure
│   ├── planner         # units, ordering, wanted against live
│   ├── executor        # apply: carries out a plan through drivers, looks up procedures
│   ├── drivers         # docker, machine, supervisor, vendor, network, ssh, git: a folder each, and fetch
│   ├── catalog         # one folder per category, one file per member until its second form; bases
│   ├── providers       # one file per vendor: typed vendor values to provider resources
│   ├── document        # the document type, its slots over catalog and providers, and decode
│   ├── store           # everything stored: OpenTofu state, history, credentials, locks, root key
│   ├── codegen         # per language: builders of a declaring package, code an app reads
│   ├── cli             # the binary zirbana-cli: src/commands, then check, mcp, and lifetimes as each gains code
│   ├── worker          # poll and complete on serialized messages, stores, decisions, the Rust API; published
│   └── worker-c        # the C interface over worker
├── packages
│   ├── javascript      # zirbana, worker (with its Node-API binding crate: Cargo.toml, src, src-js)
│   ├── python          # zirbana, worker (with its PyO3 binding crate: Cargo.toml, src, python)
│   └── dotnet          # Zirbana, Zirbana.Worker
├── tests               # one Cargo package; fixtures holds golden documents
├── live-tests          # one Cargo package against real Docker and real machines
├── xtask               # codegen and checks that need the Rust types
├── docs
├── zirbana.schema.json # generated, committed, checked in CI
├── Cargo.toml  Cargo.lock  rust-toolchain.toml  rustfmt.toml  clippy.toml  deny.toml  .cargo/config.toml
├── mise.toml           # runtimes and tasks
├── package.json  pnpm-workspace.yaml  pnpm-lock.yaml
└── pyproject.toml  uv.lock
```

The tree is the repository's whole form, and a crate or package enters it with its first reader, in the phase of `STANDARD.md` section 06 that brings that reader: `executor` in phase [05], `store` in phase [06], `Zirbana` of `packages/dotnet` in phase [08], and `worker-c`, the Node and Python binding crates, and `Zirbana.Worker` in phase [W3].

What each crate holds, and whose name and boundary it follows `[R]`:

| [INDEX] | [CRATE]     | [HOLDS]                                                                                                                                                               | [PRECEDENT]                                                                   |
| :-----: | :---------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------- |
|  [01]   | `types`     | What `catalog` and `providers` must name: names, identities, `keep`, lifetimes, measures, refusals, and the traits that lower crates implement and higher crates call | `uv-types`, `restate-types`, Omicron `nexus-types`                            |
|  [02]   | `resolver`  | Model to resources, pure                                                                                                                                              | `uv-resolver`, `biome_resolver`, `rolldown_resolver`                          |
|  [03]   | `planner`   | Units, ordering, wanted against live                                                                                                                                  | Omicron `nexus-reconfigurator-planning`, `polars-plan`                        |
|  [04]   | `executor`  | Apply through drivers                                                                                                                                                 | Omicron `nexus-reconfigurator-execution`, `polars-mem-engine`                 |
|  [05]   | `drivers`   | A folder per driver, the program a driver stands on inside that folder, and `fetch`                                                                                   | Vector `sinks`, `restate-metadata-providers`, diesel                          |
|  [06]   | `catalog`   | Category folder, a member as one file until its second form, and `bases` with one module per base                                                                     | Biome and oxc rules, testcontainers-modules, nixpacks `providers/<lang>.rs`   |
|  [07]   | `providers` | One file per vendor, with that provider's version and lock hashes                                                                                                     | `restate-metadata-providers`, nixpacks `providers`, OpenTofu's own term       |
|  [08]   | `store`     | Everything stored                                                                                                                                                     | `restate-metadata-store`, `uv-state`, Omicron `ledger`                        |
|  [09]   | `codegen`   | Builder generator, and writers of code an app reads, per language                                                                                                     | `uniffi_bindgen`, `typeshare-core`                                            |
|  [10]   | `cli`       | The binary package `zirbana-cli`, `[[bin]] name = "zirbana"`, with one file per command under `src/commands`                                                          | `typst-cli`, `wasmtime-cli`, `sqlx-cli`, `diesel_cli`                         |
|  [11]   | `worker`    | What every binding uses, and the Rust API over it                                                                                                                     | `temporalio-sdk`, `apalis`                                                    |
|  [12]   | `worker-c`  | The C interface                                                                                                                                                       | `temporalio-sdk-core-c-bridge`, `bitwarden-c`                                 |
|  [13]   | `document`  | The document type, a plain enum per slot over the option types of `catalog` and `providers`, and decode with each failure at its field                                | Biome `biome_configuration`, `rspack_binding_api`, Rolldown's binding options |

- A crate's folder drops the product's prefix and its package keeps it (`crates/types` is `zirbana-types`), as Restate and Temporal name theirs, and the binary is `zirbana` of the package `zirbana-cli` in `crates/cli`
- A consumer's kind stays Vendor, and the crate is `providers`: in Rust "vendor" means vendored source
- "Driver" is the infrastructure ecosystem's own word (Docker, Nomad), and "catalog" is platform engineering's word for a set of ready parts
- A catalog member is one file (`relational_database/postgres.rs`) until it has a second form, and then a folder with one file per form, named by the value that selects it: `machine`, `cluster`, or a vendor's name
- A product that fills two categories keeps what both members share, its pin and image, in one module both read, as Vector keeps `kafka.rs` beside `sources/kafka` and `sinks/kafka`
- Category folders are named for the rows of `DESIGN.md` section 06.1, with `queue` and `stream` as two categories
- Each base (`node`, `python`, `dotnet`, `rust`, `files`) owns its option types in `catalog/src/bases.rs`
- A base becomes a module of `catalog/bases` with its pin file and its Dockerfile generator when those enter
- `packages` is the ordinary folder for language packages (Biome, Rolldown, Rspack, Temporal's TypeScript SDK), and `javascript` is Turso's folder name
- `tests/fixtures` holds golden documents, and `live-tests` is apart and outside the default build, as Omicron keeps its own, the gate running its `here::` cases alone, which reach nothing outside their process

### [06.2]-[TOOLS_AND_TASKS]

- The workspace has a virtual root manifest with `resolver = "3"`, `[workspace.package]`, and an internal crate in `[workspace.dependencies]` once a crate uses it
- `[workspace.lints.rust]` and `[workspace.lints.clippy]` are filled, as all 24 projects read that have the table fill it `[R]`
- `default-members` leaves out `live-tests` and each binding crate once it enters, and a root `cargo check` needs no Python
- `rust-toolchain.toml` holds an exact Rust channel, its components, and the release targets
- `mise.toml` holds Node, pnpm, Python, uv, and .NET, and it pins no OpenTofu: tests use the engine's fetched copy
- Both pin this repository's own tools, and no consumer meets either
- `cargo xtask` does the work that needs the Rust types: `zirbana.schema.json` and generated source, each with a check mode
- `mise run gate` runs every check a change passes before it lands, and `STANDARD.md` states each one
- `mise` tasks drive pnpm, uv, maturin, and dotnet, as Temporal's sdk-dotnet does `[B]`
- The pnpm and uv workspaces sit at the repository root beside their lockfiles, as Biome, Rolldown, oxc, and Rspack keep pnpm's `[B]` and Turso and pydantic keep uv's `[R]`
- Both Python packages build with maturin: `bindings = "bin"` for `zirbana`, and `bindings = "pyo3"` for the worker, stated once its binding exists
- Each tool's own lockfile is committed, since this repository builds a binary: `Cargo.lock`, `pnpm-lock.yaml`, and `uv.lock`
- Precedent: Biome runs `just` with `xtask` crates for codegen, Restate's `xtask` writes its config schema and docs, and Temporal's sdk-dotnet runs mise tasks `[B]`
- The repository holds its MIT `LICENSE` and no release tool's configuration
- `deny.toml` states which crate may name which dependency, and section 06.3 is a check

### [06.3]-[CRATE_DIRECTIONS]

Which crate may use which in the engine its phases build. A crate boundary exists where this direction must hold. Cargo builds the edges the manifests declare, the gate holds each direct edge against `deny.toml` and the resolved graph against the direction tests of `tests/src/metrics.rs`, and an edge drawn here that no manifest declares yet grants nothing until its `deny.toml` row enters with the manifest row that makes it:

```mermaid
flowchart BT
    types["types"]
    resolver["resolver"] --> types
    catalog["catalog"] --> types
    providers["providers"] --> types
    resolver --> catalog
    resolver --> providers
    document["document"] --> types
    document --> catalog
    document --> providers
    resolver --> document
    planner["planner"] --> types
    planner --> resolver
    planner --> catalog
    planner --> document
    executor["executor"] --> types
    executor --> planner
    store["store"] --> types
    drivers["drivers"] --> types
    drivers --> store
    drivers --> planner
    drivers --> document
    drivers --> catalog
    codegen["codegen"] --> types
    codegen --> catalog
    cli["zirbana-cli, the binary"] --> resolver
    cli --> executor
    cli --> drivers
    cli --> codegen
    c["worker-c"] --> worker["worker"]
    node["Node-API binding"] --> worker
    python["PyO3 binding"] --> worker
```

- `zirbana-cli` uses every engine crate, and the diagram draws its direct edges to the top of each chain
- The traits of procedures sit in `types`, the low crate, as `uv-types` and OpenDAL's core hold theirs: `drivers` implement them, forms in `catalog` are written against them, and `executor` calls them, the share procedure excepted, which takes no trait (`DESIGN.md` decision [461]) `[R]`
- `types`, `document`, `resolver`, `planner`, `catalog`, `providers`, and `codegen` reach no crate that does I/O, directly or through another, which a test of the `tests` package checks over the resolved graph
- A plan names a procedure as data, and `executor` looks it up
- `planner` takes the resources `resolver` gives and live state as values
- `planner` holds Docker's request bodies through `bollard-stubs`, the models crate `bollard` re-exports, at the exact release `bollard` pins
- `kube-core` holds `k8s-openapi` apart from `kube-client` the same way, and Omicron holds sled-agent's types apart from its client `[R]`
- `drivers` alone names `bollard`, beside the trials of `live-tests`
- `executor` hands each change of the plan to `drivers` as the planner's own value, whose Docker bodies are `bollard`'s models by re-export, and `drivers` turns it into its calls
- `codegen` reads the interface description for builders and one record per app for each app's file, so it names `types` and `catalog`, whose `Category`, `Member`, and `Property` a writer branches on
- `xtask` derives the interface description: `xtask` uses `codegen`, `document`, which names each crate that owns option types, and `types`, whose `read` decodes a package's manifest
- No worker crate uses an engine crate and the reverse, the `tests` package may use both, and `live-tests` alone uses a worker crate and `drivers`, so a store is tested on real Docker

### [06.4]-[RULES]

Rules that keep it from becoming what `research/rasm-audit.md` describes:

| [INDEX] | [RULE]                                                                                                             | [PREVENTS]                                       |
| :-----: | :----------------------------------------------------------------------------------------------------------------- | :----------------------------------------------- |
|  [01]   | A crate exists for a direction of use, and a module for everything else                                            | Dozens of crates with no boundary to defend      |
|  [02]   | One vendor, one base, one command: one file. One member, one driver: one folder, with files grouped by concern     | A file that grows with every addition            |
|  [03]   | Adding a member or vendor edits its own files and one list, and owns its option types                              | Changes that touch engine code for each new part |
|  [04]   | `resolver` is pure, and only a driver reaches a real system                                                        | Rules that can only be tested against a machine  |
|  [05]   | No worker crate uses an engine crate, and no engine crate uses a worker crate                                      | Workers coupled to infrastructure                |
|  [06]   | No crate or module named for a grab bag: no `utils`, `common`, `helpers`                                           | A home for code with no owner                    |
|  [07]   | Every builder of a declaring package is generated, and only its kernel is written by hand                          | Languages that drift apart                       |
|  [08]   | A shape enters `types` only with a sketch in `SHAPE.md`                                                            | Fields nobody asked for                          |
|  [09]   | A file past about 400 lines is split by what it holds, never by size                                               | Mega files, and arbitrary splits                 |
|  [10]   | No code serves an older version of anything, as `BRIEF.md` section 09 states, beyond the kept images of an upgrade | Compatibility layers, and version gates          |
|  [11]   | Everything stored passes through `store`                                                                           | A second record with its own lock and key        |
|  [12]   | No name is coined: a crate, a folder, or a file has a word of these specs or of its ecosystem                      | Names a newcomer must learn                      |

Conventions inside a crate `[R]`:
- A module is `name.rs` with a `name/` folder, and no `mod.rs` exists, as Zed, Materialize, and rust-analyzer keep theirs
- `lib.rs` holds crate docs, module declarations, and re-exports
- Files are grouped by concern, never one type per file
- Each crate has one error type with `thiserror`, the binary among them, and no crate uses `anyhow`
- `build.rs` exists only for napi-build, and the C# of the C interface is written by `cargo xtask write` and compared by `check` (`DESIGN.md` decision [642])
- Generated files have a header comment, sit apart from hand-written ones, and are marked `linguist-generated` in `.gitattributes`
- Golden documents are plain JSON a person wrote, never a snapshot a run produced, and `insta` holds the metrics and output a person approved

### [06.5]-[MEMBER_INTERFACE]

One catalog member is one implementation of one interface, which is what makes rule [03] hold. `DESIGN.md` section 06.2 lists what a category, a member, and a form each state:
- A category states its share kind and its list of properties
- A member states its options, its image pin, and its forms
- A form states its resources, readiness, share procedure, backup and restore, and upgrade
- Options, pins, and resources are data that `resolver` reads
- Share procedure, backup, restore, and upgrade are procedures: a form writes backup, restore, and upgrade as code against the traits of `types`, `drivers` holds each form's share procedure (`DESIGN.md` decision [461]), and a driver carries out each step
- An option has an annotation of the forms that support it, which reaches each generated builder's doc comment and each refusal at planning
- An embedded member states a volume, a path output, and a backup command alone
- No cluster form file exists before step [08] of section 08

## [07]-[SHAPED_FOR]

What code and configuration of this repository are shaped for, each row read on the date its standing states or on 2026-11-14, from `[V]`, `[G]`, and section 17 of `DESIGN.md`. `BRIEF.md` section 09 states the rule, decision [33] of `BRIEF.md` records it, and each release moves these up:

| [INDEX] | [THING]                | [SHAPED_FOR]                                       | [STANDING]                                                     | [SHAPE_IT_GIVES]                                                                                                                                |
| :-----: | :--------------------- | :------------------------------------------------- | :------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Rust                   | Nightly, edition 2024                              | `nightly-2026-11-23`, the date Rasm's lint library builds on   | Resolver 3, `[workspace.lints]` at deny, feature gates per crate, and a dated channel in `rust-toolchain.toml`                                  |
|  [02]   | TypeScript             | 7.1                                                | Beta, 2026-10-20                                               | The binary is `tsc`, defaults are `strict`, `module: esnext`, and `types: []`, and the compiler API is `typescript/sync` and `typescript/async` |
|  [03]   | Node                   | 26                                                 | `26.13.1`, LTS since 2026-10-28: a runtime of a consumer's app | Type stripping with erasable syntax only, and Node-API 10                                                                                       |
|  [04]   | Bun                    | 1.4                                                | Stable                                                         | None, and Deno is no target: its runtime development ends, announced 2026-10-09                                                                 |
|  [05]   | pnpm                   | 12                                                 | Stable                                                         | Settings in `pnpm-workspace.yaml`, and `allowBuilds`                                                                                            |
|  [06]   | npm                    | 12                                                 | Stable                                                         | None                                                                                                                                            |
|  [07]   | Python                 | 3.15                                               | `3.15.2`, 2026-10-25: a runtime of a consumer's app            | `requires-python = ">=3.15"`, the free-threaded stable ABI `abi3t` (PEP 803), and the `PyModExport` hook (PEP 793)                              |
|  [08]   | uv                     | 0.13                                               | Stable                                                         | `[dependency-groups]`                                                                                                                           |
|  [09]   | PyO3, maturin          | 0.30, 1.16                                         | Stable                                                         | The `abi3t` feature, and `bindings = "bin"`                                                                                                     |
|  [10]   | .NET, C#               | 11, 15                                             | Released 2026-11-10: a runtime of a consumer's app             | `union` types, `closed` hierarchies, file-based programs with `#:package`, `.slnx`, and native files under `runtimes/{rid}/native`              |
|  [11]   | csbindgen              | 1.9.8                                              | Stable                                                         | None                                                                                                                                            |
|  [12]   | napi                   | 3.16                                               | Stable                                                         | Per-platform packages by exact-version `optionalDependencies`, with `os`, `cpu`, and `libc` fields                                              |
|  [13]   | schemars               | 1.2                                                | Stable                                                         | JSON Schema 2020-12, with `extend` annotations                                                                                                  |
|  [14]   | bollard                | 0.21.1                                             | Stable                                                         | Docker Engine API 1.53 as its default, where Engine 29.10.1 serves 1.57                                                                         |
|  [15]   | OpenTofu               | 1.13.10                                            | Stable, released 2026-11-23, and 1.14 has no tag               | State encryption always on                                                                                                                      |
|  [16]   | Kubernetes, K3s        | 1.37                                               | `v1.37.2` and `v1.37.2+k3s1`, read 2026-11-12                  | Gateway API alone, no Ingress                                                                                                                   |
|  [17]   | GitHub Actions         | Workflow lockfile `.github/workflows/actions.lock` | Generally available 2026-10-28                                 | `pull_request_target` is blocked by default in public repositories from 2026-12-02                                                              |
|  [18]   | Model Context Protocol | Revision 2026-07-28                                | Newest revision                                                | Stateless: no `initialize` handshake, `server/discover` required, and logs to stderr                                                            |
|  [19]   | PostgreSQL             | 19                                                 | `19.0`, generally available since 2026-11-19                   | `io_min_workers` and `io_max_workers`, SCRAM alone, and `pg_upgrade --swap`                                                                     |
|  [20]   | Traefik                | 3.8                                                | `v3.8.0`, released 2026-11-23, with `v3.7.20` of the same day  | File provider, and the Kubernetes Gateway provider                                                                                              |
|  [21]   | macOS                  | Newest, Apple silicon alone                        | Not read for `[V]`                                             | No Intel build                                                                                                                                  |
|  [22]   | Linux                  | x86-64 and arm64, systemd                          | Not read for `[V]`                                             | No second init system                                                                                                                           |

Row [14] alone lets a dependency bound the newest: the engine names `bollard`'s Docker API version on every request, and an older daemon refuses it.

Row [18] is why MCP is served per request.

How the rule reads against this table:
- Rows [03], [07], and [10] are runtimes a consumer's app must run on, and each targets its newest stable release, as do `zirbana-worker` and `zirbana`, the two crates of row [01] a consumer's app builds (`DESIGN.md` decision [504])
- Every other row is shaped for the newest version that exists, a prerelease included
- Nothing is written for an older version: no split, no fallback, no compatibility branch
- The product writes no check of its own for an older version
- A manifest states the runtime its package is built for (`requires-python = ">=3.15"`, `TargetFramework` of `net11.0`), and that ecosystem's installer reads it
- `mise.toml` pins Node 26.13.1 and Python 3.15.2

## [08]-[BUILD_ORDER]

Trials come first, and each later step ends with something a consumer can use:

| [INDEX] | [STEP]              | [BUILDS]                                                                                                                                                                                                                                                      | [A_CONSUMER_CAN_THEN]                                            |
| :-----: | :------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------- |
|  [00]   | Trials              | Each trial of section 09 marked for this step                                                                                                                                                                                                                 | Nothing: each trial decides a later step                         |
|  [01]   | Spine in TypeScript | `types`, `zirbana.schema.json`, emit, check, `resolver`, golden documents, the TypeScript kernel and generated builders, Python builders in CI                                                                                                                | Write one definition and read its document                       |
|  [02]   | This computer       | `docker` driver, the Mac's Lima guest, containers through `planner` and `executor`, lifetimes, a local daemon, the session process, `tend`                                                                                                                    | Run any container or daemon on a Mac or Linux, unchanged         |
|  [03]   | Parts               | PostgreSQL, Valkey, SeaweedFS, queue and stream shares, the share procedure in `executor`, `up`, `exec`, fixtures, each language's typed reading of an app's variables                                                                                        | Develop and test against real parts                              |
|  [04]   | One machine         | The bucket form of `store`, `planner` and `executor` against a machine, OpenTofu, one machine vendor, an owned machine, DNS, `ssh`, Traefik, bases and app images, the tunnelled registry, routes, settings and secrets, structure, backup, `logs`, `connect` | Run an app on a machine, end to end from a laptop                |
|  [05]   | Delivery            | Workflow file per code host, release manifests and operations, rollback and restore, tried restores, previews, drift, cost, a runner daemon, and this repository's own publish of every package (`DESIGN.md` decision [644])                                  | Merge, and see a change applied                                  |
|  [06]   | Remaining acts      | Remaining acts, sandbox, MCP                                                                                                                                                                                                                                  | Reach anything by name                                           |
|  [07]   | Breadth             | Python and C# declaring, nginx and other second members, hosted forms, major upgrades, Rust declaring                                                                                                                                                         | Declare in a second language, and choose among members and forms |
|  [08]   | Cluster             | Cluster driver, K3s baseline, cluster form of each member                                                                                                                                                                                                     | Change one word to run on a cluster                              |
|  [09]   | Regions and cells   | One environment over locations, a cell per jurisdiction, a send between environments                                                                                                                                                                          | Grow into another region with no code moved                      |
|  [10]   | GPUs and models     | GPU machines and CDI devices, `gpus` placement, model serving, an inference gateway                                                                                                                                                                           | Run a model beside its app                                       |

- A trial runs before the step that needs it, as a case of `live-tests` that stays, and no code is built on an untried claim and none is written to be thrown away
- Step [00] holds the one trial that can change the model before `types` exists
- Step [01] is checked through golden documents: one definition per case, each with the document it must print
- Step [02] comes before machines because it proves the hardest promise, one declaration on every computer, with no account anywhere
- Step [04] is run from a laptop, since a first apply has no CI identity, as `DESIGN.md` section 13 states
- The model and `types` hold `scheduling` and its two words from step [01], and forms that each own their resources and procedures leave room for a cluster form
- Step [08] follows the steps on single hosts because adding a cluster to a model shaped without one is a refactor, and building its driver late is not, and steps [09] and [10] follow it, as `BRIEF.md` places regions and GPU machines after the cluster step
- Until step [08], a plan refuses `scheduling: 'cluster'` by name, as it refuses any form a member lacks
- Observation is track [O] beside step [04], built with the first machine as `BRIEF.md` decision [71] states: records, the Collector, and the stores beside its first slices, parts, rules, and dashboards before a release, and alerts, probes, and errors after the relay
- Integrations are track [I], its relay beside step [04] from its routes on and every other integration beside step [05]
- The worker library is a parallel track, as section 05 states: its decisions and memory store from step [01] on, then its stores against real Docker from step [02] on, then `worker-c` and the Node, Python, and .NET bindings
- Tests run against real Docker through this product's own fixtures, and no driver is replaced by a fake

## [09]-[TRIALS]

The one list of what only running code settles. Each is a small trial, done before the step that needs it, and a trial that fails changes these files before code is built on its claim:

| [INDEX] | [CLAIM]                                                                                                                                                                               | [TRIAL]                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | [STEP]     |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------: |
|  [01]   | Engine binary arrives through each package manager with no install script, under each registry's size limit                                                                           | Clean Mac and Linux, installed by npm, pnpm, uv, and dotnet, with the native file found on Linux and under `dotnet test`, as a case of `live-tests`, where the engine arrived through each with no install script on a Mac and on Linux arm64 and x64 on 2026-11-24                                                                                                                                                                                                                                             |    [01]    |
|  [02]   | The config hash of a Docker object has one frozen canonical byte form                                                                                                                 | One container updated by hand and planned as `Change::Update`, and one recreated by hand with another variable that keeps the project and name labels and planned as `Change::Recreate`, where golden hashes of a fixed create body matched across a debug and a `dist` build on macOS and Linux, and Docker 29.5.2 planned both hand changes so, on 2026-11-24                                                                                                                                                 |    [00]    |
|  [03]   | The session process removes what a killed caller leaves                                                                                                                               | A caller's whole process group killed and its labelled containers seen removed within 15 seconds, then the session process killed and `tend` seen removing, as a case of `live-tests`, where both halves held on 2026-11-24                                                                                                                                                                                                                                                                                     |    [02]    |
|  [04]   | The store's lock by conditional write holds on the chosen bucket                                                                                                                      | State in one bucket of a store that is not AWS, with two runs at once and one refused by `If-None-Match`, as a case of `live-tests`, where on 2026-11-25 R2 gave one writer 200 and the other 412 in each of twenty races and 412 to a stale `If-Match` on a write and on a delete, and B2 answered 501 to every conditional write                                                                                                                                                                              |    [04]    |
|  [05]   | Engine drives `tofu` from generated JSON with a local backend, state copied from and to the store, encrypted                                                                          | One DNS record and one rented machine created, drifted, and corrected                                                                                                                                                                                                                                                                                                                                                                                                                                           |    [04]    |
|  [06]   | One `russh` client reaches Docker's API through an exec channel running `docker system dial-stdio` and carries a registry by remote forward                                           | One container run and one image pulled on a machine through `bollard`'s custom transport                                                                                                                                                                                                                                                                                                                                                                                                                        |    [04]    |
|  [07]   | A CI job joins the backend's tailnet by Tailscale's workload identity, `tailscaled` in kernel mode, and reaches a machine through its Tailscale SSH rule (`DESIGN.md` decision [647]) | One command run on one machine, and one image-sized transfer with its throughput measured                                                                                                                                                                                                                                                                                                                                                                                                                       |    [05]    |
|  [08]   | One Rust core binds into Node, Python, and .NET                                                                                                                                       | One queue handler through Node-API, PyO3 at `abi3t` under both CPython 3.15 builds, and the C interface, as a case of `live-tests`, where each ran over `memory()` outside the repository on 2026-11-25 and the case on the `postgres` store is owed                                                                                                                                                                                                                                                            |    [02]    |
|  [09]   | Each base image loads the worker library's native module                                                                                                                              | One handler run in the image of each base, on glibc and on musl, where Node 26.13.1, Python 3.15.2, and .NET 11.0 images of Debian trixie and Alpine each ran it on arm64 on 2026-11-25, and amd64 and the case of `live-tests` are owed                                                                                                                                                                                                                                                                        |    [02]    |
|  [10]   | PgBouncer runs on `19.0`, and pgschema and pgBackRest each run on it                                                                                                                  | One pooled and one direct connection at step [03]; one structure diff and apply with a change that loses data named, one backup with verify and restore at step [04], as cases of `live-tests`, where both ran on 19.0 outside the repository on 2026-11-24                                                                                                                                                                                                                                                     | [03], [04] |
|  [11]   | pgschema handles syntax that only PostgreSQL 19 has                                                                                                                                   | One structure folder that uses such syntax, diffed and applied                                                                                                                                                                                                                                                                                                                                                                                                                                                  |    [04]    |
|  [12]   | The PostgreSQL image builds from the official `19` image with PGDG packages, pg_partman 5.5.1 from PGDG, PgBouncer, and pgBackRest, on both architectures                             | One image with the confirmed extensions each created in a database, as a case of `live-tests`, where on arm64 each name of `postgres.extensions` was created in one database and PgBouncer took a client on 2026-11-24, amd64 built under emulation, and the image holds no pgmq and preloads no `pg_partman_bgw` since `4e8873c` (`DESIGN.md` decision [560])                                                                                                                                                  |    [03]    |
|  [13]   | A pnpm workspace app with a shared package builds through the engine's Docker client                                                                                                  | An in-memory Dockerfile, cache mounts, and the snapshot fetched with Git, in the Mac's Lima guest and on Linux                                                                                                                                                                                                                                                                                                                                                                                                  |    [04]    |
|  [14]   | `pnpm deploy` yields a runnable app from a real workspace                                                                                                                             | One app of a workspace deployed and started                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |    [04]    |
|  [15]   | Builds of identical input compare equal by input hash                                                                                                                                 | Two builds of one tree, with hashes compared and digests recorded                                                                                                                                                                                                                                                                                                                                                                                                                                               |    [04]    |
|  [16]   | One annotated shape generates TypeScript builders, and generated Python builders print the same golden documents                                                                      | One part with options, generated in both and compared, which checks [08] and [09] of `STANDARD.md` section 01 run on every commit in place of a case of `live-tests`                                                                                                                                                                                                                                                                                                                                            |    [01]    |
|  [17]   | maturin builds the `zirbana` wheel from a manifest outside the package's folder, and its source distribution is written and never published (`DESIGN.md` decision [654])              | One wheel built and installed, and one source distribution written, where maturin 1.16.0 wrote it from that manifest on 2026-11-25 with no `rust-toolchain.toml` or `.cargo/config.toml`                                                                                                                                                                                                                                                                                                                        |    [05]    |
|  [18]   | Lima's guest outlives its launchd agent                                                                                                                                               | One Mac, restart, sleep, wake, a kill of the job and of the host agent, and `bootout`, with fetched programs run under launchd, as a case of `live-tests`, where the guest ran on through a kill of its job and a `bootout` on 2026-11-24, and a restart, sleep, and wake stay manual steps                                                                                                                                                                                                                     |    [02]    |
|  [19]   | launchd behaves as `DESIGN.md` section 08 states                                                                                                                                      | A job in `user/<uid>` after a restart with no login, a property list of mode 0600 in each domain, an exit by signal under `{ SuccessfulExit: false }`, what `launchctl list` prints, and a calendar run missed while off, as a case of `live-tests`, where on 2026-11-24 a property list of mode 0600 loaded in each domain of decision [231] and a job restarted after a signal or a failing code and never after success, and a job after a restart with no login and a missed calendar run stay manual steps |    [02]    |
|  [20]   | `MemoryMax=` and `CPUQuota=` hold under a user manager                                                                                                                                | One user-scope unit with both limits on each target distribution, as a case of `live-tests`, where both read back as written under a lingering user's manager on Debian 13, Ubuntu 26.04 and 24.04, Fedora 45, AlmaLinux 10, and Rocky Linux 10 on 2026-11-24, and on 2026-11-25 as `inside_memory_and_processors_of_a_user_unit_hold_under_its_lingering_manager` of `systemd_keeps_a_unit.rs`, its unit loaded by the driver's own `changed`, on the same six distributions                                   |    [02]    |
|  [21]   | One SSH converge path brings a rented and an owned machine to one baseline                                                                                                            | Prepare both, edit a unit by hand, plan, and see the change                                                                                                                                                                                                                                                                                                                                                                                                                                                     |    [04]    |
|  [22]   | A release is replaced under Traefik's file provider with no failed request                                                                                                            | One app replaced under load: start beside, gate, switch, drain, stop                                                                                                                                                                                                                                                                                                                                                                                                                                            |    [04]    |
|  [23]   | A builder on a machine fetches a snapshot ref with Git through the SSH forward, and a second fetch is small                                                                           | A first build and a second after one changed file, on a large repository, with each fetch measured                                                                                                                                                                                                                                                                                                                                                                                                              |    [04]    |
|  [24]   | Each base's build fits the smallest machine                                                                                                                                           | Peak memory of one build per base, measured there                                                                                                                                                                                                                                                                                                                                                                                                                                                               |    [04]    |
|  [25]   | Builds in CI are fast with the code host's cache                                                                                                                                      | Cold and warm `Control.Solve` per base with `type=gha` and `mode=max` on a hosted runner (`DESIGN.md` decision [648])                                                                                                                                                                                                                                                                                                                                                                                           |    [05]    |
|  [26]   | The tree id that `gix` writes equals the one `git` writes                                                                                                                             | A case of `live-tests` over the `git` driver: line-ending settings, a large-file-storage path, a clean filter, symlinks, an executable bit, and a submodule, its tree against `git add -A -- <pathspec>` from a copied index, which gix 0.91.0 matched outside the repository on 2026-11-24                                                                                                                                                                                                                     |    [04]    |
|  [27]   | A laptop with uncommitted work and a shallow CI clone of that same content give one tree id                                                                                           | Both snapshots written, and their ids compared                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |    [04]    |
|  [28]   | Each base's closure is right on a large workspace                                                                                                                                     | One app per base built from its closure's paths alone                                                                                                                                                                                                                                                                                                                                                                                                                                                           |    [04]    |
|  [29]   | Each base's closure is read with Docker alone, and a static reading equals the tool's own                                                                                             | `uv export --only-emit-local` and `dotnet msbuild -getItem` in a container, and pnpm and Cargo manifests against `pnpm ls` and `cargo metadata`                                                                                                                                                                                                                                                                                                                                                                 |    [04]    |
|  [30]   | One snapshot fetched by a laptop's daemon and by a CI runner's gives equal `COPY` keys                                                                                                | One app built on each from one snapshot over a shared registry cache, with the second build's `COPY` steps cached, as a case of `live-tests`, where two commit ids of one tree shared a `mode=max` cache outside the repository on 2026-11-24                                                                                                                                                                                                                                                                   |    [05]    |
|  [31]   | A pathspec-limited snapshot gives each app's paths the tree ids a full one gives                                                                                                      | Both written on a large tree with a new file outside every app's paths, with ids and times compared                                                                                                                                                                                                                                                                                                                                                                                                             |    [04]    |
|  [32]   | A stated `build` with a `cache` folder makes no release when nothing it reads changed                                                                                                 | One such app built twice with a change elsewhere in the snapshot, the second build short and no release made                                                                                                                                                                                                                                                                                                                                                                                                    |    [04]    |
|  [33]   | Valkey 9.2.0 keeps its ACL file across a restart, and its probe and lease commands answer as the member and the stream store need                                                     | The ACL file read back after a restart, `valkey-cli -e ping` exiting non-zero under `-LOADING` and `-NOAUTH`, where `valkey-cli ping` exits 0, `SET … IFEQ … PX` and `DELEX … IFEQ` refusing a wrong token, and the error text of `XNACK`, before the Valkey member slice and the stream store                                                                                                                                                                                                                  |    [03]    |
|  [34]   | SeaweedFS 4.55 starts closed under the member's flags and serves a bucket's identity                                                                                                  | The member's flags start and serve, the two admin variables refuse an unsigned request, a bucket's identity reads and writes a bucket made without `-owner`, a bucket is made at once after `/healthz` answers, and no request leaves for `telemetry.seaweedfs.com`, before the SeaweedFS member slice                                                                                                                                                                                                          |    [03]    |
|  [35]   | The work schema's transfer, lease fence, steps, and waits hold as `DESIGN.md` decisions [561] to [565] state                                                                          | Cases W1 to W8 of `research/work-model.md` section 05.2 as a live case over the worker's `postgres` store, and two sessions inserting one slot and one key at one instant, before the queue share slice                                                                                                                                                                                                                                                                                                         |    [03]    |
|  [36]   | Each member's port published on loopback is reached at `127.0.0.1` in the Mac's Lima guest and on Linux                                                                               | Each published port of the three members reached at `127.0.0.1` in the Mac's Lima guest and on Linux, and a kept port reused by a second start, before the `up` slice                                                                                                                                                                                                                                                                                                                                           |    [03]    |
|  [37]   | A template copy of a database holding the work schema on a fixture server                                                                                                             | `CREATE DATABASE … TEMPLATE` of a share's template database holding its work schema (`DESIGN.md` decision [570]) on a fixture server, timed against section 06.3 of `research/parts.md`, before the fixture slice                                                                                                                                                                                                                                                                                               |    [03]    |
|  [38]   | One member image is reached at one digest through two registries and a local build                                                                                                    | One index pushed to two registries and pulled from each by its platform manifest digest, the catalog's Dockerfile built through the quiet `/build` to that digest on two days and on amd64, and a container created by `sha256:<digest>`, as a case of `live-tests`, where the member's image held one digest per platform on arm64 and on amd64 under emulation on 2026-11-24, and where Docker's older image store refused the create by `sha256:<digest>` and took the config digest                         |    [03]    |
