# [ARCHITECTURE]

How this repository builds the product of `BRIEF.md`: its pieces, what each is written in, how one implementation reaches every language, how the repository is laid out, and in which order it is built. `SHAPE.md` states what a consumer sees, and `DESIGN.md` states the model those pieces implement. Facts cited as `[E]` rest on `research/engine-and-sdk.md`, and facts cited as `[P]` on `research/packaging-and-workers.md`.

## [01]-[FORM]

One engine holds all logic. Each language gets a generated declaring package whose definition prints one document for that engine, an accessor file the engine writes per app, and a worker library for code that runs inside an app:

```mermaid
flowchart TB
    subgraph languages["Per language, generated or thin"]
        declaring["Declaring package: typed declarations, emit, test calls"]
        accessor["Accessor file per app: names, read from environment variables"]
        worker["Worker library: builder, dispatch, cancellation"]
    end
    subgraph rust["Written once, in Rust"]
        schema["Schema: every shape a consumer can state"]
        engine["Engine: resolve, plan, apply, lifetimes, operations"]
        store["Store: state, ledger, credentials, locks, root key"]
        core["Worker core: polling, leases, retry, acknowledgment, shutdown"]
    end
    subgraph tools["Programs the engine fetches and drives"]
        tofu["OpenTofu, for vendor resources"]
        guest["Colima, for Docker on a Mac"]
        other["Others, each behind one adapter"]
    end
    schema -->|generates| declaring
    declaring -->|one printed document| engine
    engine -->|writes| accessor
    core -->|native binding| worker
    engine --> store
    engine --> tofu
    engine --> guest
    engine --> other
    engine --> docker["Docker Engine API"]
    engine --> machines["Machines, over SSH"]
```

Why this form, against the others real projects use `[E]`:

| [INDEX] | [FORM]                                            | [USED_BY]              | [VERDICT_HERE]                                                                                            |
| :-----: | :------------------------------------------------ | :--------------------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | Engine, schema, generated packages                | Pulumi, Dagger, Aspire | Chosen: logic sits in the engine, so a package of one language needs none                                 |
|  [02]   | Live protocol between a definition and its engine | Pulumi, Aspire         | Refused for declaring: those definitions pass handles and callbacks, and a declaration here is plain data |
|  [03]   | Program that prints one document                  | AWS CDK, synthesizing  | Chosen for declaring: nothing stays open between a definition and the engine                              |
|  [04]   | Library carried by a host                         | AWS CDK through jsii   | Refused: every language needs Node underneath, and imports are slow                                       |
|  [05]   | Native core bound in process                      | Temporal, Encore       | Chosen for the worker library alone, where code runs inside an app                                        |
|  [06]   | Library in one language                           | SST, Alchemy           | Refused: other languages get nothing, or a second implementation                                          |
|  [07]   | WebAssembly component                             | None read              | Refused: no subprocess, and no .NET host exists                                                           |

Rows [02] and [03] rest on pages outside `[E]`: Pulumi's language host sends registrations while a program runs, and a CDK app runs and is synthesized into templates — <https://www.pulumi.com/docs/iac/concepts/how-pulumi-works/>, <https://docs.aws.amazon.com/cdk/v2/guide/apps.html>

Forms [01], [03], and [05] meet in one Rust workspace. An engine as a separate program suits declaring and acting, where a consumer's program runs briefly and Docker, SSH, and vendor APIs do the work. A core bound into a process suits workers, where code runs for as long as an app does and a second program beside each app would be a burden.

## [02]-[ENGINE]

### [02.1]-[STAGES]

Stages a document passes through, each one a crate or a module of `engine` with one job:

| [INDEX] | [STAGE]    | [TAKES]                  | [GIVES]                                       | [KNOWS_NOTHING_OF]             |
| :-----: | :--------- | :----------------------- | :-------------------------------------------- | :----------------------------- |
|  [01]   | Emit       | A definition file        | Document, printed by that file's own language | What a document means          |
|  [02]   | Check      | Document                 | Typed model, or errors by field               | Any real system                |
|  [03]   | Resolve    | Model, catalog, vendors  | Concrete resources grouped into units         | How a resource is made real    |
|  [04]   | Plan       | Resources, live state    | Changes per unit, in order                    | Which language wrote the model |
|  [05]   | Apply      | Changes                  | Reality changed, and a record                 | Catalog and vendors            |
|  [06]   | Operations | A name                   | A session, logs, or a new sandbox             | Declarations not yet applied   |
|  [07]   | Lifetimes  | Things with a stated end | Removal at that end                           | What a thing is for            |

Resolve is where this product's value sits: defaults of each catalog member, choice of form per environment, placement on machines, and refusal of an option a form lacks. It is pure: same model in, same resources out, with no network call, so every rule of `DESIGN.md` is tested without a machine. A part's version for that reason comes from the catalog of this release, never from a registry read.

Emit runs on every command, and the engine keeps no copy of a document between commands. An act by name finds its backend and its store by running the definition again.

### [02.2]-[DRIVERS]

Drivers make resources real. Each one reads a live system, compares, and changes it:

| [INDEX] | [DRIVER]   | [REACHES]                                | [THROUGH]                                          | [RECORD_OF_WHAT_EXISTS]             |
| :-----: | :--------- | :--------------------------------------- | :------------------------------------------------- | :---------------------------------- |
|  [01]   | Docker     | Containers, volumes, networks, images    | Docker Engine API, local socket or over SSH        | Labels on each object               |
|  [02]   | Machine    | The baseline of a Linux host             | SSH, one converge path                             | Marked files, read back on each run |
|  [03]   | Supervisor | Daemons on this computer or a machine    | launchd property lists and systemd units it writes | Those files                         |
|  [04]   | Vendor     | Anything behind a vendor API             | OpenTofu, driven as a program                      | OpenTofu state, held by the store   |
|  [05]   | Network    | Machines on an account's private network | `tailscale` crate inside the engine                | None                                |

- Drivers [01] to [03] keep no second copy of reality: a live system is asked what exists, and labels and marked files say what this product owns
- Driver [04] keeps a record, since no vendor API is certain to say which resources a backend owns, and OpenTofu keeps that record
- A machine's baseline is fixed: Docker Engine, the private network join, the product's `tend` job, and daemon units this product writes
- Driver [02] offers no general package or file management, and everything beyond the baseline is a container or a declared daemon
- One SSH converge path serves rented and owned machines, so the baseline rises with each release of this product
- Cloud-init on a rented machine installs the access key and nothing else
- Driver [03] writes property lists and units itself: the `service-manager` crate lacks readiness, stop, logs, limits, and status
- Driver [01] builds an image from a Dockerfile the engine generates in memory and sends through Docker's build API, so no consumer writes a build file
- Driver [05] stands on preview software, and section 07 states its trial and its fallback
- How an app image reaches a machine is question [08] of `DESIGN.md` section 15, and no answer to it may depend on the private network
- Drivers implement one narrow trait of procedures (exec, copy, snapshot), against which catalog members write backup and upgrade

### [02.3]-[STORE]

Stored state has one owner, the `store` crate:

| [INDEX] | [STORED]                        | [WHY_NO_LIVE_SYSTEM_ANSWERS]                              |
| :-----: | :------------------------------ | :-------------------------------------------------------- |
|  [01]   | OpenTofu state, per unit        | No vendor API says which resources a backend owns         |
|  [02]   | Ledger                          | Retired marks, and which unit was applied at which commit |
|  [03]   | Generated credentials of a part | A live system should never hand one out                   |
|  [04]   | One engine lock per unit        | Two runs at once must be refused                          |
|  [05]   | One root key                    | Everything above is encrypted with it                     |

- One interface has two forms: files under the user's home, and one S3-compatible bucket
- `account.store` of a backend names the bucket, and with none the file form serves
- A backend with only `local` or owned machines needs no bucket
- The root key lives in the account's secret store, or in a key file under the user's home for `local`
- OpenTofu runs without a lock of its own, since the engine's lock per unit is the one lock
- What is read live and what is stored: Docker objects and daemons are read from labels and marked files, and vendor resources and secrets are stored
- A container's expiry is no part of the store: `DESIGN.md` section 10 states where it sits

### [02.4]-[OPENTOFU]

OpenTofu sits beneath the vendor driver alone:
- Engine writes Terraform JSON for one unit, runs `tofu` with JSON output, and reads its plan and result as data `[E]`
- No person reads or writes a Terraform file, as decision [06] of `DESIGN.md` states for every tool file
- Each vendor module of this product maps its typed values to that vendor's Terraform provider, so no vendor API is written by hand
- A rented machine is such a resource, created and destroyed through its vendor's provider
- Values of one unit reach the next as known values, which meets OpenTofu's limit on provider settings unknown before apply `[E]`
- State encryption is off until configured `[E]`, so the engine passes a key provider on every run, fed by the store's root key
- How each vendor's own credential is named is question [02] of `SHAPE.md` section 10
- Containers and daemons never pass through OpenTofu: their live systems answer what exists, and a second record would drift from them

## [03]-[HELPER_PROGRAMS]

Rust is the engine's language, and some things exist only as programs in another one. Each such thing is a separate program behind one thin adapter, never linked into the engine and never rewritten:

| [INDEX] | [PROGRAM]        | [WRITTEN_IN] | [DOES]                                     | [ADAPTER_SPEAKS]              |
| :-----: | :--------------- | :----------- | :----------------------------------------- | :---------------------------- |
|  [01]   | `tofu`           | Go           | Plan, state, and every vendor provider     | JSON files in, JSON lines out |
|  [02]   | `colima`, `lima` | Go           | Linux guest that runs Docker on a Mac      | Arguments and exit codes      |
|  [03]   | `pg-schema-diff` | Go           | Difference between two database structures | Arguments in, SQL out         |
|  [04]   | Own helper       | Any          | A library with no program of its own       | JSON-RPC over stdio           |

- A process boundary is how serious projects join languages: Terraform and Pulumi providers and language servers are separate programs `[E]`
- Linking Go or C++ into a Rust binary through a C header works, and it costs one runtime inside another and a harder build for each platform
- Engine fetches each program on first need at a pinned version with a checked hash, into its own folder, with no tool manager of a consumer involved
- Row [04] is the route for anything that exists only as a library: a small program in that library's language, built and released from this repository
- An adapter is one file: how to fetch, how to call, how to read a result
- Stock `tailscaled` in userspace mode joins this table as a fetched program if proof [07] of section 09 fails

## [04]-[SCHEMA_AND_PACKAGES]

### [04.1]-[SCHEMA]

Every shape a consumer can state is one Rust type in one crate. Everything a language sees is generated from it:

```mermaid
flowchart LR
    types["Rust types of crate schema"] -->|derive| document["schema.json, kept in the repository"]
    document --> ts["TypeScript declaring package"]
    document --> canary["Python generator, unpublished, run in CI"]
    document --> later["Python, C#, and Rust declaring packages, in that order"]
    document --> accessors["Accessor generators: TypeScript, Python, C#"]
    types -->|same types| engine["Engine reads documents with them"]
```

- Engine and schema cannot disagree, since they are the same types
- `schema.json` is the public contract: a change to it is a visible change in review, and a release states whether it breaks
- Generators are this repository's own code, one per language, since a consumer writes builders (`postgres({...})`) and no general client generator writes those `[E]`
- Hand-written code per declaring package is small: emit a document, and start the engine with arguments
- An accessor generator reads a document alone, so an app's language needs no declaring package

Declaring is built for TypeScript first. Decision [27] of `BRIEF.md` records that order and that the owner's confirmation of it is pending. What the first build holds so that a later language costs a generator and nothing else:

| [INDEX] | [HELD_FROM_THE_FIRST_BUILD]                                    | [KEEPS_OUT]                                       |
| :-----: | :------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | A schema version field in every document                       | A document no engine can date                     |
|  [02]   | Golden documents, definition to document, as the test contract | A second language that prints something else      |
|  [03]   | No function and no generic trick that carries meaning          | A shape only TypeScript can state                 |
|  [04]   | A Python generator, unpublished, run in CI against the goldens | TypeScript habits found only when Python is built |

Python and C# declaring follow once Rasm, the first consumer, runs on this product, and Rust declaring comes fourth.

### [04.2]-[DEFINITION]

How a definition runs, with no host for any language inside the engine:

| [INDEX] | [LANGUAGE] | [A_CONSUMER_RUNS]          | [WHAT_RUNS_THE_FILE]                                             |
| :-----: | :--------- | :------------------------- | :--------------------------------------------------------------- |
|  [01]   | TypeScript | `npx <product> plan`       | Node, started by the engine on `backend.ts` with no build step   |
|  [02]   | Python     | `python -m <product> plan` | Python, started by the engine                                    |
|  [03]   | C#         | `dotnet <product> plan`    | .NET, started by the engine, which runs `backend.cs` as one file |
|  [04]   | Any        | `<product> logs <name>`    | The same: every command emits again                              |

- A definition is a program that prints one document, and the engine reads that document from its output
- `<product> emit` prints that same document for tests and for CI
- Declaring needs no live protocol, since a declaration is plain data and passes no handle or callback
- A call of an act from a declaring package starts the engine with arguments and reads JSON back
- One held session exists, JSON-RPC 2.0 over standard input and output `[E]`: for fixtures, whose lifetime is their caller's, and for MCP
- Engine serves its operations to agents as MCP tools over that session
- Node strips types from a project's own files and refuses files under `node_modules`, so a declaring package ships as JavaScript with type declarations
- A definition file holds erasable syntax alone `[E]`, so a closed set of words is a union a writer passes as text, never an `enum`
- `dotnet <product>` is a .NET tool, and `backend.cs` names `<Product>` and its version on its first line, since a one-file program has no project file

### [04.3]-[PACKAGES]

Two packages per language, named by role. Decision [32] of `BRIEF.md` records this and that the owner's confirmation of it is pending:

| [INDEX] | [PACKAGE]            | [NAMED]                                                                           | [HOLDS]                               | [DEPENDENCY_OF]                                   |
| :-----: | :------------------- | :-------------------------------------------------------------------------------- | :------------------------------------ | :------------------------------------------------ |
|  [01]   | Declaring            | `<product>` on npm and PyPI, `<Product>` on NuGet                                 | Declaring, test fixtures, CLI, engine | A repository's root, for development              |
|  [02]   | Worker               | `@<product>/worker`, `<product>-worker` on PyPI and crates.io, `<Product>.Worker` | Worker builder, sending, native core  | An app that receives or sends work, in production |
|  [03]   | Engine, per platform | Hidden beneath `<product>`                                                        | One engine binary                     | `<product>`, and never named by a consumer        |

- An app with no workers adds nothing: its accessor file imports no package
- The engine reaches a project as a per-platform package: npm optional dependencies, Python wheels, and platform-specific .NET tool packages `[E]`
- No install script runs, since pnpm and Bun refuse them by default `[E]`
- One package with subpaths would bring that engine binary into every production image, since per-platform optional dependencies install with whatever imports them
- `<product>` on PyPI and NuGet ships early as CLI, engine, and fixtures, before it holds declaring
- A C# definition is a one-file program that starts `#:package <Product>@<version>`, so `<Product>` enters no app's project file, and a test project adds it with `PrivateAssets="all"`
- Peers that split one manifest this way: Prisma, Drizzle, Trigger.dev, and Dagster `[P]`
- Temporal names its packages by role, and `-runtime` as a name appears in compilers and code generators alone `[P]`
- `-sdk` names the in-app library on npm, PyPI, and crates.io, and `Sdk` names a build-time package on NuGet `[P]`, so these files say declaring package and worker library

## [05]-[WORKER_LIBRARY]

Code inside an app cannot be a declaration, so it has a library of its own. Its core is Rust, bound into each language as a native library, as Temporal binds one core under each of its SDKs `[E]`:

| [INDEX] | [LAYER]                 | [WRITTEN]                             | [HOLDS]                                                                            |
| :-----: | :---------------------- | :------------------------------------ | :--------------------------------------------------------------------------------- |
|  [01]   | Decisions               | Once, in crate `worker-core`          | Retry and backoff, lease schedule, dead-lettering, cron arithmetic, shutdown order |
|  [02]   | Core and source drivers | Once, in crate `worker`               | Polling, leases, acknowledgment, and the I/O of each source                        |
|  [03]   | Binding                 | Per language, one native library each | Node-API for Node, PyO3 for Python, a C interface for .NET                         |
|  [04]   | Idiomatic layer         | Per language                          | Builder, dispatch, concurrency primitives, cancellation, sending                   |

- The core does its own I/O, as Temporal's does `[P]`
- Layer [01] holds no I/O, no clock, and no async runtime, so every decision is tested deterministically
- The contract of a binding is poll and complete: a language asks the core for work and reports each result
- Dispatch, concurrency primitives, and cancellation belong to each language, which is why `timeout` is cooperative
- Nothing here depends on the engine: a program with no backend uses workers alone
- Layers [03] and [04] are all a new language costs

Which runtimes that core reaches `[P]`:

| [INDEX] | [RUNTIME]     | [ROUTE]                                     | [STANDING]                                                   |
| :-----: | :------------ | :------------------------------------------ | :----------------------------------------------------------- |
|  [01]   | Node, Bun     | Node-API                                    | In the first build                                           |
|  [02]   | Python        | PyO3                                        | In the first build                                           |
|  [03]   | .NET          | A C interface                               | In the first build                                           |
|  [04]   | Rust          | The `worker` crate itself                   | In the first build                                           |
|  [05]   | Ruby          | A native binding, by the same route         | Later                                                        |
|  [06]   | Deno          | Node-API                                    | Works with caveats: a local `node_modules` and `--allow-ffi` |
|  [07]   | Go            | purego, or a WebAssembly host               | Not promised                                                 |
|  [08]   | Java          | None: both precedents wrote Java separately | Not promised                                                 |
|  [09]   | Edge runtimes | None: they forbid native modules            | Not promised                                                 |

Running a worker as a vendor's function is outside the first spec, by decision [34] of `BRIEF.md`.

The worker library is a track of its own that needs no engine: the Rust core and crate first, then the Node, Python, and .NET bindings, beside steps [02] to [04] of section 08.

## [06]-[REPOSITORY]

One repository, one Cargo workspace, one version. It is a single product released as one. No workspace tool sits above Cargo, which means no Nx, Turbo, or Bazel: each language's own tool builds its packages, driven by `xtask`:

```text
<product>
├── crates
│   ├── schema          # every declarable shape with schema.json derived from it, and resource types later crates share
│   ├── resolve         # model to resources: defaults, forms, placement, refusals
│   ├── plan            # units, ordering, wanted against live, apply, and the trait of procedures
│   ├── drivers         # docker, machine, supervisor, vendor, network, and helper programs: one module each
│   ├── catalog         # one folder per category, one file per member
│   ├── vendors         # one file per vendor: typed values to provider resources
│   ├── store           # everything stored: OpenTofu state, ledger, credentials, locks, root key
│   ├── engine          # the program: command line, emit, held session, MCP, lifetimes, operations, wiring of every crate
│   ├── generate        # per language: declaring package, accessor
│   ├── worker-core     # decisions only: no I/O, no clock, no async runtime
│   ├── worker          # published worker crate: source drivers, poll and complete
│   ├── worker-node     # one native library
│   ├── worker-python   # one native library
│   └── worker-dotnet   # one native library
├── languages
│   ├── typescript      # <product>, worker
│   ├── python          # <product>, worker
│   └── dotnet          # <Product>, <Product>.Worker
├── tests
│   ├── documents       # one definition per case, with its golden document
│   └── live            # real Docker, real machines
├── xtask               # drives each language's own build tool
└── docs
```

Per-platform packages are release output, and no source folder holds them.

Which crate may use which. A crate boundary exists where this direction must hold, and the compiler enforces it:

```mermaid
flowchart BT
    schema["schema"]
    resolve["resolve"] --> schema
    catalog["catalog"] --> schema
    vendors["vendors"] --> schema
    resolve --> catalog
    resolve --> vendors
    plan["plan"] --> schema
    catalog --> plan
    drivers["drivers"] --> plan
    drivers --> store["store"]
    engine["engine"] --> resolve
    engine --> drivers
    engine --> store
    engine --> generate
    generate["generate"] --> schema
    worker["worker"] --> core["worker-core"]
    node["worker-node"] --> worker
    python["worker-python"] --> worker
    dotnet["worker-dotnet"] --> worker
```

Rules that keep it from becoming what `research/rasm-audit.md` describes:

| [INDEX] | [RULE]                                                                                              | [PREVENTS]                                       |
| :-----: | :-------------------------------------------------------------------------------------------------- | :----------------------------------------------- |
|  [01]   | A crate exists for a direction of use, and a module for everything else                             | Dozens of crates with no boundary to defend      |
|  [02]   | One catalog member, one vendor, one driver, one helper program: one file                            | A file that grows with every addition            |
|  [03]   | Adding a member or vendor edits its own file and one list                                           | Changes that touch engine code for each new part |
|  [04]   | `resolve` is pure, and only a driver reaches a real system                                          | Rules that can only be tested against a machine  |
|  [05]   | No worker crate uses an engine crate, and no engine crate uses a worker crate                       | Workers coupled to infrastructure                |
|  [06]   | No crate or module named for a grab bag: no `utils`, `common`, `helpers`                            | A home for code with no owner                    |
|  [07]   | A declaring package is generated, and only its emit and its start of the engine are written by hand | Languages that drift apart                       |
|  [08]   | A shape enters `schema` only with a sketch in `SHAPE.md`                                            | Fields nobody asked for                          |
|  [09]   | A file past about 400 lines is split by what it holds, never by size                                | Mega files, and arbitrary splits                 |
|  [10]   | No code serves an older version of anything, as `BRIEF.md` section 09 states                        | Compatibility layers                             |
|  [11]   | Everything stored passes through `store`                                                            | A second record with its own lock and key        |

One catalog member is one implementation of one interface, which is what makes rule [03] hold:

| [INDEX] | [A_MEMBER_STATES]  | [MEANING]                                                                |
| :-----: | :----------------- | :----------------------------------------------------------------------- |
|  [01]   | Options            | Fields a consumer may set, each marked by form that supports it          |
|  [02]   | Forms              | Self-hosted, and hosted per vendor that sells it                         |
|  [03]   | Resources          | Containers, volumes, files, and vendor resources one instance needs      |
|  [04]   | Share              | What one app receives: a database and roles, a bucket and a key          |
|  [05]   | Outputs            | Connection values of a share, each one an environment variable of an app |
|  [06]   | Backup and restore | How its data is copied out and brought back                              |
|  [07]   | Upgrade            | How a new release is taken, and how stored data is converted             |

Rows [01] to [05] are data that `resolve` reads. Rows [06] and [07] are procedures: a member writes each as code against the narrow trait of section 02.2 (exec, copy, snapshot), and a driver carries out each step. A cluster form is no part of this interface in the first spec.

## [07]-[FLOORS]

Newest stable version of everything on 2026-11-13, from `[E]` and from section 17 of `DESIGN.md` for row [07]. `BRIEF.md` section 09 states the rule, and each release moves these up:

| [INDEX] | [THING]       | [FLOOR]                                         | [CONSEQUENCE]                                               |
| :-----: | :------------ | :---------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Rust          | 1.100                                           | Newest language edition, no older compiler tested           |
|  [02]   | Node          | 26                                              | Definitions run as TypeScript with no build step            |
|  [03]   | Python        | 3.15                                            | None                                                        |
|  [04]   | .NET          | 11                                              | Definitions run as one file                                 |
|  [05]   | Docker Engine | The API version the installed `bollard` carries | 1.52 at `bollard` 0.21.1, where Engine 29 serves 1.56 `[E]` |
|  [06]   | OpenTofu      | 1.13                                            | State encryption always on                                  |
|  [07]   | PostgreSQL    | Newest stable major on release day              | No branch for an older major, and no release candidate      |
|  [08]   | macOS         | Newest, Apple silicon alone                     | No Intel build                                              |
|  [09]   | Linux         | x86-64 and arm64, systemd                       | No second init system                                       |

These floors bind what this product installs and runs: the engine, definition programs, catalog images, and tools. Rows [02] to [04] bind a definition, and they do not bind an app that loads the worker library:

| [INDEX] | [WORKER_LIBRARY_FOR] | [BUILT_ON]                | [CONSEQUENCE]                                            |
| :-----: | :------------------- | :------------------------ | :------------------------------------------------------- |
|  [01]   | Node                 | Node-API                  | Loads on older runtimes with no code written for them    |
|  [02]   | Python               | Python's stable ABI, abi3 | The same                                                 |
|  [03]   | .NET                 | A C interface             | The same, and .NET 10 is the LTS release beside 11 `[E]` |

Decision [33] of `BRIEF.md` records that reading of the rule, and the owner's confirmation of it is pending.

Preview software used as it stands, by decision [20] of `BRIEF.md`: `tailscale` crate 0.7 `[E]`, behind the network driver, for reaching machines from inside the engine where an account's private network is a tailnet. Proof [07] of section 09 tries it before anything is built on it, and its fallback is stock `tailscaled` in userspace mode as a fetched helper program of section 03.

## [08]-[BUILD_ORDER]

Trials come first, and each later step ends with something a consumer can use:

| [INDEX] | [STEP]              | [BUILDS]                                                                                                                                                           | [A_CONSUMER_CAN_THEN]                                            |
| :-----: | :------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------- |
|  [00]   | Trials              | Each proof of section 09 marked for this step                                                                                                                      | Nothing: each trial decides a later step                         |
|  [01]   | Spine in TypeScript | `schema`, emit, check, `resolve`, golden documents, the Python generator in CI                                                                                     | Write one definition and read its document                       |
|  [02]   | This computer       | Docker driver, Colima adapter, containers, lifetimes, a local daemon, `tend`                                                                                       | Run any container or daemon on a Mac or Linux, unchanged         |
|  [03]   | Parts               | PostgreSQL, a cache, object storage, `up`, `exec`, fixtures, accessor generators for three languages                                                               | Develop and test against real parts, which is Rasm's first use   |
|  [04]   | One machine         | `store`, OpenTofu, one machine vendor, an owned machine, DNS, Docker over SSH, one proxy member, app image, route, settings and secrets, backup, `logs`, `connect` | Run an app on a machine, end to end from a laptop                |
|  [05]   | Delivery            | Workflow file, drift run                                                                                                                                           | Merge, and see a change applied                                  |
|  [06]   | Remaining acts      | Remaining acts, sandbox, MCP                                                                                                                                       | Reach anything by name                                           |
|  [07]   | Breadth             | Python and C# declaring, second members, hosted forms, major upgrades, Rust declaring                                                                              | Declare in a second language, and choose among members and forms |

- Step [00] comes first because a failed trial changes a design, and no code is built on an untried claim
- Step [01] is checked through golden documents: one definition per case, each with the document it must print
- Step [02] comes before machines because it proves the hardest promise, one declaration on every computer, with no account anywhere
- Step [04] is run from a laptop, since a first apply has no CI identity, as `DESIGN.md` section 12 states
- The worker library is a parallel track from step [02] on, as section 05 states: Rust core and crate, then Node, Python, and .NET bindings
- Tests run against real Docker through this product's own fixtures, and no driver is replaced by a fake

## [09]-[PROOFS_OWED]

Claims this file, `SHAPE.md`, and `DESIGN.md` rest on that no one has run. Each is a small trial, done before the step that needs it:

| [INDEX] | [CLAIM]                                                                                                         | [TRIAL]                                                                       | [STEP] |
| :-----: | :-------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------- | :----: |
|  [01]   | Engine binary arrives through each package manager with no install script                                       | Clean Mac and Linux, installed by npm, pnpm, uv, and dotnet                   |  [00]  |
|  [02]   | Labels and live reads suffice as record for Docker objects                                                      | Declare, change by hand, plan, and see the change                             |  [00]  |
|  [03]   | An ephemeral thing ends when its caller is killed, engine included                                              | Kill a test and its engine together, and see the next start remove it         |  [00]  |
|  [04]   | Store and its one lock per unit hold on the chosen bucket                                                       | State in one bucket of a store that is not AWS, two runs at once refused      |  [00]  |
|  [05]   | Engine drives `tofu` end to end from generated JSON, with encrypted state and no lock of its own                | One DNS record created, drifted, and corrected                                |  [00]  |
|  [06]   | An image builds from a Dockerfile generated in memory, PostgreSQL extensions included                           | One app image, one PostgreSQL image, on arm64                                 |  [00]  |
|  [07]   | `tailscale` crate reaches a machine from CI with no stored key, and carries an image-sized transfer over relays | One command run on one machine, and one transfer with its throughput measured |  [00]  |
|  [08]   | One Rust core binds into Node, Python, and .NET                                                                 | One queue handler through Node-API, PyO3, and the C interface                 |  [00]  |
|  [09]   | One shape generates TypeScript builders, and a Python generator prints the same golden documents                | One part with options, generated in both and compared                         |  [01]  |
|  [10]   | Colima runs cleanly under launchd in foreground                                                                 | One Mac, restart, sleep, and wake                                             |  [02]  |
|  [11]   | One SSH converge path brings a rented and an owned machine to one baseline                                      | Prepare both, edit a unit by hand, plan, and see the change                   |  [04]  |
|  [12]   | `pg-schema-diff` applies a declared structure and names each change that loses data                             | One column added and one dropped, with the drop held for a person             |  [04]  |
|  [13]   | One response cache value behaves identically under every reverse proxy member                                   | One cached response under nginx and under Traefik with Souin                  |  [07]  |

Trials of single supervisor behaviors sit in `DESIGN.md` section 16. A trial that fails changes this file before code is built on its claim.
