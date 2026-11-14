# [ARCHITECTURE]

How this repository builds the product of `BRIEF.md`: its pieces, what each is written in, how one implementation reaches every language, how the repository is laid out, and in which order it is built. `SHAPE.md` states what a consumer sees, and `DESIGN.md` states the model those pieces implement. Facts cited as `[E]` rest on `research/engine-and-sdk.md`.

## [01]-[FORM]

One engine holds all logic. Each language gets a generated SDK that builds a document and hands it to that engine, and a runtime library for code that runs inside an app:

```mermaid
flowchart TB
    subgraph languages["Per language, generated or thin"]
        sdk["SDK: typed declarations, entry, test calls"]
        runtime["Runtime library: workers, connection values"]
    end
    subgraph rust["Written once, in Rust"]
        schema["Schema: every shape a consumer can state"]
        engine["Engine: resolve, plan, apply, lifetimes, operations"]
        core["Runtime core: polling, retry, acknowledgment, shutdown"]
    end
    subgraph tools["Programs the engine fetches and drives"]
        tofu["OpenTofu, for vendor resources"]
        guest["Colima, for Docker on a Mac"]
        other["Others, each behind one adapter"]
    end
    schema -->|generates| sdk
    sdk -->|document, JSON-RPC over stdio| engine
    core -->|native binding| runtime
    engine --> tofu
    engine --> guest
    engine --> other
    engine --> docker["Docker Engine API"]
    engine --> machines["Machines, over SSH"]
```

Why this form, against the others real projects use `[E]`:

| [INDEX] | [FORM]                         | [USED_BY]              | [VERDICT_HERE]                                                      |
| :-----: | :----------------------------- | :--------------------- | :------------------------------------------------------------------ |
|  [01]   | Engine, schema, generated SDKs | Pulumi, Dagger, Aspire | Chosen: declarations are plain data, so an SDK needs no logic       |
|  [02]   | Library carried by a host      | AWS CDK through jsii   | Refused: every language needs Node underneath, and imports are slow |
|  [03]   | Native core bound in process   | Temporal, Encore       | Chosen for the runtime library alone, where code runs inside an app |
|  [04]   | Library in one language        | SST, Alchemy           | Refused: other languages get nothing, or a second implementation    |
|  [05]   | WebAssembly component          | None read              | Refused: no subprocess, and no .NET host exists                     |

Forms [01] and [03] meet in one Rust workspace. An engine as a separate program suits declaring and acting, where a consumer's program runs briefly and Docker, SSH, and vendor APIs do the work. A core bound into a process suits workers, where code runs for as long as an app does and a second program beside each app would be a burden.

## [02]-[ENGINE]

Stages a document passes through, each one a crate or a module of `engine` with one job:

| [INDEX] | [STAGE]    | [TAKES]                  | [GIVES]                               | [KNOWS_NOTHING_OF]             |
| :-----: | :--------- | :----------------------- | :------------------------------------ | :----------------------------- |
|  [01]   | Check      | Document                 | Typed model, or errors by field       | Any real system                |
|  [02]   | Resolve    | Model, catalog, vendors  | Concrete resources grouped into units | How a resource is made real    |
|  [03]   | Plan       | Resources, live state    | Changes per unit, in order            | Which language wrote the model |
|  [04]   | Apply      | Changes                  | Reality changed, and a record         | Catalog and vendors            |
|  [05]   | Operations | A name                   | A session, logs, or a new sandbox     | Declarations not yet applied   |
|  [06]   | Lifetimes  | Things with a stated end | Removal at that end                   | What a thing is for            |

Resolve is where this product's value sits: defaults of each catalog member, choice of form per environment, placement on machines, and refusal of an option a form lacks. It is pure: same model in, same resources out, with no network call, so every rule of `DESIGN.md` is tested without a machine. A part's version for that reason comes from the catalog of this release, never from a registry read.

Drivers make resources real. Each one reads a live system, compares, and changes it:

| [INDEX] | [DRIVER]   | [REACHES]                              | [THROUGH]                                   | [RECORD_OF_WHAT_EXISTS]             |
| :-----: | :--------- | :------------------------------------- | :------------------------------------------ | :---------------------------------- |
|  [01]   | Docker     | Containers, volumes, networks, images  | Docker Engine API, local socket or over SSH | Labels on each object               |
|  [02]   | Machine    | Packages, files, units on a Linux host | SSH                                         | Marked files, read back on each run |
|  [03]   | Supervisor | Daemons on this computer or a machine  | launchd and systemd files it writes         | Those files                         |
|  [04]   | Vendor     | Anything behind a vendor API           | OpenTofu, driven as a program               | OpenTofu state, encrypted           |
|  [05]   | Cluster    | Workloads on Kubernetes                | Kubernetes API                              | Cluster objects                     |

- Drivers [01] to [03] and [05] keep no second copy of reality: a live system is asked what exists, and labels say what this product owns
- Driver [04] keeps a record, since no vendor API is certain to say which resources a backend owns, and OpenTofu keeps that record
- A small ledger beside OpenTofu's state holds what no live system can: retired marks, expiry times, and which unit was applied at which commit
- Where that ledger sits for `local` and for sandboxes, which have no state store, is question [13] of `DESIGN.md` section 15
- Generated credentials of a part are a second thing no live system should answer, and question [12] of `DESIGN.md` section 15 holds their place
- Consumers name one store for that state once, and section 09 lists its first form as owed

OpenTofu sits beneath the vendor driver alone:
- Engine writes Terraform JSON for one unit, runs `tofu` with JSON output, and reads its plan and result as data `[E]`
- No person reads or writes a Terraform file, as decision [06] of `DESIGN.md` states for every tool file
- Each vendor module of this product maps its typed values to that vendor's Terraform provider, so no vendor API is written by hand
- Values of one unit reach the next as known values, which meets OpenTofu's limit on provider settings unknown before apply `[E]`
- State encryption is off until configured, so the engine passes a key provider on every run, and question [02] of `SHAPE.md` section 10 holds where its key is named
- Machine contents, containers, and daemons never pass through OpenTofu: their live systems answer what exists, and a second record would drift from them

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

## [04]-[SCHEMA_AND_SDKS]

Every shape a consumer can state is one Rust type in one crate. Everything a language sees is generated from it:

```mermaid
flowchart LR
    types["Rust types of crate schema"] -->|derive| document["schema.json, kept in the repository"]
    document --> ts["TypeScript SDK"]
    document --> py["Python SDK"]
    document --> cs["C# SDK"]
    types -->|same types| engine["Engine reads documents with them"]
```

- Engine and schema cannot disagree, since they are the same types
- `schema.json` is the public contract: a change to it is a visible change in review, and a release states whether it breaks
- Generators are this repository's own code, one per language, since a consumer writes builders (`postgres({...})`) and no general client generator writes those `[E]`
- A generator is the whole cost of a new language: templates for values, closed sets of words, tagged choices, and documentation text
- Hand-written code per SDK is one entry and one transport: find the definition file, build its document, start the engine, pass arguments through

How a definition runs, with no host for any language inside the engine:

| [INDEX] | [LANGUAGE] | [A_CONSUMER_RUNS]          | [WHAT_RUNS_THE_FILE]                                              |
| :-----: | :--------- | :------------------------- | :---------------------------------------------------------------- |
|  [01]   | TypeScript | `npx <product> plan`       | Node, which runs `backend.ts` with no build step                  |
|  [02]   | Python     | `python -m <product> plan` | Python                                                            |
|  [03]   | C#         | `dotnet <product> plan`    | .NET, which runs `backend.cs` as one file                         |
|  [04]   | Any        | `<product> logs <name>`    | Nothing: acts by name read state, once the engine knows its store |

- Node strips types from a project's own files and refuses files under `node_modules`, so an SDK ships as JavaScript with type declarations
- A definition file holds erasable syntax alone `[E]`, so a closed set of words is a union a writer passes as text, never an `enum`
- `dotnet <product>` is a .NET tool, and `backend.cs` names the SDK package and version on its first line, since a one-file program has no project file
- How the entry of Python and C# receives a backend value is question [11] of `SHAPE.md` section 10
- SDK and engine speak JSON-RPC 2.0 over standard input and output, which needs no dependency in any language `[E]`
- Engine also serves its operations to agents as MCP tools over that same transport
- Engine reaches a project as a per-platform package its SDK depends on: npm optional dependencies, Python wheels, and platform-specific .NET tool packages `[E]`
- No install script runs, since pnpm and Bun refuse them by default `[E]`

## [05]-[RUNTIME]

Code inside an app cannot be a declaration, so it has a library of its own. Its core is Rust, bound into each language as a native module, as Temporal binds one core under each of its SDKs `[E]`:

| [INDEX] | [LAYER]         | [WRITTEN]             | [HOLDS]                                                              |
| :-----: | :-------------- | :-------------------- | :------------------------------------------------------------------- |
|  [01]   | Core            | Once, in Rust         | Polling, leases, acknowledgment, retry, backoff, shutdown, telemetry |
|  [02]   | Sources         | Once, in Rust         | Queue members, streams, schedules, requests, and in-process channels |
|  [03]   | Binding         | Per language          | napi-rs for Node, PyO3 for Python, a C interface for .NET            |
|  [04]   | Idiomatic layer | Per language          | Builder a consumer imports, handler types, connection values         |
|  [05]   | Vendor entry    | Per function platform | Same handlers exported in the form that platform starts              |

- Core and sources depend on nothing of the engine: a program with no backend uses workers alone
- A handler is written once and runs as its own process, inside another process, or on a vendor's function platform
- Rows [03] and [04] are small and are all a new language costs
- Row [05] cannot use a native module where a platform forbids one, and section 09 lists that proof as owed

## [06]-[REPOSITORY]

One repository, one Cargo workspace, one version. It is a single product released as one, and no workspace tool sits above Cargo:

```text
<product>
├── crates
│   ├── schema          # every declarable shape with schema.json derived from it, and resource types later crates share
│   ├── engine          # the program: command line, JSON-RPC, MCP, lifetimes, operations, wiring of every crate
│   ├── resolve         # model to resources: defaults, forms, placement, refusals
│   ├── plan            # units, ordering, wanted against live, apply
│   ├── drivers         # docker, machine, supervisor, vendor, cluster, and helper programs: one module each
│   ├── catalog         # one folder per category, one file per member
│   ├── vendors         # one file per vendor: typed values to provider resources
│   ├── generate        # schema.json to SDK source, one module per language
│   ├── runtime         # runtime core and sources, no dependency on any crate above
│   └── bindings        # node, python, dotnet: native modules over runtime
├── sdk                 # typescript, python, dotnet: generated source, entry, transport
├── libraries           # typescript, python, dotnet: idiomatic layer over bindings
├── tests               # one definition per case, in every language, with its expected document
└── docs
```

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
    drivers["drivers"] --> plan
    engine["engine"] --> resolve
    engine --> drivers
    generate["generate"] --> schema
    bindings["bindings"] --> runtime["runtime"]
```

Rules that keep it from becoming what `research/rasm-audit.md` describes:

| [INDEX] | [RULE]                                                                       | [PREVENTS]                                       |
| :-----: | :--------------------------------------------------------------------------- | :----------------------------------------------- |
|  [01]   | A crate exists for a direction of use, and a module for everything else      | Dozens of crates with no boundary to defend      |
|  [02]   | One catalog member, one vendor, one driver, one helper program: one file     | A file that grows with every addition            |
|  [03]   | Adding a member or vendor edits its own file and one list                    | Changes that touch engine code for each new part |
|  [04]   | `catalog` and `vendors` never reach a real system                            | Logic that can only be tested against a machine  |
|  [05]   | `runtime` uses no engine crate, and no engine crate uses `runtime`           | Workers coupled to infrastructure                |
|  [06]   | No crate or module named for a grab bag: no `utils`, `common`, `helpers`     | A home for code with no owner                    |
|  [07]   | Nothing under `sdk` is edited by hand except entry and transport             | Languages that drift apart                       |
|  [08]   | A shape enters `schema` only with a sketch in `SHAPE.md`                     | Fields nobody asked for                          |
|  [09]   | A file past about 400 lines is split by what it holds, never by size         | Mega files, and arbitrary splits                 |
|  [10]   | No code serves an older version of anything, as `BRIEF.md` section 09 states | Compatibility layers                             |

One catalog member is one implementation of one interface, which is what makes rule [03] hold:

| [INDEX] | [A_MEMBER_STATES]  | [MEANING]                                                              |
| :-----: | :----------------- | :--------------------------------------------------------------------- |
|  [01]   | Options            | Fields a consumer may set, each marked by form that supports it        |
|  [02]   | Forms              | Self-hosted per scheduling choice, and hosted per vendor that sells it |
|  [03]   | Resources          | Containers, volumes, files, and vendor resources one instance needs    |
|  [04]   | Share              | What one app receives: a database and roles, a bucket and a key        |
|  [05]   | Outputs            | Connection values of a share                                           |
|  [06]   | Backup and restore | How its data is copied out and brought back                            |
|  [07]   | Upgrade            | How a new release is taken, and how stored data is converted           |

Rows [06] and [07] are stated as ordered resources and commands that drivers carry out, since rule [04] keeps `catalog` from a real system. Proof [07] of section 09 is owed for that form.

## [07]-[FLOORS]

Newest stable version of everything on 2026-11-13, from `[E]` and from section 17 of `DESIGN.md` for rows [07] and [08]. `BRIEF.md` section 09 states the rule, and each release moves these up:

| [INDEX] | [THING]       | [FLOOR]                     | [CONSEQUENCE]                                               |
| :-----: | :------------ | :-------------------------- | :---------------------------------------------------------- |
|  [01]   | Rust          | 1.100                       | Newest language edition, no older compiler tested           |
|  [02]   | Node          | 26                          | Definitions run as TypeScript with no build step            |
|  [03]   | Python        | 3.15                        | None                                                        |
|  [04]   | .NET          | 11                          | Definitions run as one file                                 |
|  [05]   | Docker Engine | 29                          | Engine speaks the API version `bollard` carries, 1.52 today |
|  [06]   | OpenTofu      | 1.13                        | State encryption always on                                  |
|  [07]   | Kubernetes    | 1.37                        | Gateway API alone, no Ingress                               |
|  [08]   | PostgreSQL    | Newest major on release day | No branch for an older major                                |
|  [09]   | macOS         | Newest, Apple silicon alone | No Intel build                                              |
|  [10]   | Linux         | x86-64 and arm64, systemd   | No second init system                                       |

Preview software used as it stands, by decision [20] of `BRIEF.md`: `tailscale` crate 0.7 for reaching machines from inside the engine where an account's private network is a tailnet, and `bollard-llb` 0.1 for building images from code `[E]`. Each has a helper program as its fallback, by section 03.

## [08]-[BUILD_ORDER]

Each step ends with something a consumer can use, and later steps add kinds without changing earlier ones:

| [INDEX] | [STEP]            | [BUILDS]                                                      | [A_CONSUMER_CAN_THEN]                          |
| :-----: | :---------------- | :------------------------------------------------------------ | :--------------------------------------------- |
|  [01]   | Spine             | `schema`, `generate`, `engine` skeleton, three SDKs           | Write one definition in three languages        |
|  [02]   | This computer     | Docker driver, Colima adapter, containers, lifetimes, daemons | Run any container on a Mac or Linux, unchanged |
|  [03]   | Parts             | First catalog members, `up`, fixtures                         | Develop and test against real parts            |
|  [04]   | Machines          | Vendor driver, first vendors, machine driver, account         | Create and prepare a machine from one line     |
|  [05]   | Apps and delivery | App release, routes, generated workflow, drift run            | Merge, and see a change applied                |
|  [06]   | Operations        | Connect, logs, run, sandbox, MCP                              | Reach anything by name                         |
|  [07]   | Runtime           | Runtime core, bindings, worker sources                        | Write a worker once for any target             |
|  [08]   | Cluster           | Cluster driver, cluster forms of each member                  | Change one word to run on a cluster            |

- Step [01] comes first because every later step is checked through it: one definition per case in each language, each producing one identical document
- Step [02] comes before machines because it proves the hardest promise, one declaration on every computer, with no account anywhere
- Step [08] is last because `DESIGN.md` section 14 counts its cost: every self-hosted member gains a second form
- Tests run against real Docker through this product's own fixtures, and no driver is replaced by a fake

## [09]-[PROOFS_OWED]

Claims this file and `SHAPE.md` rest on that no one has run. Each is a small trial, done before the step that needs it:

| [INDEX] | [CLAIM]                                                                             | [TRIAL]                                                                  | [STEP] |
| :-----: | :---------------------------------------------------------------------------------- | :----------------------------------------------------------------------- | :----: |
|  [01]   | One shape generates idiomatic builders in three languages                           | One part with options, generated and used                                |  [01]  |
|  [02]   | Engine binary arrives through each package manager with no install script           | Clean Mac and Linux, installed by npm, pnpm, uv, and dotnet              |  [01]  |
|  [03]   | Labels and live reads suffice as record for Docker objects                          | Declare, change by hand, plan, and see the change                        |  [02]  |
|  [04]   | Colima runs cleanly under launchd in foreground                                     | One Mac, restart, sleep, and wake                                        |  [02]  |
|  [05]   | An ephemeral thing ends when its caller is killed, engine included                  | Kill a test and its engine together, and see the next start remove it    |  [02]  |
|  [06]   | An image builds from code with no build file, PostgreSQL extensions included        | One app image, one PostgreSQL image, on arm64                            |  [03]  |
|  [07]   | A major upgrade of stored data runs as steps a member states as data                | PostgreSQL from one major to the next on one machine, backup first       |  [03]  |
|  [08]   | Engine drives `tofu` from generated JSON with encrypted state                       | One DNS record created, drifted, and corrected                           |  [04]  |
|  [09]   | A state store needs no service a consumer lacks                                     | State in one bucket of a store that is not AWS, two runs at once refused |  [04]  |
|  [10]   | `tailscale` crate reaches a machine from CI with no stored key                      | One command run on one machine                                           |  [04]  |
|  [11]   | Marked files and live reads suffice as record for machine contents                  | Prepare one machine, edit a file by hand, plan, and see the change       |  [04]  |
|  [12]   | `pg-schema-diff` applies a declared structure and names each change that loses data | One column added and one dropped, with the drop held for a person        |  [05]  |
|  [13]   | One Rust core binds into Node, Python, and .NET                                     | One queue handler in each                                                |  [07]  |
|  [14]   | A handler runs on a function platform without a native module                       | One handler on one vendor                                                |  [07]  |

A trial that fails changes this file before code is built on its claim.
