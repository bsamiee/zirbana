# [ACCESSOR_PEERS]

Facts on how SST, Aspire, Encore, Alchemy, and Cloudflare make services and resources and how app code reaches them, with briefer readings of Wasp, Nitric, Convex, Railway, Render, Fly, Vercel, T3 Env, Varlock, ArkEnv, and Pulumi ESC, read on 2026-11-24 from source at each project's newest release and from its issue tracker. It answers the owner's doubt about the decided form (`ZIRBANA_<KEY>_<PROPERTY>` variables typed by `Variables<typeof app>` over a cast of `process.env`, `SHAPE.md` section 05.1, `DESIGN.md` decisions [344] to [353], `BRIEF.md` decision [68]) with what peers inject, what app code writes, when a wrong name fails, and what each form costs. Files read first: `CLAUDE.md`, `BRIEF.md`, `STANDARD.md` whole, `SHAPE.md` sections 03.6 and 05, `DESIGN.md` decisions [292] and [344] to [353], and `research/accessor-mechanisms.md` and `research/accessor-consumers.md` whole. Facts those files hold are cited by section and row and not repeated, and section 13 lists where they are wrong. This file records facts and decides nothing: no row picks a form, closes a gap, or proposes a type.

Citations take these forms:
- `S` is `anomalyco/sst@v4.17.2` (commit `e49ac31`), `A` is `microsoft/aspire@v17.0.0` (`2d325b1`), `D` is `microsoft/aspire.dev@fc71c7a:src/frontend/src/content/docs`
- `E` is `encoredev/encore@v1.58.10` (`94e12a2`), `L` is `alchemy-run/alchemy@v2.0.0-beta.87` (`33c10dd5`), `W` is `cloudflare/workers-sdk@1af3c3a`
- `mech` and `cons` cite rows of `research/accessor-mechanisms.md` and `research/accessor-consumers.md` as section and row
- Any other source is `<owner>/<repo>@<tag>:<path>:<line>`, an issue as `<repo>#<number>` with its date, or a page address read on 2026-11-24

## [01]-[VERSIONS]

| [INDEX] | [PROJECT]                      | [READ_AT]                                                               | [DATE]     |
| :-----: | :----------------------------- | :---------------------------------------------------------------------- | :--------- |
|  [01]   | SST                            | `v4.17.2`, newest tag                                                   | 2026-10-08 |
|  [02]   | Aspire                         | `v17.0.0`; docs `aspire.dev@fc71c7a`                                    | 2026-11-18 |
|  [03]   | Encore                         | `v1.58.10`                                                              | 2026-11-23 |
|  [04]   | Alchemy                        | `v2.0.0-beta.87`, npm `latest`                                          | 2026-11-12 |
|  [05]   | Wrangler, `@cloudflare/config` | `wrangler@4.167.0` release commit `1af3c3a`; `1.0.0-rc.4` (npm `rc`)    | 2026-11-23 |
|  [06]   | Wasp                           | `v0.26.1`; `v0.27.0-rc.1` of 2026-11-23 unread                          | 2026-10-23 |
|  [07]   | Nitric                         | `nitric` 1.28.4, `@nitric/sdk` 1.4.2, `nitric` (PyPI) 1.2.4             | 2026-10-17 |
|  [08]   | Convex                         | `convex` 1.51.0                                                         | 2026-11-18 |
|  [09]   | flyctl                         | `v0.5.16`                                                               | 2026-11-23 |
|  [10]   | T3 Env, Varlock, ArkEnv        | `@t3-oss/env-core` 0.13.11, `varlock@1.25.0`, `@arkenv/core` 1.0.0-rc.4 | 2026-11-13 |
|  [11]   | Pulumi ESC                     | `esc` 0.26.0, `esc-sdk` 0.14.0                                          | 2026-07-09 |
|  [12]   | Clients                        | `pg` 8.23.1, psycopg 3.3.9, `sqlx` 0.9.1                                | 2026-11-18 |
|  [13]   | Railway, Render, Fly, Vercel   | Documentation pages                                                     | 2026-11-24 |

## [02]-[SST]

Writers declare components in `sst.config.ts` and name what each function or service receives in `link`:

| [INDEX] | [FACT]                                                                                                                             | [SOURCE]                                                                |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `Postgres` links `database`, `username`, `password`, `port`, and `host`, and no URL                                                | `S:platform/src/components/aws/postgres.ts:1004-1013`                   |
|  [02]   | `Bucket` links `name` and grants `s3:*`, `Queue` links `url` and grants `sqs:*`, `Secret` links `value`                            | `aws/bucket.ts:1812-1823`, `aws/queue.ts:659-670`, `secret.ts:154-159`  |
|  [03]   | Container or a dev process receives one variable per linked resource, `SST_RESOURCE_<Name>`, holding one JSON object               | `S:platform/src/components/link.ts:159-173`, `pkg/project/env.go:58-63` |
|  [04]   | `<Name>` is the writer's component name with its case kept, and the tool chose the prefix and the JSON form                        | `link.ts:148`                                                           |
|  [05]   | Lambda function receives `SST_KEY` and `SST_KEY_FILE=resource.enc`, and its link values sit in an AES-256-GCM file                 | `aws/function.ts:1902-1914`, `S:sdk/js/src/resource/node.ts:32-47`      |
|  [06]   | On Windows every link goes into one variable, `SST_RESOURCES_JSON`, since Windows upper-cases variable names                       | `S:pkg/project/env.go:43-56`                                            |
|  [07]   | `Linkable.env([...])` turns links into `SST_RESOURCE_*` variables for compute SST does not manage                                  | `S:platform/src/components/linkable.ts:291-310`                         |
|  [08]   | JS `Resource` is a `Proxy` over a record kept on `globalThis.__SST_RESOURCE_RAW__`, filled from the variables at first read        | `S:sdk/js/src/resource/shared.ts:8-19, 40-80`                           |
|  [09]   | Absent name throws `"<name>" is not linked in your sst.config.ts` at its read                                                      | `shared.ts:57-66`                                                       |
|  [10]   | `sst-env.d.ts` holds `declare module "sst" { export interface Resource {...} }`, and each program that includes it sees every link | `S:pkg/types/typescript/typescript.go:119-129`                          |
|  [11]   | Property types come from deployed values: a string is `string`, a number `number`, a map an object                                 | `typescript.go:145-188`                                                 |
|  [12]   | `sst.pyi` declares `class Resource` with a nested class per link, fields typed `str`, `int`, `float`, `bool`, or `Any`             | `S:pkg/types/python/python.go:14-46, 74-88`                             |
|  [13]   | Link properties decode as `map[string]interface{}`, so a port reaches `sst.pyi` as `float`                                         | `S:pkg/project/common/common.go:5-9`                                    |
|  [14]   | Go reads `resource.Get(path ...string) (any, error)`, Rust `get::<D: DeserializeOwned>(name)` with a struct the caller writes      | `S:sdk/golang/resource/resource.go:67-88`, `sdk/rust/src/lib.rs:74-78`  |
|  [15]   | Type writers are TypeScript, Python, and a Rails writer that returns at once, so nothing types Go or Rust                          | `S:pkg/types/types.go:31-35`, `pkg/types/rails/rails.go:7-12`           |
|  [16]   | Types are written after each stack run, and the root file holds every link                                                         | `S:pkg/project/run.go:633`, mech 06.1[05]                               |

App code reads one database in each language SST serves:

```typescript
import { Resource } from "sst";
const client = new pg.Client({ user: Resource.MyDatabase.username, password: Resource.MyDatabase.password,
    database: Resource.MyDatabase.database, host: Resource.MyDatabase.host, port: Resource.MyDatabase.port });
```

- TypeScript: the lines above, from `S:examples/aws-postgres/index.ts:1-10`
- Python: `from sst import Resource`, then `Resource.MyDatabase.host`, a `__getattr__` proxy raising the message of row [09] (`S:sdk/python/src/sst/__init__.py:90-106`)
- Go: `resource.Get("MyDatabase", "host")`, typed `any`
- Rust: `Resource::init()?.get::<Database>("MyDatabase")?`, with `struct Database` written by the caller (`S:sdk/rust/src/lib.rs:32, 74`)

## [03]-[ASPIRE]

Writers declare in an AppHost, in C# or in a TypeScript, Go, or Python AppHost, and pass each resource to a consumer with `WithReference`:

| [INDEX] | [FACT]                                                                                                                                  | [SOURCE]                                                                                                                                |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Four forms are injected, connection string, properties, service discovery, endpoints, all on by default for every consumer              | `A:src/Aspire.Hosting/ApplicationModel/ReferenceEnvironmentInjectionFlags.cs:20-34`, `ResourceBuilderExtensions.cs:1374`                |
|  [02]   | Connection string reaches `ConnectionStrings__<name>`, with a portable alias where the name holds a character such as `-`               | `A:src/Aspire.Hosting/ApplicationModel/ConnectionStringEnvironmentVariableNames.cs:15, 78-79`                                           |
|  [03]   | Each connection property reaches `<NAME>_<KEY>`, the name encoded and upper-cased                                                       | `A:src/Aspire.Hosting/ResourceBuilderExtensions.cs:1400-1407, 1462-1468`                                                                |
|  [04]   | PostgreSQL database `postgresdb` yields `ConnectionStrings__postgresdb` and seven properties                                            | `A:tests/Aspire.Hosting.Tests/ManifestGenerationTests.cs:386-393`                                                                       |
|  [05]   | Those seven are `HOST`, `PORT`, `USERNAME`, `PASSWORD`, `URI`, `JDBCCONNECTIONSTRING`, `DATABASENAME`                                   | `A:src/Aspire.Hosting.PostgreSQL/PostgresServerResource.cs:174-179`, `PostgresDatabaseResource.cs:75-78`                                |
|  [06]   | PostgreSQL's connection string is ADO.NET `Host=...;Port=...;Username=...;Password=...;Database=...`                                    | `PostgresServerResource.cs:61`, `PostgresDatabaseResource.cs:40-43`                                                                     |
|  [07]   | PostgreSQL's `URI` is `postgresql://user:password@host:port/db` with each part encoded, and the JDBC form holds no credentials          | `PostgresServerResource.cs:128-160`                                                                                                     |
|  [08]   | Redis and Valkey give `HOST`, `PORT`, `PASSWORD` where one is set, and `URI` as `redis://`, with a StackExchange connection string      | `A:src/Aspire.Hosting.Redis/RedisResource.cs:90-98, 144, 169-177`                                                                       |
|  [09]   | RabbitMQ gives `HOST`, `PORT`, `USERNAME`, `PASSWORD`, `URI`, and its connection string is that URI                                     | `A:src/Aspire.Hosting.RabbitMQ/RabbitMQServerResource.cs:79, 112-116`                                                                   |
|  [10]   | Azure Blob gives `URI`, and a container adds `BLOBCONTAINERNAME`; no S3 or MinIO integration exists in `src`                            | `A:src/Aspire.Hosting.Azure.Storage/AzureBlobStorageResource.cs:98-102`, `AzureBlobStorageContainerResource.cs:68`                      |
|  [11]   | Service reference gives `services__<name>__<scheme>__<index>` and `<NAME>_HTTP`, `<NAME>_HTTPS`                                         | `ResourceBuilderExtensions.cs:1090, 1105`                                                                                               |
|  [12]   | Parameter is never injected alone: the writer names its variable, `.WithEnvironment("SECRET", secret)`                                  | `A:src/Aspire.Hosting/ApplicationModel/ParameterResource.cs:17`, `D:fundamentals/external-parameters.mdx:311-314`                       |
|  [13]   | Writer can rename a reference with `connectionName`, a service with `WithReference(svc, name)`, and choose forms per consumer           | `ResourceBuilderExtensions.cs:1088, 1128, 1368`                                                                                         |
|  [14]   | Integration can fix its physical name, and `connectionName` then renames nothing                                                        | `ConnectionStringEnvironmentVariableNames.cs:71-73`, `A:docs/specs/connection-properties.md:41`                                         |
|  [15]   | Per-property variables arrived in October 2025 for Node consumers, and `<NAME>_HTTPS` because `services__...__0` "is not discoverable"  | `microsoft/aspire#11938` (2025-10-14), `#2111`, `#12069`, `#12141`                                                                      |
|  [16]   | C# client integrations read `ConnectionStrings:<name>`, then its portable alias, and validate it only when the client is first resolved | `A:src/Components/Common/ConnectionStringConfigurationExtensions.cs:16-30`, `Aspire.Npgsql/AspirePostgreSqlNpgsqlExtensions.cs:110-111` |
|  [17]   | Missing string throws `ConnectionString is missing. It should be provided in 'ConnectionStrings:<name>'` at that resolve                | `A:src/Components/Common/ConnectionStringValidation.cs:14-16`                                                                           |
|  [18]   | No analyzer or generator checks a connection name: ASPIRE006 checks model names alone                                                   | `A:src/Aspire.Hosting.Analyzers/AppHostAnalyzer.Diagnostics.cs:13-24`                                                                   |
|  [19]   | No JavaScript or Python client package exists, and nothing typed is generated for service code                                          | Searched npm and PyPI for `aspire`; `rg IIncrementalGenerator` over `A:src`                                                             |
|  [20]   | `AddProject<TProject>` and its `Projects.<Name>` metadata are obsolete, replaced by `AddDotnetProject(name, path)`                      | `A:src/Aspire.Hosting/ProjectResourceBuilderExtensions.cs:71`                                                                           |

App code reads one database in each language Aspire documents:
- C#: `builder.AddNpgsqlDataSource(connectionName: "postgresdb")` (`D:integrations/databases/postgres/postgres-connect.mdx:86`), or `builder.Configuration.GetConnectionString("my-cache")` (`D:fundamentals/environment-variables.mdx:186-193`)
- Node: `new Pool({ connectionString: process.env.POSTGRESDB_URI })` (`postgres-connect.mdx:316`), and `process.env['DB_URI']` in `A:playground/TypeScriptAppHost/express-api/src/server.ts:8`
- Python: `os.getenv("POSTGRESDB_URI")` (`postgres-connect.mdx:276`)
- Go: `os.Getenv("POSTGRESDB_URI")` (`postgres-connect.mdx:250`)

## [04]-[ENCORE]

Writers declare each resource in app code at package scope, and the declared value is the client:

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                                                                      |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `new SQLDatabase(name: string, cfg?)`, `new Bucket(name, cfg?)`, `new Topic<Msg>(name, cfg)`, and `secret<Name>(name)` declare in TypeScript | `E:runtimes/js/encore.dev/storage/sqldb/database.ts:320-322`, `storage/objects/bucket.ts:34`, `pubsub/topic.ts:18`, `config/secrets.ts:50-52` |
|  [02]   | TypeScript has no plain setting: `config/mod.ts` exports `secret` alone                                                                      | `E:runtimes/js/encore.dev/config/mod.ts`                                                                                                      |
|  [03]   | Go declares with `sqldb.NewDatabase`, `objects.NewBucket`, `pubsub.NewTopic[T]`, and `config.Load[T]()` over CUE files                       | `E:runtimes/go/storage/sqldb/pkgfn.go:21`, `storage/objects/objects.go:8`, `pubsub/pkgfn.go:39`, `config/pkgfn.go:32`                         |
|  [04]   | App code queries, uploads, and publishes through the declared value and sees no host, port, or password                                      | `database.ts:74-368`, `bucket.ts:46-145`, `topic.ts:25`                                                                                       |
|  [05]   | TypeScript `db.connectionString` returns `postgresql://encore:password@127.0.0.1:<port>/<db>`, a local proxy that dials the real server      | `database.ts:335-337`, `E:runtimes/core/src/sqldb/manager.rs:254-275`                                                                         |
|  [06]   | Go `db.Stdlib()` returns `*sql.DB` and `sqldb.Driver` a `*pgxpool.Pool`; buckets and topics give no credential in either language            | `E:runtimes/go/storage/sqldb/db.go:103, 404-416`                                                                                              |
|  [07]   | Process receives `ENCORE_RUNTIME_CONFIG` or `ENCORE_INFRA_CONFIG_PATH`, `ENCORE_APP_META`, and `ENCORE_PROCESS_CONFIG`, chosen by the tool   | `E:runtimes/core/src/lib.rs:115-118, 678-872`                                                                                                 |
|  [08]   | Runtime config is protobuf in base64 for TypeScript and JSON in base64 for Go, either one with an optional `gzip:` prefix                    | `lib.rs:707-721`, `E:cli/daemon/run/runtime_config2.go:851`                                                                                   |
|  [09]   | Each process's config is cut to the resources the parser attributed to its service                                                           | `runtime_config2.go:536-539`, `E:pkg/rtconfgen/infra_builder.go:273-281`                                                                      |
|  [10]   | Name resolves through napi into the Rust runtime's map, and an absent name returns a no-op resource                                          | `E:runtimes/js/src/runtime.rs:142-166`, `runtimes/core/src/sqldb/manager.rs:60-71`                                                            |
|  [11]   | Database absent from the config fails at first query: "this database is not configured for use by this process"                              | `manager.rs:216-220`                                                                                                                          |
|  [12]   | Topic absent from the config fails at first publish: "topic not configured"                                                                  | `E:runtimes/core/src/pubsub/noop/mod.rs:43`                                                                                                   |
|  [13]   | Parsers refuse a name that is no string literal, a declaration outside package scope or a service, and an unknown `named` reference          | `E:v2/parser/infra/internal/parseutil/errors.go:33-35`, `v2/app/errors.go:34-42`, `E:tsparser/src/parser/parser.rs:462`                       |
|  [14]   | Self-hosting writes `/encore/infra.config.json`, keyed by each code name, with a value as text or `{"$env": "<VAR>"}`                        | `E:runtimes/core/src/infracfg.rs:14-63, 167-205`, `E:cli/daemon/export/infra_config.go:27`                                                    |
|  [15]   | `encore.gen/` holds service clients typed `typeof <handler>`, and no template names a database, bucket, topic, or secret                     | `E:tsparser/src/builder/codegen.rs:229-611`, `templates/catalog/clients/endpoints_d_ts.handlebars:85`                                         |
|  [16]   | Tools outside the runtime reach a database through `encore exec` or `encore db conn-uri`                                                     | `E:cli/cmd/encore/exec.go:20`, `cli/cmd/encore/db.go:230`                                                                                     |

## [05]-[ALCHEMY_AND_CLOUDFLARE]

Alchemy offers an Effect form and an async form on each runtime, and Cloudflare offers a generated global and an inferred form still at a release candidate:

| [INDEX] | [FACT]                                                                                                                                                  | [SOURCE]                                                                                 |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------- |
|  [01]   | Alchemy's Effect form binds a resource inside the handler, `yield* Cloudflare.R2.ReadWriteBucket(Uploads)`, and app code reads no variable              | `L:website/src/content/docs/infrastructure-as-effects/runtime.mdx:265-280`               |
|  [02]   | Its async form lists bindings in `env` and types the handler with `Cloudflare.InferEnv<typeof Worker>`, imported by `import type`                       | `runtime.mdx:285-310`                                                                    |
|  [03]   | Docs: the async style "fits existing handler code", and the Effect style gives layers, retries, and testing                                             | `runtime.mdx:316-319`                                                                    |
|  [04]   | Railway's `InferEnv<F>` is `{ readonly [K in keyof E]: string }` over the function's `env` prop                                                         | `L:packages/railway/src/InferEnv.ts:23-32`                                               |
|  [05]   | Writer names each variable: `env: { DATABASE_URL: db.connectionUri }`                                                                                   | `InferEnv.ts:15-20`, `L:.agents/skills/alchemy-provider/SKILL.md:597-605`                |
|  [06]   | `Railway.Function` takes `<const Env extends Record<string, any>>`, which "captures the `env` literal so `InferEnv` types the handler"                  | `L:packages/railway/src/Function.ts:493-502`                                             |
|  [07]   | Cloudflare's `InferEnv` maps each `env` entry to its native binding type from `@cloudflare/workers-types`                                               | `L:packages/cloudflare/src/Workers/InferEnv.ts:50-59`                                    |
|  [08]   | `InferEnv` is exported by the Cloudflare, Railway, E2B, Archil, and Modal packages; Hetzner, Fly, Docker, GCP, and AWS hosts export none                | `rg InferEnv L:packages/*/src/index.ts`, SKILL.md:620-626                                |
|  [09]   | Hetzner service, a long-running process, takes `env?: Record<string, any>` merged after binding variables, with no type of its keys                     | `L:packages/hetzner/src/Service.ts:72-75, 330-338`                                       |
|  [10]   | Effect binding on a process names its variables itself, `NEON_<hex of the resource name>_DATABASE_URL`, and reads them through context                  | `L:packages/neon/src/Connect.ts:70-81, 131-175`                                          |
|  [11]   | Missing Effect binding value fails at its read: "Missing Neon database environment value"                                                               | `Connect.ts:163-166`                                                                     |
|  [12]   | `wrangler types` writes `interface Env`, `declare namespace Cloudflare { interface Env }`, and a merge into `NodeJS.ProcessEnv`                         | `W:packages/wrangler/src/type-generation/index.ts:2272-2293`                             |
|  [13]   | `@cloudflare/config` declares with `defineWorker<const TInput>` and types with `InferEnv<UnwrapConfig<typeof config>>`                                  | `W:packages/config/src/definition.ts:120`, `src/inference.ts:307-330`                    |
|  [14]   | Its README: "not yet stable enough for external use"                                                                                                    | `W:packages/config/README.md:5`                                                          |
|  [15]   | Under `--experimental-new-config` wrangler writes `.cloudflare/types/index.d.ts` from the config's path alone                                           | `W:packages/wrangler/src/type-generation/new-config.ts:13, 21-83`                        |
|  [16]   | That file holds `typeof import("<config>").default` mapped through `InferEnv` into the global `Cloudflare.Env`, so a binding change leaves it unchanged | `W:packages/config/src/generate.ts:36-56`                                                |
|  [17]   | `workers-sdk` ignores `.cloudflare/`, and its React Router template ignores `worker-configuration.d.ts`                                                 | `W:.gitignore:220`, `packages/create-cloudflare/templates/react-router/ts/.gitignore:14` |

Alchemy's async form, as its own guidance draws it:

```typescript
// alchemy.run.ts
export const Ping = Railway.Function('Ping', { project: Site, main: './src/ping.ts', env: { DATABASE_URL: db.connectionUri } });
export type PingEnv = Railway.InferEnv<typeof Ping>;

// src/ping.ts
import type { PingEnv } from '../alchemy.run.ts';
export default { async fetch(_request: Request, env: PingEnv) { return new Response(env.DATABASE_URL); } };
```

- Alchemy and Cloudflare type a parameter the runtime passes, `env` of `fetch`, and no cast or global stands between app code and the value
- Railway's runtime passes the handler its `process.env` as that parameter (`InferEnv.ts:4-7`), and a long-running process with no handler, a Hetzner service, gets no type (row [09])

## [06]-[BRIEF_PEERS]

| [INDEX] | [PEER]     | [FACT]                                                                                                                                              | [SOURCE]                                                                                                              |
| :-----: | :--------- | :-------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Wasp       | `DATABASE_URL` reaches Prisma, and the writer validates other variables with a Zod schema, `server: { envValidationSchema }`                        | `wasp-lang/wasp@v0.26.1:web/docs/advanced/env-vars.md:97-101, 505-515`                                                |
|  [02]   | Wasp       | App code reads `env.STRIPE_API_KEY` from `wasp/server`, typed `z.infer` of that schema and validated at start                                       | `waspc/data/Generator/templates/sdk/wasp/server/env.ts:185-199`, `libs/sdk-core/src/env/validation.ts:5-16`           |
|  [03]   | Wasp       | `.wasp/out/types/app/sdk/register.ts` augments `wasp/types` with `typeof import(<schema>)`, and starters ignore `.wasp/`                            | `waspc/data/Generator/templates/types/app/sdk/register.ts:10-17`, `waspc/data/Cli/starters/skeleton/gitignore:1`      |
|  [04]   | Nitric     | `sql(name)`, `bucket(name).allow('read')`, `queue(name).allow('enqueue')`, and `secret(name)` declare in app code                                   | `nitrictech/node-sdk@v1.4.2:src/resources/sql.ts:129-132`, `bucket.ts:51`, `queue.ts:28`                              |
|  [05]   | Nitric     | Process receives `SERVICE_ADDRESS` alone, and `await db.connectionString()` asks a sidecar over gRPC                                                | `node-sdk@v1.4.2:src/constants.ts:14`, `sql.ts:95-110`                                                                |
|  [06]   | Convex     | `defineApp({ env: { GIPHY_KEY: v.string() } })` declares, and codegen writes a closed `type Env` from the CLI's analysis                            | `get-convex/convex-js@npm/1.51.0:src/cli/codegen_templates/server.ts:464-478`                                         |
|  [07]   | Convex     | Generated `env` is `(globalThis as unknown as { process: { env: Env } }).process.env`, a cast of the global                                         | `server.ts:60`                                                                                                        |
|  [08]   | Convex     | Declared variables must be present before a deploy, and `app.env.TYPO` throws when the config is evaluated                                          | `CHANGELOG.md:354-357`, `src/server/components/index.ts:586`                                                          |
|  [09]   | Railway    | Postgres exposes `DATABASE_URL`, `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`, and the consumer names its copy                          | <https://docs.railway.com/reference/variables>                                                                        |
|  [10]   | Render     | Blueprint row names its variable, `key: DATABASE_URL`, `fromDatabase: { name, property: connectionString }`                                         | <https://render.com/docs/blueprint-spec>                                                                              |
|  [11]   | Fly        | `fly postgres attach` sets `DATABASE_URL`, renamable by `--variable-name`; `fly storage create` sets `AWS_ENDPOINT_URL_S3`, `BUCKET_NAME`, and keys | `superfly/flyctl@v0.5.16:internal/command/postgres/attach.go:61-63`, <https://fly.io/docs/tigris/>                    |
|  [12]   | Vercel     | `vercel env pull` writes `.env.local`; Neon's integration sets `DATABASE_URL`, `DATABASE_URL_UNPOOLED`, and the libpq set                           | <https://vercel.com/docs/cli/env>, <https://neon.com/docs/guides/vercel-managed-integration>                          |
|  [13]   | T3 Env     | `createEnv({ server: { DATABASE_URL: z.url() }, runtimeEnv: process.env })` infers its result from the schema value                                 | mech 06.4[04], [05]                                                                                                   |
|  [14]   | Varlock    | `.env.schema` with comment decorators generates `env.d.ts`, augmenting `varlock/env`, `NodeJS.ProcessEnv`, and `ImportMetaEnv` by default           | `dmno-dev/varlock@varlock@1.25.0:packages/varlock/src/env-graph/lib/type-generation/emitters/ts.ts:206, 307, 361-377` |
|  [15]   | Varlock    | Its source: `@types/node` gives `process.env` "a base string index signature that declaration-merging can't remove"                                 | `ts.ts:165-172, 200-204`                                                                                              |
|  [16]   | Varlock    | `exposeEnv=local`, for monorepos, writes `export const ENV = _ENV as unknown as Readonly<CoercedEnvSchema>` and no global                           | `ts.ts:204-206, 354-356`                                                                                              |
|  [17]   | ArkEnv     | `export const env = arkenv({ DATABASE_URL: "string.url" })` infers its type, validates at start, and adds no global type                            | `yamcodes/arkenv@@arkenv/core@1.0.0-rc.4:packages/core/src/arkenv.ts:62-65, 139-160`                                  |
|  [18]   | ArkEnv     | Version 1 removed `ProcessEnvAugmented` and `ImportMetaEnvAugmented`                                                                                | `packages/vite-plugin/CHANGELOG.md:312`                                                                               |
|  [19]   | Pulumi ESC | Writer names each variable under `values.environmentVariables`, and `esc run <env> -- <cmd>` sets them                                              | `pulumi/esc@v0.26.0:environment.go:179-211`, `cmd/esc/cli/env_run.go:98-119`                                          |
|  [20]   | Pulumi ESC | `esc-sdk` returns `environmentVariables?: { [key: string]: string }`, typed per environment and never per key                                       | `pulumi/esc-sdk@v0.14.0:sdk/typescript/esc/raw/api.ts:266-286`                                                        |

## [07]-[COMPARISON]

Each peer with one database, bucket, queue, and setting, and what reaches app code. "Tool" or "writer" states who chose a variable's name:

| [INDEX] | [PEER]          | [DATABASE_REACHES]                                | [BUCKET_REACHES]                           | [SETTING_REACHES]           | [NAMES]                  |
| :-----: | :-------------- | :------------------------------------------------ | :----------------------------------------- | :-------------------------- | :----------------------- |
|  [01]   | SST             | `SST_RESOURCE_<Name>`, JSON of five properties    | `SST_RESOURCE_<Name>`, JSON `name`         | `Secret` as JSON `value`    | Tool prefix, writer name |
|  [02]   | Aspire          | `ConnectionStrings__<name>`, seven `<NAME>_<KEY>` | `<NAME>_URI`, container name               | Writer's `WithEnvironment`  | Tool, renamable          |
|  [03]   | Encore          | Nothing; client object, proxy URL on request      | Nothing; client object                     | `Secret<Name>` call         | Tool, opaque             |
|  [04]   | Alchemy, async  | Writer's key, one URL                             | Native binding (Cloudflare)                | Writer's key                | Writer                   |
|  [05]   | Alchemy, Effect | Hex-named variable, read by the binding           | Binding client                             | `Config` value              | Tool, opaque             |
|  [06]   | Cloudflare      | Binding object on `env`                           | R2 binding object                          | `vars` entry                | Writer                   |
|  [07]   | Wasp            | `DATABASE_URL`                                    | None                                       | Writer's key, Zod-validated | Tool and writer          |
|  [08]   | Nitric          | Nothing; `connectionString()` over gRPC           | Client object                              | Secret client               | Tool                     |
|  [09]   | Railway         | `DATABASE_URL` and the libpq set                  | Unverified                                 | Writer's key                | Writer                   |
|  [10]   | Render          | Writer's key, URL or one property                 | None                                       | Writer's key                | Writer                   |
|  [11]   | Fly             | `DATABASE_URL`                                    | `AWS_ENDPOINT_URL_S3`, `BUCKET_NAME`, keys | Writer's secret             | Tool, Postgres renamable |
|  [12]   | Pulumi ESC      | Writer's key                                      | Writer's key                               | Writer's key                | Writer                   |

What app code writes, when a wrong name fails, what is generated, and how a name is typed:

| [INDEX] | [PEER]                    | [APP_CODE_READS]                                   | [WRONG_NAME_FAILS]                         | [GENERATED]                                 | [MECHANISM]                              |
| :-----: | :------------------------ | :------------------------------------------------- | :----------------------------------------- | :------------------------------------------ | :--------------------------------------- |
|  [01]   | SST                       | `Resource.MyDatabase.host`                         | Compile with the file, else at read        | `sst-env.d.ts`, `sst.pyi`; commit optional  | Module augmentation, runtime SDK         |
|  [02]   | Aspire                    | `AddNpgsqlDataSource("db")`, `process.env.DB_URI`  | First resolve in C#, never in Node         | Nothing for app code                        | Text keys                                |
|  [03]   | Encore                    | `db.query`, `topic.publish`                        | Parse for unknown `named`, else first use  | `encore.gen/`, ignored, clients alone       | Runtime SDK object                       |
|  [04]   | Alchemy, async            | `env.DATABASE_URL` of a parameter                  | Compile                                    | Nothing                                     | `typeof` over the declaration            |
|  [05]   | Cloudflare                | `env.MY_KV` of a parameter or `cloudflare:workers` | Compile with the file                      | `worker-configuration.d.ts`, commit advised | Global augmentation                      |
|  [06]   | Cloudflare config         | Same                                               | Compile                                    | `.cloudflare/types/index.d.ts`, ignored     | `typeof` inside a generated global       |
|  [07]   | Wasp                      | `env.STRIPE_API_KEY` of `wasp/server`              | Compile, and start for a value             | `.wasp/out/`, ignored                       | `typeof` in a generated augmentation     |
|  [08]   | Convex                    | `env.GIPHY_KEY` of `_generated/server`             | Compile, and deploy for a value            | `convex/_generated/`, committed             | Generated `.d.ts`, cast of `process.env` |
|  [09]   | Varlock                   | `ENV.X`, or `process.env.X`                        | Compile for `ENV`, never for `process.env` | `env.d.ts`, commit optional                 | Global augmentation, or a cast           |
|  [10]   | ArkEnv, T3 Env            | `env.DATABASE_URL` of the app's `env.ts`           | Compile, and start for a value             | Nothing                                     | Inference from a schema value            |
|  [11]   | Railway, Render, Fly, ESC | `process.env.DATABASE_URL`                         | First read                                 | Nothing                                     | Text keys                                |

## [08]-[USER_REPORTS]

Issues read on 2026-11-24, beside those mech section 07 and cons section 10 list:

| [INDEX] | [ISSUE]                            | [STATE] | [REPORT]                                                                                                          |
| :-----: | :--------------------------------- | :------ | :---------------------------------------------------------------------------------------------------------------- |
|  [01]   | `anomalyco/sst#6825`               | Closed  | Windows upper-cased `SST_RESOURCE_theSomething`, so a linked name was "not linked" (2026-04-28)                   |
|  [02]   | `anomalyco/sst#5337`, `#4130`      | Closed  | Kebab-case component name broke linking in a Next.js build (2025-01-12)                                           |
|  [03]   | `anomalyco/sst#5628`               | Closed  | `Resource` typing broke across packages of a monorepo after an SST upgrade (2025-03-29)                           |
|  [04]   | `anomalyco/sst#6000`               | Open    | Generated property types are `string` where a writer wants literal types (2025-07-23)                             |
|  [05]   | `anomalyco/sst#5351`               | Open    | Linked bucket reads "not linked" in a task (2025-01-17)                                                           |
|  [06]   | `microsoft/aspire#6680`            | Open    | `ConnectionStrings__project-cache` is dropped in Codespaces, since the name holds `-` (2024-11-14)                |
|  [07]   | `microsoft/aspire#19063`           | Open    | Hours spent finding why apps in Azure read no connection string, over `-` and `_` in names (2026-07-27)           |
|  [08]   | `microsoft/aspire#16280`           | Closed  | Non-.NET consumers must parse a composite connection string to get one endpoint (2026-04-17)                      |
|  [09]   | `microsoft/aspire#8678`            | Open    | Entity Framework cannot create migrations when it expects variables through Aspire (2025-04-09)                   |
|  [10]   | `microsoft/aspire#14416`, `#15877` | Open    | Yarn and pnpm workspaces unsupported, and generated Dockerfiles break workspaces (2026-02-09, 2026-04-04)         |
|  [11]   | `encoredev/encore#2272`            | Closed  | Cross-service publish fails at run time with "topic not configured", missed by static analysis (2026-02-07)       |
|  [12]   | `encoredev/encore#1611`, `#1879`   | Closed  | Better Auth and `drizzle-kit` fail outside the runtime: "The ENCORE_RUNTIME_LIB environment variable is not set"  |
|  [13]   | `encoredev/encore#2650`, `#2651`   | Open    | Query through `connectionString` and Drizzle costs about 44 ms locally, a connection 2 s on Windows (2026-11-11)  |
|  [14]   | `encoredev/encore#311`             | Open    | Asks for a way to run commands with a service's secrets and database URI (2022-07-17)                             |
|  [15]   | `alchemy-run/alchemy#95`           | Closed  | `InferEnv` gave `[x: string]: Fetcher \| R2Bucket \| ...`: "The key is not literal and the value is not narrowed" |
|  [16]   | `alchemy-run/alchemy#1696`         | Closed  | `InferEnv` on the class-form Worker gave brand fields and no bindings (2026-09-18)                                |
|  [17]   | `alchemy-run/alchemy#2672`         | Closed  | Async Workers binding each other type-check, then `alchemy dev` runs out of memory (2026-10-27)                   |
|  [18]   | `wasp-lang/wasp#4093`, `#4100`     | Open    | Client env validation starts a Vite instance to import the schema; editors suggest imports from `.wasp/out`       |
|  [19]   | `dmno-dev/varlock#582`, `#848`     | Closed  | `declare module 'varlock/env'` breaks monorepos, and each package needed its own type (2026-04-10, 2026-06-30)    |
|  [20]   | `get-convex/convex-js#53`          | Closed  | "Type instantiation is excessively deep" in a monorepo (2025-07-09)                                               |

- Aspire users asked for no typed configuration in JavaScript or Python: searches for "typed configuration javascript", "strongly typed environment variables", and `"ConnectionStrings__" python` found nothing
- Railway and Render keep no public tracker on GitHub, so no report of theirs was read

## [09]-[VARIABLE_FORMS]

What a PostgreSQL database reaches a process as, across peers:

| [INDEX] | [FORM]                              | [PEERS]                                                               |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | One URL                             | Wasp, Fly, Render's `connectionString`, Alchemy async                 |
|  [02]   | One URL and the libpq set           | Railway, Vercel with Neon                                             |
|  [03]   | One variable per property and a URL | Aspire, with a connection string beside them; `SHAPE.md` section 05.1 |
|  [04]   | One JSON value per resource         | SST                                                                   |
|  [05]   | No variable app code reads          | Encore, Nitric, Alchemy Effect                                        |
|  [06]   | Whatever the writer names           | Pulumi ESC, Render, Alchemy async                                     |

What each client a consumer brings reads with no code, and what it takes:

| [INDEX] | [CLIENT] | [READS_UNPREFIXED]                                                                           | [TAKES]                                           | [SOURCE]                                                                    |
| :-----: | :------- | :------------------------------------------------------------------------------------------- | :------------------------------------------------ | :-------------------------------------------------------------------------- |
|  [01]   | `pg`     | `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`; never `DATABASE_URL`               | `connectionString` URL, or five fields            | `pg@8.23.1:lib/connection-parameters.js:9-15, 59`                           |
|  [02]   | psycopg  | `PG*` set, through libpq                                                                     | URL or `key=value` conninfo                       | <https://www.postgresql.org/docs/current/libpq-envars.html>                 |
|  [03]   | Npgsql   | `PGUSER`, `PGPASSWORD`, and TLS variables; `PGHOST`, `PGPORT`, `PGDATABASE` undocumented     | `Host=...;Port=...` connection string             | <https://www.npgsql.org/doc/connection-string-parameters.html>              |
|  [04]   | `sqlx`   | `PgConnectOptions::new()` reads the libpq set; `query!` reads `DATABASE_URL` at compile time | URL                                               | `sqlx-postgres-0.9.1/src/options/mod.rs:68-113`                             |
|  [05]   | AWS SDKs | `AWS_ENDPOINT_URL_S3`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`            | Endpoint, region, and keys as fields; no URL form | <https://docs.aws.amazon.com/sdkref/latest/guide/feature-ss-endpoints.html> |

Facts that bear on `ZIRBANA_<KEY>_<PROPERTY>`:
- Aspire injects the same shape, `<NAME>_<PROPERTY>` per property with a URI among them, chosen by the tool, and added it in October 2025 for Node consumers (section 03 rows [03], [15])
- Aspire's names carry no prefix, and its .NET consumers read `ConnectionStrings__<name>`, the section `GetConnectionString` binds with no package (section 03 row [16])
- Prefixed name is read natively by no client: `pg`, libpq, `sqlx`, and the AWS SDKs read unprefixed names alone, so with a prefix app code passes each value to its client
- URL serves `pg`, psycopg, `sqlx`, and Redis clients in one argument, and no S3 client reads a bucket as a URL, so a bucket needs properties under every form
- JSON value per resource is read by no client: SST's own example passes five fields to `pg` (section 02)
- Unprefixed libpq names hold one database per process: a second `postgres` request has no names of its own
- Every peer that injects a fixed name for a database injects a URL, and only Aspire and this product's specs inject `HOST` and `PORT` beside it under the resource's own name

## [10]-[TYPEOF]

Peers that type app code from a declaration value in TypeScript:

| [INDEX] | [PEER]                | [FORM]                                                                      | [WHERE_THE_TYPE_LANDS]                    |
| :-----: | :-------------------- | :-------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | Alchemy, async        | `Railway.InferEnv<typeof Ping>`, `Cloudflare.InferEnv<typeof Worker>`       | Handler parameter                         |
|  [02]   | `@cloudflare/config`  | `InferEnv<UnwrapConfig<typeof config>>`, with `defineWorker<const TInput>`  | Parameter, or global `Cloudflare.Env`     |
|  [03]   | Wasp                  | `typeof import(<schema>)` in a generated augmentation                       | `env` of `wasp/server`, validated         |
|  [04]   | T3 Env, ArkEnv        | Return type inferred from a schema value                                    | `env` the app exports, validated at start |
|  [05]   | Convex, tRPC, Drizzle | `typeof schema`, `typeof appRouter`, `$inferSelect` (mech 06.3, 06.4, 06.7) | Data and procedures, not variables        |

Peers that avoided `typeof`, and what they do in its place:
- SST writes a module augmentation from deployed values after each stack run, since its config is a program whose outputs exist only after a deploy (section 02 rows [10], [11])
- `wrangler types` writes a global augmentation from a JSON or TOML config, which holds no TypeScript value
- Convex writes a closed `Env` from the CLI's analysis of `convex.config.ts`, then casts `process.env` to it (section 06 rows [06], [07])
- Encore returns the client from the declaration itself, so no name reaches app code to type
- Aspire, Railway, Render, Fly, and ESC type nothing

Facts on a cast and a global:
- Cast of `process.env` to a closed type is what Convex generates and what Varlock's `exposeEnv=local` writes (section 06 rows [07], [16])
- Global augmentation of `ProcessEnv` keeps `@types/node`'s index signature, so a misspelled name reads `string | undefined` with no error (section 06 row [15], mech 03.1[10])
- Global augmentation fails across apps of one program in Cloudflare (mech 07[08]), Varlock (section 08 row [19]), and SST (mech 06.1[10]), and Varlock and ArkEnv moved away from it (section 06 rows [16], [18])
- Wasp, T3 Env, and ArkEnv check each value at start in a runtime package; Convex checks at deploy; SST and Alchemy's Effect form throw at the first read; a cast checks nothing at run time
- `typeof` loses key names where the declaring builder widens them: Alchemy's `#95` and `#1696` are that fault, and Alchemy's Railway builder takes `const` to keep them (section 05 row [06])

## [11]-[SURFACE]

What each TypeScript form needs, counted from the specs and peers above. "Per command" is what the engine writes on each command that starts from a definition:

| [INDEX] | [FORM]                                      | [GENERATOR_WRITES]                          | [PACKAGE_HOLDS]                                  | [PER_COMMAND]                              | [PER_APP]                           | [PER_FILE]         |
| :-----: | :------------------------------------------ | :------------------------------------------ | :----------------------------------------------- | :----------------------------------------- | :---------------------------------- | :----------------- |
|  [01]   | Decided: cast to `Variables<typeof app>`    | Generic `app`, a property list per category | `Variables`, a name mapping in template literals | `zirbana.d.ts` per app of another language | One `env.ts`                        | One import         |
|  [02]   | Global `ProcessEnv` augmentation            | Same as [01]                                | Same as [01]                                     | Same as [01]                               | One `declare global` block          | None               |
|  [03]   | Writer-named `env` map, `InferEnv` style    | Generic `app` over an `env` map             | `{ [K in keyof E]: string }`                     | Same as [01]                               | One line per variable, and `env.ts` | One import         |
|  [04]   | One JSON value per key                      | Generic `app`, a property list per category | Record type per key, and a parse                 | Same as [01]                               | Parse per key, or a runtime package | One import         |
|  [05]   | Runtime SDK and generated augmentation, SST | One type writer per language                | Runtime package in production                    | `.d.ts` per app, every command             | Nothing                             | One import         |
|  [06]   | Declared value is the client, Encore        | Client per category per language            | Clients, a runtime, a parser                     | Runtime config                             | Nothing                             | Declaration import |
|  [07]   | Plain documented names                      | Nothing                                     | Nothing                                          | Nothing                                    | Nothing                             | One read per name  |

What each form gives at a wrong or missing name:

| [INDEX] | [FORM]    | [MISSPELLED_NAME]               | [MISSING_VALUE]                    | [PRODUCTION_PACKAGE] | [TWO_APPS_ONE_PROGRAM] |
| :-----: | :-------- | :------------------------------ | :--------------------------------- | :------------------- | :--------------------- |
|  [01]   | Decided   | Compile                         | `undefined` typed `string`, at use | None                 | Separate               |
|  [02]   | Global    | Passes as `string \| undefined` | `undefined`, typed so              | None                 | Merged                 |
|  [03]   | `env` map | Compile                         | `undefined` typed `string`, at use | None                 | Separate               |
|  [04]   | JSON      | Compile through the record type | Parse error at the parse           | None or one          | Separate               |
|  [05]   | SST       | Compile with the file           | Throws at read                     | One                  | Merged                 |
|  [06]   | Encore    | Parse                           | Fails at first use                 | One                  | Not applicable         |
|  [07]   | Plain     | First read                      | `undefined` at use                 | None                 | Not applicable         |

- Rows [01] to [04] read the document's key list from the declaration in TypeScript and need a `.d.ts` beside a TypeScript app under another language's definition, as decision [345] states
- Row [03] moves naming to the writer: each variable is one line of the declaration, and its value names a property (`DATABASE_URL: db.url`), as Alchemy, Render, Railway, and ESC take it
- Row [04] is the one form whose variable names split back into key and property with no key list, which cons 13[03] found absent from row [01]
- Python, C#, and Rust read the document under every row, so these counts change their generated files only in the names those files read

## [12]-[FORMS_TO_TRY]

Forms worth a trial with the real compilers, for `research/accessor-shapes.md`:
1. Whether a type parameter without `const` keeps `needs` and `settings` keys on `app`, so that `const` is needed only where a literal value matters (a setting's default), against SHAPE:440
2. Whether `app<N extends { readonly [key: string]: Request }>` keeps each request's category when a request builder returns `Request` and when it returns its own member type, since `Variables` reads the category
3. `process.env as Variables<typeof app>` under `exactOptionalPropertyTypes` and `noUncheckedIndexedAccess`: whether it compiles, and what a read types as
4. Railway-style `env` map: `app('portfolio', node('./apps/portfolio'), { needs: { db: postgres() }, env: { DATABASE_URL: needs.db.url } })`, whether a builder can type `needs.db.url` as a reference before `needs` exists, and what `InferEnv` gives
5. Typed binding in place of a cast, `export const env: Partial<Variables<typeof portfolio>> = process.env`, whether it compiles with no cast, and whether a misspelled read fails while each read types `string | undefined`
6. Apps sharing one `tsconfig.json` program, each with its own `env.ts`, checked for separate key sets under `tsc --build`, against the global form of row [02] of section 11
7. `tsc --extendedDiagnostics` over an `import type` of an app value whose module imports a backend definition of many apps, the cost Convex `#154` and Drizzle `#870` report

```typescript
// Trial 5, a checked assignment in place of the cast
import type { Variables } from 'zirbana';
import type { portfolio } from '../app.ts';

export const env: Partial<Variables<typeof portfolio>> = process.env;
```

## [13]-[CORRECTIONS]

Rows of the earlier research files that these readings change:

| [INDEX] | [ROW]                    | [EARLIER]                                                           | [FACT]                                                                                                                             |
| :-----: | :----------------------- | :------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | cons 10, row [01] source | Python's `sst.pyi` "types every resource `Any`"                     | It types each field `str`, `int`, `float`, `bool`, or `Any` from deployed values (section 02 row [12])                             |
|  [02]   | cons 10, row [11] source | `ResourceBuilderExtensions.cs:1335-1340, 1401-1409, 1460-1467`      | At `v17.0.0` the lines are 1361-1407 and 1462-1468, and 1335-1340 is custom dispatch                                               |
|  [03]   | cons 10, row [05]        | `@cloudflare/config` generates no file                              | Wrangler writes `.cloudflare/types/index.d.ts` under `--experimental-new-config` (section 05 rows [15], [16])                      |
|  [04]   | mech 06.5[03]            | `ENCORE_RUNTIME_CONFIG` is a base64 protobuf                        | Protobuf for TypeScript and JSON for Go, either one optionally `gzip:` (section 04 row [08])                                       |
|  [05]   | mech 05.5[06]            | Encore under a runtime package where a wrong name fails at run time | Wrong `named` reference fails at parse, and a resource missing from a process's config at first use (section 04 rows [11] to [13]) |
|  [06]   | mech 06.6[04]            | `Projects.<Name>` classes of an AppHost                             | Obsolete in `v17.0.0` (section 03 row [20])                                                                                        |
|  [07]   | cons 10, row [11] form E | Aspire matches plain variables                                      | Aspire injects a connection string, `<NAME>_<PROPERTY>` per property, and service variables to every consumer by default           |

## [14]-[UNVERIFIED]

- Unverified: whether `NpgsqlDataSource.Create` accepts the `postgresql://` URI that Aspire's docs pass it; settled by a trial on the pinned Npgsql
- Unverified: whether Npgsql reads `PGHOST`, `PGPORT`, and `PGDATABASE`, which its documented parameter list omits; settled by a connection with an empty connection string and those variables set
- Unverified: Aspire's variables on a running AppHost, read here from code and manifest goldens alone; settled by `aspire run` on `playground/TypeScriptAppHost`
- Unverified: whether Encore's TypeScript parser refuses `new SQLDatabase` inside a function, where only secrets showed such a check; settled by `encore check` on a scratch app
- Unverified: Railway's behavior on a misspelled `${{...}}` reference and its bucket variables; settled by a test project
- Unverified: what Nitric's `connectionString()` does for an undeclared name; settled by `nitric start` with a mismatched `sql()` name
- Unverified: whether Fly's `fly storage create` sets `AWS_REGION`; settled by `fly secrets list` after creating a bucket
- Unverified: Wasp `v0.27.0-rc.1` of 2026-11-23, which this file did not read; settled by `wasp-lang/wasp@v0.27.0-rc.1:web/docs/advanced/env-vars.md`
- Issue searches stopped short under GitHub's search limit in Encore and Aspire, and Tavily refused its calls, so section 08 is a sample
