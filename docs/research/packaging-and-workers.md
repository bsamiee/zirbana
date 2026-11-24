# [PACKAGING_AND_WORKERS]

Facts behind two decisions: how a product of this kind splits its packages per language, and how one worker library reaches many languages. Research agents read each page on 2026-11-14, and every row names its page as its reader recorded it, some in shortened form. Decisions made from these facts sit in `BRIEF.md`, `SHAPE.md`, and `ARCHITECTURE.md`.

## [01]-[PACKAGES_PEERS_PUBLISH]

What a consumer adds per project, with registry versions read on 2026-11-14:

| [INDEX] | [PROJECT]                   | [LANGUAGE]      | [CONSUMER_ADDS]                                                                                                                                                                                                                                     | [CLI_OR_ENGINE_ARRIVES]                                                                                                      | [NAMING]                                                                                        | [PAGE]                                                   |
| :-----: | :-------------------------- | :-------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | Prisma 7                    | TS              | `"devDependencies": {"prisma": "^7"}`, `"dependencies": {"@prisma/client": "^7"}`                                                                                                                                                                   | in dev `prisma`                                                                                                              | `x` + `@x/client`                                                                               | github.com/prisma/web …/orm/release-status.mdx           |
|  [02]   | Prisma 8 (rc, npm `latest`) | TS              | `npm install --save-dev prisma`, `npm install @prisma/orm-postgres` (imports `/config`, `/runtime`)                                                                                                                                                 | dev `prisma`                                                                                                                 | `x` + `@x/orm-<db>`, subpath per plane                                                          | …/orm/coming-from-prisma-orm-7.mdx                       |
|  [03]   | Drizzle                     | TS              | `npm i drizzle-orm@rc pg dotenv`, `npm i -D drizzle-kit@rc tsx @types/pg`                                                                                                                                                                           | dev `drizzle-kit`                                                                                                            | `x-orm` + `x-kit`                                                                               | orm.drizzle.team/docs/get-started/postgresql-new         |
|  [04]   | SST 4.17.2                  | TS              | `npm install sst`; examples list `sst` under `dependencies`                                                                                                                                                                                         | Go binary through optional `sst-darwin-arm64` and siblings; non-JS projects use `curl -fsSL https://sst.dev/install \| bash` | one package                                                                                     | sst.dev/docs                                             |
|  [05]   | Trigger.dev                 | TS              | `"devDependencies": {"trigger.dev": "^4.0.0", "@trigger.dev/build": …}`, `"dependencies": {"@trigger.dev/sdk": …}`; "pin the version of the CLI to the same version as the SDK"                                                                     | dev package                                                                                                                  | `x` + `@x/sdk`                                                                                  | trigger.dev/docs/manual-setup                            |
|  [06]   | Convex                      | TS              | `npm install convex dotenv` (no `-D`)                                                                                                                                                                                                               | `bin: convex` in the same package                                                                                            | one                                                                                             | docs.convex.dev/quickstart/nodejs                        |
|  [07]   | Encore                      | TS              | example: `"dependencies": {"encore.dev": "^1.58.7"}`                                                                                                                                                                                                | `brew install encoredev/tap/encore`                                                                                          | `x.dev` + binary `x`                                                                            | encore.dev/docs/ts/install                               |
|  [08]   | Alchemy 2.0.0-beta.87       | TS              | examples: `dependencies` hold `alchemy` and `@alchemy.run/cloudflare`; dev holds `@alchemy.run/test`                                                                                                                                                | `bin` in `alchemy`                                                                                                           | one + `@x.run/<vendor>`                                                                         | github.com/alchemy-run/alchemy/examples                  |
|  [09]   | Pulumi                      | TS/Py/.NET      | separate project: `"@pulumi/pulumi": "^3.113.0"`; `pulumi>=3.0.0,<4.0.0`; `<PackageReference Include="Pulumi" Version="3.*" />`                                                                                                                     | npm package `pulumi`, a `bin` that downloads the CLI on first run                                                            | `@x/x` + `@x/<vendor>`, `Pulumi.<Vendor>`                                                       | github.com/pulumi/templates                              |
|  [10]   | Aspire 13.6.5               | .NET/TS/Py      | AppHost: `<PackageReference Include="Aspire.Hosting.PostgreSQL" Version="*" />` or `#:package Aspire.Hosting.PostgreSQL@*`; service: `dotnet add package Aspire.Npgsql`; TS/Py services add only `pg` / `psycopg[binary]` and read `POSTGRESDB_URI` | `curl -sSL https://aspire.dev/install.sh \| bash`, RID-specific .NET tool packages, or `@microsoft/aspire-cli` on npm        | `X.Hosting.Y` + `X.Y`                                                                           | aspire.dev/integrations/databases/postgres/              |
|  [11]   | Temporal                    | TS/Py/.NET/Rust | `npm install @temporalio/client @temporalio/worker @temporalio/workflow`; `pip install temporalio`; `dotnet add … package Temporalio`; `temporalio-sdk = "1.0.0"` and siblings; all production. The TS sample has `@temporalio/testing` in dev      | `brew install temporal`                                                                                                      | scoped package or crate per role                                                                | docs.temporal.io/develop                                 |
|  [12]   | Restate                     | TS/Py/Rust      | templates: `"@restatedev/restate-sdk"` in `dependencies`; `"restate-sdk[serde]>=1.2.0"` in `dependencies`; `restate-sdk = "0.8"`                                                                                                                    | `npm install --global @restatedev/restate-server@latest @restatedev/restate@latest`, or brew                                 | `@x/x-sdk`, `@x/x-server`, `@x/x`                                                               | docs.restate.dev/quickstart.md                           |
|  [13]   | Inngest                     | TS              | `npm install inngest`                                                                                                                                                                                                                               | `npx --ignore-scripts=false inngest-cli@latest dev` (`inngest-cli` has a `postinstall`)                                      | `x` + `x-cli`, the CLI never in the manifest                                                    | inngest.com/docs/getting-started/nodejs-quick-start      |
|  [14]   | Hatchet                     | TS/Py           | `@hatchet-dev/typescript-sdk`, `hatchet-sdk`; which section they go in: UNVERIFIED                                                                                                                                                                  | `npm i -g @hatchet-dev/cli`, curl or brew                                                                                    | `@x/<lang>-sdk`, `@x/cli`                                                                       | docs.hatchet.run/home/setup                              |
|  [15]   | Dagger                      | Py/TS           | module's own pyproject: `dependencies = ["dagger-io"]`                                                                                                                                                                                              | `curl -fsSL https://dl.dagger.io/dagger/install.sh \| …`                                                                     | `@x.io/x`, `x-io`, `x-sdk`                                                                      | github.com/dagger/dagger sdk/python/runtime/template     |
|  [16]   | Nitric                      | TS              | example: `"@nitric/sdk"` in `dependencies`, `nitric.yaml` at root                                                                                                                                                                                   | `brew install nitrictech/tap/nitric`                                                                                         | `@x/sdk`                                                                                        | github.com/nitrictech/examples                           |
|  [17]   | Testcontainers              | TS/Py/.NET/Rust | `npm install testcontainers --save-dev`; `pip install testcontainers[postgres]`; `dotnet add package Testcontainers.PostgreSql`; Rust docs: "not designed for production code"                                                                      | library only                                                                                                                 | `@x/postgresql`, extras, `X.PostgreSql`, `x-modules`                                            | node.testcontainers.org                                  |
|  [18]   | Modal                       | Py              | `pip install modal`; wheel has `modal = modal.__main__:main`                                                                                                                                                                                        | same wheel                                                                                                                   | one                                                                                             | modal.com/docs/guide                                     |
|  [19]   | Dagster                     | Py              | scaffold: `dagster==<v>` in `dependencies`; `PYPI_DAGSTER_DEV_DEPENDENCIES = ["dagster-dg-cli", "dagster-webserver"]` go in `[dependency-groups]`; docs: `pip install --editable . --group dev`                                                     | dev group                                                                                                                    | `x` + `x-dg-cli`                                                                                | github.com/dagster-io/dagster create_dagster/scaffold.py |
|  [20]   | dbt 2.0.11                  | Py              | `python -m pip install dbt`                                                                                                                                                                                                                         | same package                                                                                                                 | separate project                                                                                | docs.getdbt.com/docs/core/pip-install                    |
|  [21]   | Alembic                     | Py              | `pip install alembic`, "local to a virtual environment"                                                                                                                                                                                             | same package                                                                                                                 | one                                                                                             | alembic.sqlalchemy.org                                   |
|  [22]   | OpenTelemetry               | all             | "Libraries should only use the OpenTelemetry API"                                                                                                                                                                                                   | None                                                                                                                         | `x-api` + `x-sdk`, `opentelemetry` + `opentelemetry_sdk`, `OpenTelemetry.Api` + `OpenTelemetry` | opentelemetry.io/docs/concepts/instrumentation/libraries |
|  [23]   | Biome, esbuild, Tailwind    | TS              | `npm i -D -E @biomejs/biome`; `npm install --save-exact --save-dev esbuild`; `npm install tailwindcss @tailwindcss/cli` (no `-D`)                                                                                                                   | one optional dependency per platform                                                                                         | None                                                                                            | biomejs.dev, esbuild.github.io, tailwindcss.com          |
|  [24]   | uv, ruff                    | Py              | `uv add --dev ruff`, `uv tool install ruff@latest`, `pipx install ruff`                                                                                                                                                                             | binary inside the wheel (`uv-0.13.8.data/scripts/uv`)                                                                        | None                                                                                            | docs.astral.sh/ruff/installation                         |

- `@temporalio/core-bridge`, 154 MB unpacked, is a production dependency of `@temporalio/worker`
- Wheels of `temporalio` and `restate-sdk` are built per platform
- Of the 18 projects of this structure in that table, 14 publish one package, or an in-app library with a separately installed binary: SST, Convex, Alchemy, Modal, Encore, Temporal, Restate, Inngest, Hatchet, Nitric, Pulumi, Dagger, Alembic, Testcontainers
- Four place a development package and a production package in one manifest: Prisma, Drizzle, Trigger.dev, Dagster
- Trigger.dev's manual setup states: "pin the version of the CLI to the same version as the SDK"

## [02]-[WHERE_A_DECLARATION_LIVES]

| [INDEX] | [PLACE]                                      | [PROJECTS]                                                |
| :-----: | :------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | A separate project with its own manifest     | Pulumi, Aspire in C#, TypeScript, and Python, Dagger, dbt |
|  [02]   | A root config file in the app's own manifest | SST, Trigger.dev, Drizzle, Prisma, Nitric, Convex         |
|  [03]   | Inside app code itself                       | Encore                                                    |

- Pulumi: `Pulumi.yaml` beside its own `package.json`, `requirements.txt`, or `.csproj`
- Aspire in C#: an AppHost `.csproj`, or a file-based `apphost.cs` that names its packages in `#:package` lines
- Aspire in TypeScript: `apphost.mts`, with hosting packages as NuGet entries under `"packages"` of `aspire.config.json`, and no Aspire npm package in the root `package.json`
- Aspire in Python: `apphost.py` with a separate `apphost_requirements.txt` and `pylock.apphost.toml`, and no Aspire package in the app's own `pyproject.toml`
- Aspire services in TypeScript and Python add only `pg` or `psycopg[binary]` and read `POSTGRESDB_URI`
- Root config files: `sst.config.ts`, `trigger.config.ts`, `drizzle.config.ts`, `prisma.config.ts`, `nitric.yaml`, and a `convex/` folder

## [03]-[CONVENTION_PER_ECOSYSTEM]

| [INDEX] | [ECOSYSTEM] | [WHERE_A_TOOL_GOES]                                                                          | [SEEN_IN]                                                              |
| :-----: | :---------- | :------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | npm         | `devDependencies`                                                                            | Prisma, Drizzle, Trigger.dev, Biome, esbuild, Relay, Buf, React Router |
|  [02]   | Python      | `[dependency-groups]`, by PEP 735, or `uv tool` and `pipx`                                   | Dagster for a tool of this structure, ruff as a pure development tool  |
|  [03]   | .NET        | A package with `PrivateAssets="All"`, a .NET tool, or a `#:package` line of a file-based app | `Grpc.Tools`, `dotnet-ef`, Aspire `apphost.cs`                         |
|  [04]   | Cargo       | `[build-dependencies]`, or `cargo install` of a CLI crate                                    | `tonic-prost-build`, `sqlx-cli`, `diesel_cli`, `sea-orm-cli`           |

- uv's documentation states "development dependencies are local-only", and "the `dev` group is synced by default"
- Python extras (`[project.optional-dependencies]`) hold in-app options: `testcontainers[postgres]`, `restate-sdk[serde]`
- Temporal, Restate, Hatchet, and Inngest have no Python CLI package: each CLI is a separate binary (Temporal: `brew install temporal`)
- Modal includes its CLI in its one in-app package
- `Grpc.Tools` documentation: "The tooling package isn't required at runtime, so the dependency is marked with the `PrivateAssets="All"` setting."
- `Grpc.Tools` and `Microsoft.EntityFrameworkCore.Design` both declare `<developmentDependency>true</developmentDependency>` in their nuspec
- EF Core installs through `dotnet tool install --global dotnet-ef`, or as a local tool through `.config/dotnet-tools.json` and `dotnet tool restore`
- `Microsoft.Azure.Functions.Worker.Sdk` describes itself as "development time support"
- Restate and Temporal in Rust: SDK crates under `[dependencies]`, with server and CLI as separate binaries

Manifests as read:
- Prisma: `"devDependencies": {"prisma": "^7"}` and `"dependencies": {"@prisma/client": "^7"}`
- SST: `"dependencies": {"sst": …}`, `sst.config.ts` at root, and `import { Resource } from "sst";`
- Temporal in Python, from samples-python: `dependencies = ["temporalio>=1.34.0,<2", …]`, with `[dependency-groups] dev` holding ruff, mypy, and pytest, and no Temporal CLI
- Aspire in .NET: AppHost holds `Aspire.Hosting.AppHost` and `Aspire.Hosting.PostgreSQL`, and the service project holds `Aspire.Npgsql`
- Restate in Rust: `restate-sdk = "0.8"` and `tokio = { version = "1", features = ["full"] }`
- Temporal in Rust: `temporalio-client`, `-common`, `-macros`, `-sdk`, `-workflow`, each `"1.0.0"`

## [04]-[NAMING]

| [INDEX] | [NAME_OF_THE_SECOND_PACKAGE] | [PROJECT]   |
| :-----: | :--------------------------- | :---------- |
|  [01]   | `@x/client`                  | Prisma 7    |
|  [02]   | `@x/orm-<db>`                | Prisma 8    |
|  [03]   | `x-kit`, beside `x-orm`      | Drizzle     |
|  [04]   | `@x/sdk`                     | Trigger.dev |
|  [05]   | `x-dg-cli`                   | Dagster     |

- `-sdk` names the in-app package in Trigger.dev, Restate (npm, PyPI, crates.io, and `Restate.Sdk` on NuGet), Hatchet, Nitric, Temporal in Rust, and Dagger in Rust
- In .NET the `Sdk` suffix marks a build-time package: `Microsoft.Azure.Functions.Worker.Sdk`, `Aspire.AppHost.Sdk`
- Aspire separates by dotted namespace: `Aspire.Hosting.*` against `Aspire.*`
- Temporal names a scoped package or crate per role: `@temporalio/client`, `@temporalio/worker`, `@temporalio/workflow`, with `@temporalio/testing` in development dependencies of its TypeScript sample
- OpenTelemetry splits `x-api` from `x-sdk` in every language, and states: "Libraries should only use the OpenTelemetry API"
- Native-core packages are named `-core`, `-core-bridge`, or `oxide`: `@restatedev/restate-sdk-core`, `@temporalio/core-bridge`, `@tailwindcss/oxide`

`<name>-runtime` appears in compiler and code-generator projects alone:

| [INDEX] | [RUNTIME_PACKAGE]                            | [ITS_TOOL]                        |
| :-----: | :------------------------------------------- | :-------------------------------- |
|  [01]   | `relay-runtime`                              | `relay-compiler`                  |
|  [02]   | `@babel/runtime`                             | `@babel/plugin-transform-runtime` |
|  [03]   | `@protobuf-ts/runtime`                       | `@protobuf-ts/plugin`             |
|  [04]   | `antlr4-python3-runtime`                     | `antlr4-tools`                    |
|  [05]   | `regenerator-runtime`                        | `regenerator`                     |
|  [06]   | `@jsii/runtime`, a kernel apps do not import | `jsii`                            |
|  [07]   | `Antlr4.Runtime.Standard`                    | `Antlr4BuildTasks`                |

- Babel's documentation places `@babel/runtime` "as a production dependency (since it's for the 'runtime')"
- An unqualified `<name>` as the tool beside `<name>-runtime` as the in-app library exists for regenerator, and for jsii, where the runtime is internal
- No backend, infrastructure, or workflow tool read uses `-runtime` for its in-app half

## [05]-[ONE_BEHAVIOR_MANY_LANGUAGES]

How worker systems share one behavior across languages:

| [INDEX] | [SYSTEM]          | [MECHANISM]                                                                                                                                                                                       | [LANGUAGES]                                                                                                                                       | [PAGE]                                                                                            |
| :-----: | :---------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------ |
|  [01]   | Temporal          | Rust core (`temporalio/sdk-rust`, once `sdk-core`) in-process; it polls the Temporal server over gRPC itself. Bridges: neon 1.0 (TS), PyO3 (Python), magnus 0.8 (Ruby), C bridge (.NET)           | TS, Python, .NET, Ruby, Rust. Go and Java are separate; PHP runs inside RoadRunner, a Go app server (`roadrunner/*` in its composer.json)         | github.com/temporalio/sdk-rust ARCHITECTURE.md; sdk-php composer.json                             |
|  [02]   | Restate           | `restate-sdk-shared-core`, a state machine with no I/O: PyO3 for Python, wasm-bindgen for TS (one build also used for Cloudflare Workers), wasm embedded in Go and run by wazero, direct for Rust | TS, Python, Go, Rust. Java/Kotlin has its own Java `sdk-core`                                                                                     | sdk-go `internal/statemachine/wasm.go`; sdk-typescript `sdk-shared-core-wasm-bindings/Cargo.toml` |
|  [03]   | BullMQ            | Shared Lua scripts (Redis) and SQL functions (PostgreSQL) with a native client per language, all in one repo: "identical behavior across languages"                                               | TS, Python, Elixir, .NET, Rust, PHP. PHP can only enqueue; Rust and PHP are Redis-only, so the SQL functions reach Python, Elixir, and .NET alone | bullmq docs/gitbook/README.md                                                                     |
|  [04]   | Oban              | One PostgreSQL schema; separate Elixir and Python implementations "fully compatible… run side-by-side"                                                                                            | Elixir, Python                                                                                                                                    | github.com/oban-bg/oban-py                                                                        |
|  [05]   | Hatchet, Inngest  | Server with a separate SDK per language                                                                                                                                                           | Hatchet: Python, TS, Go, Ruby. Inngest: TS, Python, Go                                                                                            | hatchet README; inngest.com/docs/reference                                                        |
|  [06]   | Trigger.dev       | TS only. Python runs as scripts through a build extension                                                                                                                                         | TS                                                                                                                                                | trigger.dev/docs/config/extensions/pythonExtension                                                |
|  [07]   | Faktory           | Server with a line protocol (`FETCH`, `ACK`, `FAIL`; reserve default 1800s) and community clients                                                                                                 | 15 or more                                                                                                                                        | contribsys/faktory wiki                                                                           |
|  [08]   | Dapr              | Sidecar reached over HTTP or gRPC                                                                                                                                                                 | Stable: .NET, Python, Java, Go, PHP, JS                                                                                                           | docs.dapr.io/developing-applications/sdks                                                         |
|  [09]   | Azure Functions   | Host plus language workers over one gRPC protobuf; any other language as a "custom handler" over HTTP                                                                                             | Built-in languages, plus anything that serves HTTP                                                                                                | azure-functions-language-worker-protobuf; learn.microsoft.com functions-custom-handlers           |
|  [10]   | Lambda Powertools | Four separate implementations                                                                                                                                                                     | Python, TS, Java, .NET                                                                                                                            | github.com/aws-powertools                                                                         |
|  [11]   | Cloudflare Queues | The platform invokes an exported `queue(batch, env, ctx)` handler                                                                                                                                 | JS, TS, Python                                                                                                                                    | developers.cloudflare.com/queues                                                                  |

- Temporal's core does the I/O ("polling for tasks… via gRPC"), and a language side must "periodically poll Core" and "manage concurrency using language appropriate primitives" — <https://raw.githubusercontent.com/temporalio/sdk-core/master/ARCHITECTURE.md>
- Restate's shared core is byte in, byte out: its `VM` trait is `notify_input(Bytes)` and `take_output() -> Bytes`, with no async runtime, and `sys_sleep` records a wake time as data — <https://raw.githubusercontent.com/restatedev/sdk-shared-core/main/src/lib.rs>
- Restate's Go build of that core as WebAssembly imports only `env.log` from its host, so all I/O stays in Go
- Restate's three SDKs pin three versions of that core: Go 8.2.0, TypeScript 8.3.0, Python 8.6.0
- Temporal in TypeScript: `Worker.create({ connection, namespace: 'default', taskQueue: 'hello-world', workflowsPath, activities })`, then `await worker.run()`
- Restate in TypeScript: `restate.serve({ services: [restate.service({ name: "greeter", handlers: { greet: async (ctx, name) => ... } })], port: 9080 })`
- Trigger.dev: `task({ id, retry: { maxAttempts, factor, minTimeoutInMs, maxTimeoutInMs, randomize }, run })`

## [06]-[LOADING_A_NATIVE_CORE]

Whether each runtime can load a native Rust core:

| [INDEX] | [RUNTIME]    | [BINDING]                                                            | [PRODUCTION_USER]                                                         | [COST]                                                                             |
| :-----: | :----------- | :------------------------------------------------------------------- | :------------------------------------------------------------------------ | :--------------------------------------------------------------------------------- |
|  [01]   | Node         | napi 3.16.2; neon 1.1.2                                              | Temporal TS (neon)                                                        | One npm package per platform                                                       |
|  [02]   | Bun          | Node-API (napi)                                                      | Bun says "most existing Node-API extensions work"                         | Partial Node-API (bun.com/docs/runtime/node-api)                                   |
|  [03]   | Deno         | Node-API (napi)                                                      | Deno docs name esbuild, duckdb                                            | Needs a local `node_modules` and `--allow-ffi`; install scripts are off by default |
|  [04]   | Python       | PyO3 0.30.1, maturin 1.16.0                                          | Restate Python (pyo3 0.30.1)                                              | One wheel per platform                                                             |
|  [05]   | .NET         | csbindgen 1.9.8, or a hand-written C bridge                          | Temporal .NET                                                             | Native assets per runtime ID                                                       |
|  [06]   | Ruby         | magnus 0.9.3, rb-sys 0.9.130                                         | Temporal Ruby                                                             | Native gems per platform                                                           |
|  [07]   | Go           | purego 0.11.3 (no cgo)                                               | Apache OpenDAL Go: companion modules each embed a prebuilt shared library | Library versions must match by hand                                                |
|  [08]   | Go           | wazero 1.12.0                                                        | Restate Go                                                                | Core must leave I/O to the host; pooled instances                                  |
|  [09]   | Java, Kotlin | jni 0.22.4; FFM (final in JDK 22, JEP 454); UniFFI 0.32.2 for Kotlin | matrix-rust-sdk (UNVERIFIED)                                              | Temporal and Restate both wrote Java separately                                    |
|  [10]   | Swift        | UniFFI 0.32.2; swift-bridge 0.1.59                                   | Mobile clients only; no server-side worker found                          | None                                                                               |
|  [11]   | PHP          | ext-php-rs 0.16.4                                                    | ProtonMail ical extension                                                 | A compiled extension, not a Composer package. Temporal and BullMQ both avoid it    |
|  [12]   | Elixir       | Rustler 0.39.0                                                       | Explorer (UNVERIFIED)                                                     | A native crash takes down the BEAM VM (UNVERIFIED)                                 |

Edge runtimes:
- Cloudflare Workers: WebAssembly works, with no threads and experimental WASI — `developers.cloudflare.com/workers/runtime-apis/webassembly`
- Cloudflare Workers: Restate publishes `restate-sdk-cloudflare-workers` with patched bindings of its WebAssembly core
- Cloudflare Workers in Python accept pure-Python, PyEmscripten, or Pyodide packages alone, so a PyO3 wheel cannot load there
- Vercel Edge: WebAssembly loads only through an import with the `?module` suffix, with no compiling at runtime — `vercel.com/docs/functions/runtimes/edge`
- Vercel recommends moving off Edge, and Next.js 16.3 drops `runtime = 'edge'`
- Deno Deploy loads "FFI and node native addons" — `docs.deno.com/deploy/reference/runtime`
- Deno Deploy Classic shut down on 2026-07-20, and Deno Deploy sunsets in April 2027

## [07]-[OPTIONS_OF_WORKER_LIBRARIES]

Option sets of single-language libraries. Y marks built in, P a paid tier, E an external add-on, and a dash absent:

| [INDEX] | [LIBRARY]         | [CONC] | [RATE]           | [RETRY]         | [DEAD]           | [TIMEOUT]          | [DELAY] | [CRON]       | [PRIO]        | [UNIQUE]   | [BATCH]          | [SHUTDOWN] | [HOOKS]    | [LEASE]          | [OTEL]     |
| :-----: | :---------------- | :----- | :--------------- | :-------------- | :--------------- | :----------------- | :------ | :----------- | :------------ | :--------- | :--------------- | :--------- | :--------- | :--------------- | :--------- |
|  [01]   | BullMQ            | Y      | Y                | Y               | failed set       | – (a pattern only) | Y       | Y            | Y             | Y          | P                | Y          | Y          | Y                | Y          |
|  [02]   | Celery            | Y      | per worker only  | Y               | broker DLX       | Y                  | Y       | beat         | broker        | -          | -                | Y          | Y          | `acks_late`      | E          |
|  [03]   | Dramatiq          | Y      | Y                | Y               | Y                | Y                  | Y       | -            | Y             | -          | -                | Y          | Y          | Y                | Prometheus |
|  [04]   | Sidekiq           | Y      | Enterprise       | Y               | dead set         | -                  | Y       | Enterprise   | queue weights | Enterprise | Pro              | Y          | Y          | Pro              | E          |
|  [05]   | Oban              | Y      | P                | `backoff/1`     | cancel/discard   | `timeout/1`        | Y       | Y            | 0–9           | Y          | P                | Y          | Y          | Y                | Y          |
|  [06]   | River             | Y      | P                | Y               | DLQ P            | UNVERIFIED         | Y       | Y            | UNVERIFIED    | Y          | P                | Y          | UNVERIFIED | stuck-job rescue | Y          |
|  [07]   | Hangfire          | Y      | Ace (UNVERIFIED) | Y               | failed           | -                  | Y       | Y            | -             | -          | Pro (UNVERIFIED) | Y          | filters    | Y                | E          |
|  [08]   | Wolverine         | Y      | UNVERIFIED       | Y               | error queue      | Y                  | Y       | E            | -             | -          | UNVERIFIED       | Y          | Y          | per transport    | Y          |
|  [09]   | BackgroundService | -      | -                | -               | -                | -                  | -       | -            | -             | -          | -                | Y          | -          | -                | -          |
|  [10]   | Graphile Worker   | Y      | E                | Y (25 attempts) | -                | -                  | Y       | Y            | Y             | `job_key`  | Y                | Y          | Y          | Y                | UNVERIFIED |
|  [11]   | pg-boss           | Y      | Y                | Y               | DLQ with redrive | Y                  | Y       | cron + RRULE | Y             | Y          | Y                | Y          | Y          | Y                | Y          |
|  [12]   | Apalis            | Y      | Y                | Y               | UNVERIFIED       | Y                  | Y       | Y            | Y             | Y          | UNVERIFIED       | Y          | tower      | per backend      | Y          |

- In nearly every row: a concurrency limit, retries with exponential backoff and a cap, delayed jobs, graceful shutdown, and hooks
- Often paid: global rate limits and batching (Sidekiq, Oban, River, Hangfire, BullMQ Pro)
- Absent in several: a time limit per job (BullMQ, Sidekiq, Hangfire), and uniqueness
- Options some libraries hold beyond those columns: snooze or cancel as a handler's return value (Oban), concurrency limited per key (Inngest, Hatchet), debounce (Inngest, pg-boss), circuit breaker (Wolverine), transactional enqueue (River, pg-boss, Oban), pausing a queue (River, BullMQ)
- Pages: bullmq `SUMMARY.md` and `timeout-jobs.md`, `docs.celeryq.dev` tasks, `oban.hexdocs.pm` Oban.Worker, `riverqueue.com/docs`, Sidekiq wiki, `wolverinefx.net` error-handling, `worker.graphile.org`, pg-boss README, Apalis README

## [08]-[STORES]

What each store means for a `queue` or `stream` source:

| [INDEX] | [STORE]                                      | [LEASE]                                                                                 | [ORDERING_AND_REPLAY]                                                           | [DEAD_LETTER]                                                                                  |
| :-----: | :------------------------------------------- | :-------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------- |
|  [01]   | SQS                                          | Visibility timeout, default 30s; can be extended, but never past 12h from first receipt | Standard queues: no ordering. FIFO: strict order per message group              | Separate DLQ                                                                                   |
|  [02]   | NATS JetStream                               | `AckWait`, which `BackOff` overrides; `MaxAckPending` default 1000                      | Replay from any point (`DeliverAll`, `ByStartSequence`, `ByStartTime`, …)       | `MaxDeliver` -1 by default; spent messages "stay in the stream"                                |
|  [03]   | Kafka share groups (production-ready in 4.2) | Per-record lock, 30s by default, `RENEW` to extend                                      | Records from one partition shared across consumers, so no single ordered reader | Delivery attempts counted (max 5); a first-class DLQ is only planned                           |
|  [04]   | Redis Streams                                | No timer; work is claimed back with `XAUTOCLAIM`                                        | Monotonic IDs; replay by ID                                                     | Pending list with `XACK`; delivery counter (UNVERIFIED in full). Valkey has no `XNACK` command |
|  [05]   | Cloudflare Queues                            | Set per batch (`max_batch_size` ≤ 100)                                                  | Ordering not stated                                                             | At least once only                                                                             |
|  [06]   | PostgreSQL `SKIP LOCKED`                     | Lock length set by the library                                                          | Set by the library (pg-boss, Graphile)                                          | Set by the library                                                                             |

- Every store above delivers at least once
- A consumer group (one ordered reader per partition) and a share group (records spread across consumers) are different models
- Taskiq brokers: NATS, Redis, RabbitMQ, Kafka
- Dapr pub/sub has 15 components and no PostgreSQL

## [09]-[CLOSEST_PRODUCTS]

Products nearest to one builder, many sources, many languages, and no platform:

| [INDEX] | [PRODUCT]                            | [COVERS]                                                             | [LACKS]                                                                     |
| :-----: | :----------------------------------- | :------------------------------------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Dapr                                 | 15 brokers, six stable languages, a cron binding                     | Needs the `daprd` sidecar, which runs without Kubernetes through `dapr run` |
|  [02]   | BullMQ                               | Six languages and no server                                          | Redis and PostgreSQL alone, and no log or stream source                     |
|  [03]   | Apalis, Taskiq, Watermill, Wolverine | Many sources: Watermill 13 pub/subs, Wolverine 17 transports         | One language each                                                           |
|  [04]   | River                                | PostgreSQL jobs in Go, with full workers in Java, JS, Ruby, and Rust | One store, PostgreSQL                                                       |

No product found covers all three.

## [10]-[UNVERIFIED]

- Unverified: SST's current major, where npm `latest` is 4.17.2, first 4.x was published on 2026-02-24, and no "v4.0.0" release page was found
- Unverified: which manifest section Hatchet's SDK goes in, since its setup pages show CLI installs alone
- Unverified: Restate's Python and .NET install text, which was cut off
- Unverified: a `[dev-dependencies]` instruction for Testcontainers in Rust, which was not found
- Unverified: whether Prisma 8's `orm init` writes `prisma` into `devDependencies` by itself, where the manual commands are verified
- Unverified: whether Temporal's TypeScript worker runs on Bun or Deno, its compatibility matrix decides it
- Unverified: cells marked UNVERIFIED and the paid-tier cells of section 07, each vendor's pricing or feature pages decide them
- Unverified: production server-side Swift or Elixir code that loads a Rust core for workers
