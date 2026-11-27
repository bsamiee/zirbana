# [ACCESSORS_CSHARP]

Facts on what the accessors of phase [06] are in C# as that language's own practice: the client package of each store, what the generated file hands app code and who owns each client, how the file is typed and found, how values reach a process and fail, how a test replaces them, and how C# peers do each, read on 2026-11-24 from each package at its newest release on NuGet, from source at its tag, and by trial on this Mac with the .NET SDK 11.0.100, C# 15, and stores in containers named `zirbana-trial-cs-...`, every one removed after. It starts where `research/accessor-mechanisms.md`, `accessor-consumers.md`, `accessor-peers.md`, and `accessor-shapes.md` stop and repeats none of their rows, and it reads no file of the TypeScript, Python, or Rust accessor research. Where the file's types sit (their namespace) and how a test project reads them belong to `research/csharp-app-file.md`, and this file states only what its facts need of that answer. Spec files read: `CLAUDE.md`, `BRIEF.md`, and `STANDARD.md` whole, `SHAPE.md` sections 03.3, 03.6, and 04 to 09, `DESIGN.md` section 06.4 and decisions [16], [56], [57], [246], [247], [269], [284] to [298], [331] to [336], [344] to [353], [376], [388], and [393], `research/phase-06-plan.md` slices S10 to S12 with their gaps, and open rows [73], [94], and [119]. A citation is `<owner>/<repo>@<tag>:<path>:<line>` for source, `<id> <version>` for a package's files, and `trial` with a section and row for a run of section 08. Rows record facts; section 09 alone holds a recommendation, as `research/accessor-shapes.md` section 06 does, because the question asked for one, and it changes no governing file.

## [01]-[VERSIONS]

| [INDEX] | [PACKAGE]                                               | [NEWEST]                         | [DATE]     | [NOTE]                                                             |
| :-----: | :------------------------------------------------------ | :------------------------------- | :--------- | :----------------------------------------------------------------- |
|  [01]   | .NET SDK, C# compiler                                   | 11.0.100, Roslyn 5.12.0, C# 15   | 2026-11-10 | `-langversion:?` lists `15.0 (default)` and `preview`              |
|  [02]   | `Npgsql`                                                | 11.0.0                           | 2026-11-20 | `net10.0` alone, PostgreSQL license                                |
|  [03]   | `Npgsql.DependencyInjection`                            | 10.0.4, no 11                    | 2026-11-20 | Merged into `Npgsql` 11                                            |
|  [04]   | `Valkey.Glide`                                          | 1.2.0                            | 2026-11-18 | `net8.0`, native `libglide_rs` per runtime                         |
|  [05]   | `StackExchange.Redis`                                   | 3.4.35 stable, 4.0.165-alpha     | 2026-11-12 | 4.0 alphas from 2026-11-13                                         |
|  [06]   | `AWSSDK.S3`, `AWSSDK.Core`                              | 4.1.2.1, 4.1.1.2                 | 2026-11-24 | `net11.0` among its targets                                        |
|  [07]   | `Minio`                                                 | 7.0.0                            | 2025-11-05 | No release in a year                                               |
|  [08]   | `Npgmq`, `Pgmq`                                         | 1.13.0, 2.6.0                    | 2026-11-17 | `Npgmq` of 2026-04-21, both on `Npgsql` 10                         |
|  [09]   | `Aspire.Npgsql`, `Aspire.StackExchange.Redis`           | 17.0.0                           | 2026-11-18 | `Npgsql.DependencyInjection` 10.0.3, `StackExchange.Redis` 2.13.17 |
|  [10]   | `Microsoft.Extensions.Hosting`, `.Configuration.Binder` | 11.0.0                           | 2026-11-10 | In `Microsoft.AspNetCore.App`, a package elsewhere                 |
|  [11]   | `Microsoft.AspNetCore.Mvc.Testing`                      | 11.0.0                           | 2026-11-10 | `WebApplicationFactory<T>`                                         |
|  [12]   | `xunit.v3`, `MSTest`, `TUnit`                           | 4.0.3, 4.5.3, 1.87.12            | 2026-11-19 | All on Microsoft.Testing.Platform 2.5                              |
|  [13]   | `Steeltoe.Connectors`                                   | 4.3.1                            | 2026-11-06 | Peer of section 07                                                 |
|  [14]   | PgBouncer, PostgreSQL, Valkey, SeaweedFS, RustFS        | 1.26.1, 19.0, 9.2.0, 4.55, 1.0.6 | 2026-11-24 | Trial stores                                                       |

## [02]-[CLIENTS]

### [02.1]-[POSTGRESQL]

`Npgsql` is the one maintained ADO.NET provider for PostgreSQL, and Aspire, Steeltoe, Entity Framework Core's provider, Dapper, and linq2db all run over it.

| [INDEX] | [FACT]                                                                                                                       | [SOURCE]                                                                            |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Startup message sends protocol 3.0 alone, so no 3.2 feature (longer cancel key) is negotiated                                | `npgsql/npgsql@v11.0.0:src/Npgsql/Internal/NpgsqlConnector.FrontendMessages.cs:414` |
|  [02]   | No OAuth authentication exists; `Require Auth` and `Channel Binding` are keywords                                            | `rg -i oauth src` at that tag, empty; `NpgsqlConnectionStringBuilder.cs:711-737`    |
|  [03]   | `NpgsqlDataSource.Create("postgresql://…")` throws `ArgumentException`: Npgsql reads keyword strings alone                   | Trial 08[01]                                                                        |
|  [04]   | Environment fallbacks are `PGUSER`, `PGPASSWORD`, `PGPASSFILE`, and TLS files; no `PGHOST`, `PGPORT`, or `PGDATABASE`        | `src/Npgsql/PostgresEnvironment.cs:9-40`                                            |
|  [05]   | `AddNpgsqlDataSource` and `AddNpgsqlSlimDataSource` now sit in `Npgsql`, registering a singleton data source and keyed forms | `src/Npgsql/NpgsqlServiceCollectionExtensions.cs:30-232`, 11.0 release notes        |
|  [06]   | Multiplexing and the large object API left in 11.0                                                                           | `npgsql/doc:conceptual/Npgsql/release-notes/11.0.md`                                |
|  [07]   | `IsAotCompatible` holds for every project of `src`, and a native AOT publish raised no warning from it                       | `src/Directory.Build.props:5`, trial 08[06]                                         |
|  [08]   | Explicit `PrepareAsync` and `Max Auto Prepare=20` through PgBouncer 1.26.1 in transaction mode answered every statement      | Trial 08[02]                                                                        |
|  [09]   | PgBouncer 1.26.1 defaults `max_prepared_statements` to 200, so protocol-level prepares pass with no setting                  | `pgbouncer/pgbouncer@pgbouncer_1_26_1:src/main.c:305`                               |
|  [10]   | `NpgsqlBatch` sends statements in one round trip, the client's pipelining                                                    | `src/Npgsql/NpgsqlBatch.cs`                                                         |

### [02.2]-[VALKEY]

| [INDEX] | [CONCERN]           | [VALKEY_GLIDE_1_2_0]                                                               | [STACKEXCHANGE_REDIS_3_4_35]                              |
| :-----: | :------------------ | :--------------------------------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Owner               | Valkey organization, `valkey-io/valkey-glide-csharp`, Apache-2.0                   | Stack Exchange, MIT, 1.36 billion downloads               |
|  [02]   | Core                | Rust `libglide_rs` over FFI, 14.9 MB on macOS arm64, glibc 2.17 on Linux           | Managed code alone                                        |
|  [03]   | Runtimes            | `linux-x64`, `linux-arm64`, `osx-*`, `win-*`; no `linux-musl`                      | Any                                                       |
|  [04]   | Valkey 9 commands   | `DELIFEQ`, `SET … IFNE`, `HSETEX`, `HGETDEL`, stream claims (release v1.2.0 notes) | Unverified                                                |
|  [05]   | RESP3               | `WithProtocolVersion(RESP3)`                                                       | `protocol=resp3` in its string, server reported `Resp3`   |
|  [06]   | Client-side caching | `WithClientSideCache(ClientSideCacheConfig)`, server-assisted tracking and metrics | Unverified                                                |
|  [07]   | Address form        | Builder of host, port, user, password; no URI parser                               | `host:port,user=,password=`; `redis://` fails to connect  |
|  [08]   | Second surface      | `Valkey.Glide.ConnectionMultiplexer` and `ConfigurationOptions.Parse` of SE's form | None                                                      |
|  [09]   | Native AOT          | Runs, with IL3050 in `FFI.StructToPtr` and IL2026 in `PubSubMessage.ToString`      | Unverified: no `IsAotCompatible` mark                     |
|  [10]   | Ecosystem           | No Aspire client component                                                         | Aspire, `HybridCache`'s distributed cache, output caching |
|  [11]   | Server errors       | Logs each at `ERROR` to standard error through its Rust logger                     | Exception alone                                           |

- Both refused a key outside the ACL user's `~api:*` with `NOPERM`, and GLIDE's SE-form `ConfigurationOptions.Parse("host:port,user=api,password=…")` connected (trial 08[03])
- Aspire 17.0.0 holds `Aspire.StackExchange.Redis` and its caching forms and no Valkey or GLIDE component (`microsoft/aspire@v17.0.0:src/Components`)

### [02.3]-[OBJECT_STORAGE]

`AWSSDK.S3` is the one maintained S3 client of .NET: `Minio` 7.0.0 of 2025-11-05 has no later release.

| [INDEX] | [CASE]                                                                    | [SEAWEEDFS_4_55] | [RUSTFS_1_0_6]   |
| :-----: | :------------------------------------------------------------------------ | :--------------- | :--------------- |
|  [01]   | `PutObject` under the default `RequestChecksumCalculation.WHEN_SUPPORTED` | 200              | 200              |
|  [02]   | `GetObject` under the default response validation                         | Body read        | Body read        |
|  [03]   | `IfNoneMatch = "*"`, second write of one key                              | 412 precondition | 412 precondition |
|  [04]   | `GetPreSignedURLAsync`, then a plain `GET`                                | 200              | 200              |
|  [05]   | `TransferUtility` multipart, 12 MB in 5 MB parts                          | 12,582,912 bytes | 12,582,912 bytes |

- `AWSSDK.Core` 4.1.1.1 documents `WHEN_SUPPORTED` as the default of `RequestChecksumCalculation` (`AWSSDK.Core.xml:11196-11200`), and neither store refused it, so no checksum setting is needed for these two members
- `ServiceURL` at `127.0.0.1` addresses by path with `ForcePathStyle` unset, while `localhost` with it unset answered a listing of no keys and no error (trial 08[05]), so a client of a host name needs `ForcePathStyle = true`
- `AuthenticationRegion` sets the signing region a custom `ServiceURL` lacks, and decision [333] fixes it at `us-east-1`
- `AWSSDK.Core` reads `AWS_ENDPOINT_URL_S3` and `AWS_ACCESS_KEY_ID` unprefixed, so `ZIRBANA_` names reach it only through code

### [02.4]-[QUEUE]

| [INDEX] | [FACT]                                                                                                                                                    | [SOURCE]                          |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------- |
|  [01]   | `Npgmq` 1.13.0 depends on `Npgsql` 10.0.2 and `Npgsql.DependencyInjection` 10.0.2, and `Pgmq` 2.6.0 on `Npgsql` 10.0.3                                    | Each `.nuspec`                    |
|  [02]   | `Npgsql` 11 beside `Aspire.Npgsql` 17.0.0 or `Npgmq` 1.13.0 resolves `Npgsql.DependencyInjection` 10.0.3, and `services.AddNpgsqlDataSource` fails CS0121 | Trial 08[04]                      |
|  [03]   | Aspire's own `builder.AddNpgsqlDataSource("db", …)` compiles in that project                                                                              | Trial 08[04]                      |
|  [04]   | Queue `URL` is `postgresql://…` (decision [287]), which Npgsql refuses (section 02.1 row [03]), so a send through Npgsql needs its keyword form           | Decision [287], trial 08[01]      |
|  [05]   | `Zirbana.Worker`'s queue API is unbuilt (phase [W3]), and SHAPE section 07.2 draws `Queue<Upload>(r.Uploads)`                                             | `STANDARD.md` section 06 row [W3] |

## [03]-[HANDOVER]

What a generated file can hand app code, with C#'s own terms for each:

| [INDEX] | [FORM]                                    | [LIFETIME_AND_POOL]                                           | [TEST_REPLACES]                                  | [FILE_IMPORTS]                              |
| :-----: | :---------------------------------------- | :------------------------------------------------------------ | :----------------------------------------------- | :------------------------------------------ |
|  [01]   | Values record, read from `IConfiguration` | App code registers each client in the container, singleton    | Host settings through `UseSetting`, per host     | `Microsoft.NETCore.App` alone               |
|  [02]   | Values record, read from `Environment`    | Same                                                          | Process environment, shared by every test        | `Microsoft.NETCore.App` alone               |
|  [03]   | Options class bound from `IConfiguration` | Same, validated by `ValidateOnStart`                          | Any configuration source                         | `Microsoft.Extensions.Configuration.Binder` |
|  [04]   | Ready client, registered by the file      | File registers `NpgsqlDataSource`, `GlideClient`, `IAmazonS3` | `ConfigureTestServices` replacing a registration | Each client package                         |
|  [05]   | Integration call per key, Aspire's form   | Integration registers, with health checks and telemetry       | `ConnectionStrings:<key>` through configuration  | `Aspire.*` packages                         |

Facts that decide among them:
- C# has no optional import: a file naming `Npgsql.NpgsqlDataSource` in an app that lacks the package fails CS0246, so forms [04] and [05] need the engine to read the app's package references before it writes
- `Microsoft.NETCore.App` 11.0.0 holds `Microsoft.Extensions.Configuration.Abstractions`, `.DependencyInjection.Abstractions`, `.Hosting.Abstractions`, `.Logging.Abstractions`, `.Options`, and four other abstractions, where 9.0.23 holds none, so a bare `net11.0` console project compiles a file naming `IConfiguration` and extending `IHostApplicationBuilder` with no package (trial 08[10])
- `Microsoft.Extensions.Configuration.Binder`, `.Hosting`, and `.Configuration.EnvironmentVariables` stay packages outside `Microsoft.AspNetCore.App`, so form [03]'s `Bind` needs one in a console project
- Steeltoe resolves a client it does not reference by `Assembly.Load` and `Activator.CreateInstance` (`SteeltoeOSS/Steeltoe@4.3.1:src/Common/src/Common/DynamicTypeAccess/PackageResolver.cs:54,79`, `TypeAccessor.cs:27`), the run-time form of an optional dependency, which native AOT cannot keep
- `NpgsqlDataSource`, `GlideClient`, and `IAmazonS3` are each safe for concurrent use and are registered once per process, so the container owns every pool and disposes it at host stop
- Short-lived processes (`exec`, a job) pay the first connection of each pool; `POOL_URL` puts PgBouncer before the server, and `GlideClient.CreateClient` is asynchronous, so a registration of GLIDE blocks on it or moves it into a hosted service
- Records are immutable and shared across threads with no lock, and `Load` reads every variable at its call, as decision [297] states
- Engine depends on no client package under forms [01] and [02]: the file compiles with `System`, `System.Data.Common`, `System.Text`, and the abstractions of `Microsoft.NETCore.App` alone, and the app installs each client it chooses

## [04]-[FILE]

What the C# compiler, analyzers, and tools do with an engine-written file at `zirbana/Zirbana.g.cs` (decision [346]), tried on the sketch of section 09:

| [INDEX] | [FACT]                                                                                                                                                                          | [SOURCE]     |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :----------- |
|  [01]   | `// <auto-generated/>` keeps every analyzer off the file: `AnalysisLevel=latest-all` with warnings as errors raised nothing in it, and CA1050 hit a global type of `Program.cs` | Trial 08[06] |
|  [02]   | Records' generated `ToString` prints every member, a password and a secret included; a `private bool PrintMembers(StringBuilder)` in a sealed record replaces it                | Trial 08[06] |
|  [03]   | `public static implicit operator (string Store, string Url, string Name)(UploadsValues link)` lets a binding take a tuple and never name a type of the app's file               | Trial 08[06] |
|  [04]   | `Store => "postgres"` states the member word as a constant member, since C# has no string literal type                                                                          | Trial 08[06] |
|  [05]   | Raw string literals hold each `fixtures` entry's document form as a `const string` with no escaping                                                                             | Trial 08[06] |
|  [06]   | `System.Data.Common.DbConnectionStringBuilder` quotes each keyword value, so the file writes Npgsql's form from a `postgresql://` URL with no package                           | Trial 08[06] |
|  [07]   | Native AOT publish of the app raised no IL warning from the file or from `Npgsql` and `AWSSDK.S3`, and the 23 MB binary served every store                                      | Trial 08[07] |
|  [08]   | Roslyn's language server watches `**/*{.cs,.cshtml,.razor}` of the project folder and reads a rewrite on `workspace/didChangeWatchedFiles` alone, with no build or restart      | Trial 08[09] |

- `#nullable enable` after the header keeps nullable checking on, as `research/accessor-mechanisms.md` 03.3[11] found
- C# 15 adds `union` types and closed hierarchies (`ARCHITECTURE.md` section 07 row [10]); the file holds records of text and ports, and no member of it needs either

## [05]-[CONFIGURATION]

| [INDEX] | [FACT]                                                                                                                                                                                                              | [SOURCE]                   |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------- |
|  [01]   | `WebApplication.CreateBuilder`, `CreateSlimBuilder`, and `Host.CreateApplicationBuilder` read environment variables into `IConfiguration`, and `ZIRBANA_DB_HOST` is one flat key (decision [388])                   | `accessor-consumers.md` 03 |
|  [02]   | `Resources.Load(builder.Configuration)` reads that key, so any configuration source (a variable, a test's host setting) gives the value                                                                             | Trial 08[06], 08[08]       |
|  [03]   | `WebApplicationFactory.WithWebHostBuilder(b => b.UseSetting(k, v))` reaches `builder.Configuration` before `Program.cs` reads it                                                                                    | Trial 08[08]               |
|  [04]   | `ConfigureAppConfiguration(c => c.AddInMemoryCollection(…))` arrives after `Program.cs` reads it, and both tests failed `ZIRBANA_DB_HOST is not set`                                                                | Trial 08[08]               |
|  [05]   | Missing variable stops the process with `Unhandled exception. System.InvalidOperationException: ZIRBANA_CACHE_PREFIX is not set` and a stack trace                                                                  | Trial 08[06]               |
|  [06]   | Options form binds a flat name to a property through `[ConfigurationKeyName("ZIRBANA_DB_HOST")]`, validated at start by `ValidateOnStart`, and the binding generator that `PublishAot` turns on replaces reflection | Not tried, section 11      |
|  [07]   | `OptionsValidationException` names every failed member in one message, where `Load` names the first missing variable (decision [297])                                                                               | Not tried, section 11      |

## [06]-[TESTS]

| [INDEX] | [FACT]                                                                                                                                                                                     | [SOURCE]     |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------- |
|  [01]   | `dotnet test` on SDK 11 refuses a Microsoft.Testing.Platform project until `global.json` states `{ "test": { "runner": "Microsoft.Testing.Platform" } }`                                   | Trial 08[08] |
|  [02]   | xUnit v3 runs each test class as its own collection in parallel, and two classes each holding a `WebApplicationFactory<Program>` read two databases and two log levels at once             | Trial 08[08] |
|  [03]   | Neither test process held a `ZIRBANA_` variable: the values reached each host through `UseSetting` alone                                                                                   | Trial 08[08] |
|  [04]   | `Environment.SetEnvironmentVariable` changes the one process environment every parallel test shares, so form [02] of section 03 gives two tests one value                                  | .NET runtime |
|  [05]   | `WebApplicationFactory<Program>` needs `Program` public, which `public partial class Program;` gives a top-level program                                                                   | Trial 08[08] |
|  [06]   | Fixture's own type cannot be a record of the app's file, which the `Zirbana` package does not compile against; a map of `ZIRBANA_` names to values goes into `UseSetting` and `Load` alike | Trial 08[08] |

## [07]-[PEERS]

C# peers of `accessor-peers.md` at their newest release, and one that file lacks:

| [INDEX] | [PEER]                     | [APP_CODE_WRITES]                                                     | [HANDS_OVER]                                  | [WRONG_NAME_FAILS] |
| :-----: | :------------------------- | :-------------------------------------------------------------------- | :-------------------------------------------- | :----------------- |
|  [01]   | Aspire 17.0.0              | `builder.AddNpgsqlDataSource("db")`, `AddKeyedNpgsqlDataSource("db")` | Ready client with health checks and telemetry | First resolve      |
|  [02]   | Steeltoe 4.3.1             | `services.AddPostgreSql(configuration)`, a `ConnectorFactory<,>`      | Factory of a client found by `Assembly.Load`  | First resolve      |
|  [03]   | SST 4.17.2, Encore 1.58.10 | None: no .NET SDK                                                     | None                                          | Not applicable     |

- Aspire's two forms are `AddNpgsqlDataSource(this IHostApplicationBuilder, string connectionName, Action<NpgsqlSettings>?, Action<NpgsqlDataSourceBuilder>?)` and its keyed form, the key being the service key and the connection name (`microsoft/aspire@v17.0.0:src/Components/Aspire.Npgsql/AspirePostgreSqlNpgsqlExtensions.cs:32,47`)
- `configureSettings` can set `ConnectionString` directly, so an app passes a value from the file and keeps Aspire's health checks and telemetry
- SST's SDKs are `golang`, `js`, `python`, and `rust` (`anomalyco/sst@v4.17.2:sdk`), and Encore's runtimes `core`, `go`, and `js` (`encoredev/encore@v1.58.10:runtimes`)

## [08]-[TRIALS]

Each ran on 2026-11-24 under Colima with Docker 29.5.2 at API 1.54 on arm64. Stores started as `zirbana-trial-cs-pg` (`postgres:19`), `-pgbouncer` (PgBouncer 1.26.1 from PGDG over that image, user `postgres`, `pool_mode = transaction`, `auth_type = scram-sha-256`), `-valkey` (`valkey/valkey:9.2.0`, `ACL SETUSER api on >… ~api:* resetchannels +@all -@admin`), `-weed` (`chrislusf/seaweedfs:4.55 server -s3`), and `-rustfs` (`rustfs/rustfs:1.0.6`), each published on `127.0.0.1` with no host port. Projects sit under `scratchpad/agents/accessors-csharp/`: `probe` for rows [01] to [03], `conflict` for row [04], `pathstyle` for row [05], `trial/api` with `trial/worker` and `trial/api.tests` for rows [06] to [09], `lsp.py` for row [09], and `bare` for row [10].

| [INDEX] | [CASE]                                                                                                                                                                           | [COMMAND]                                                       | [OUTPUT]                                                                                                                                                                                                                          |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `Npgsql` 11.0.0 given `postgresql://api:…@127.0.0.1:<port>/api`, then keywords                                                                                                   | `dotnet run` in `probe`                                         | `ArgumentException: Format of the initialization string does not conform to specification starting at index 0`; keywords: `19.0 (Debian 19.0-2.pgdg13+1)`                                                                         |
|  [02]   | Six connections each preparing one statement, then 40 parallel commands, through PgBouncer                                                                                       | Same                                                            | `ok: 1,2,3,4,5,6`, no error                                                                                                                                                                                                       |
|  [03]   | GLIDE builder, SE.Redis with `redis://`, SE.Redis keyword form, GLIDE's SE-form parse                                                                                            | Same                                                            | GLIDE `1` and `PermissionDenied` on another key; `redis://` `RedisConnectionException`; keyword form `protocol=Resp3`; GLIDE parse `3`                                                                                            |
|  [04]   | `Npgsql` 11.0.0, `Aspire.Npgsql` 17.0.0, `Npgmq` 1.13.0 in one web project                                                                                                       | `dotnet build`; `dotnet nuget why … Npgsql.DependencyInjection` | CS0121 on `services.AddNpgsqlDataSource`; both packages bring `Npgsql.DependencyInjection@10.0.3`                                                                                                                                 |
|  [05]   | `ListObjectsV2` with `ForcePathStyle` false and true, at `127.0.0.1` and `localhost`                                                                                             | `dotnet run` in `pathstyle`                                     | `127.0.0.1` 4 keys both ways; `localhost` false: no key count, no error; true: 4 keys                                                                                                                                             |
|  [06]   | App of section 09 with its file, all variables set, then one unset, then a bad port                                                                                              | `dotnet build`; `dotnet run`; `xh :5199/`                       | `api 1 4 Upload on postgres queue uploads Resources { LogLevel = info } DbValues { Host = 127.0.0.1, Port = 32800, User = api, Database = api }`; `ZIRBANA_CACHE_PREFIX is not set`; `ZIRBANA_DB_PORT is no port from 1 to 65535` |
|  [07]   | Row [06] published with `PublishAot`                                                                                                                                             | `dotnet publish -c Release`                                     | Warnings IL2104 and IL3053 from `Valkey.Glide` alone; `Api` 22,978,704 bytes beside `libglide_rs.dylib` 14,873,952 bytes; same answer as row [06]                                                                                 |
|  [08]   | xUnit v3 4.0.3 classes `First` and `Second`, each a factory with its own database and log level through `UseSetting`, then through `ConfigureAppConfiguration`                   | `dotnet test`                                                   | `succeeded: 2`; then `failed: 2`, each `ZIRBANA_DB_HOST is not set`                                                                                                                                                               |
|  [09]   | Roslyn language server of C# extension 2.160.4 over `Program.cs` reading `r.Db.Replica`, the file rewritten with that member, with and without `workspace/didChangeWatchedFiles` | `python3 -I lsp.py trial/api plain`, `… notify`                 | Pull diagnostics `CS1061` before; without the event `CS1061` after 45 s; with it none after 4 s                                                                                                                                   |
|  [10]   | `Microsoft.NET.Sdk` console, `net11.0`, no package, a file naming `IConfiguration` and a C# 14 `extension(IHostApplicationBuilder builder)` block                                | `dotnet build`; `dotnet run`                                    | 0 warnings; `typeof(IHostApplicationBuilder)` loads from `shared/Microsoft.NETCore.App/11.0.0`                                                                                                                                    |

## [09]-[RECOMMENDATION]

Generated file hands over values and no client: one sealed record per key and setting, read from `IConfiguration` so the process environment and a test's host settings both serve it, with a keyword form of each `postgresql://` value that Npgsql reads and an SE-form string that both Valkey clients parse, and the app registers each client it chooses in its own container. It names `Microsoft.NETCore.App` alone, compiles in a console project and a web project alike, and passes native AOT.

```csharp
// <auto-generated/>
#nullable enable

internal sealed record Resources(Resources.DbValues Db, Resources.CacheValues Cache, Resources.FilesValues Files,
    Resources.UploadsValues Uploads, string LogLevel, string StripeKey)
{
    public static Resources Load() => Load(System.Environment.GetEnvironmentVariable);

    public static Resources Load(Microsoft.Extensions.Configuration.IConfiguration configuration) => Load(name => configuration[name]);

    static Resources Load(System.Func<string, string?> read)
    {
        string Text(string name) => read(name) is { Length: > 0 } value ? value : throw new System.InvalidOperationException($"{name} is not set");
        int Port(string name) => int.TryParse(Text(name), out var port) && port is >= 1 and <= 65535
            ? port : throw new System.InvalidOperationException($"{name} is no port from 1 to 65535");
        return new(
            new(Text("ZIRBANA_DB_HOST"), Port("ZIRBANA_DB_PORT"), Text("ZIRBANA_DB_USER"), Text("ZIRBANA_DB_PASSWORD"),
                Text("ZIRBANA_DB_DATABASE"), Text("ZIRBANA_DB_URL"), Text("ZIRBANA_DB_POOL_URL")),
            new(Text("ZIRBANA_CACHE_HOST"), Port("ZIRBANA_CACHE_PORT"), Text("ZIRBANA_CACHE_USER"), Text("ZIRBANA_CACHE_PASSWORD"),
                Text("ZIRBANA_CACHE_PREFIX"), Text("ZIRBANA_CACHE_URL")),
            new(new System.Uri(Text("ZIRBANA_FILES_ENDPOINT")), Text("ZIRBANA_FILES_REGION"), Text("ZIRBANA_FILES_BUCKET"),
                Text("ZIRBANA_FILES_ACCESS_KEY_ID"), Text("ZIRBANA_FILES_SECRET_ACCESS_KEY")),
            new(Text("ZIRBANA_UPLOADS_URL"), Text("ZIRBANA_UPLOADS_NAME")),
            Text("ZIRBANA_LOG_LEVEL"), Text("ZIRBANA_STRIPE_KEY"));
    }

    static string Keywords(string url)
    {
        var uri = new System.Uri(url);
        var user = uri.UserInfo.Split(':', 2);
        return new System.Data.Common.DbConnectionStringBuilder
        {
            ["Host"] = uri.Host, ["Port"] = uri.Port, ["Username"] = System.Uri.UnescapeDataString(user[0]),
            ["Password"] = System.Uri.UnescapeDataString(user[1]), ["Database"] = uri.AbsolutePath.TrimStart('/'),
        }.ConnectionString;
    }

    private bool PrintMembers(System.Text.StringBuilder builder) { builder.Append("LogLevel = ").Append(LogLevel); return true; }

    internal sealed record DbValues(string Host, int Port, string User, string Password, string Database, string Url, string PoolUrl)
    {
        public string ConnectionString => Keywords(Url);
        public string PoolConnectionString => Keywords(PoolUrl) + ";No Reset On Close=true";
        private bool PrintMembers(System.Text.StringBuilder builder) { builder.Append($"Host = {Host}, Port = {Port}, User = {User}, Database = {Database}"); return true; }
    }

    internal sealed record CacheValues(string Host, int Port, string User, string Password, string Prefix, string Url)
    {
        public string Configuration => $"{Host}:{Port},user={User},password={Password}";
        private bool PrintMembers(System.Text.StringBuilder builder) { builder.Append($"Host = {Host}, Port = {Port}, User = {User}, Prefix = {Prefix}"); return true; }
    }

    internal sealed record FilesValues(System.Uri Endpoint, string Region, string Bucket, string AccessKeyId, string SecretAccessKey)
    {
        private bool PrintMembers(System.Text.StringBuilder builder) { builder.Append($"Endpoint = {Endpoint}, Region = {Region}, Bucket = {Bucket}"); return true; }
    }

    internal sealed record UploadsValues(string Url, string Name)
    {
        public string Store => "postgres";
        public string ConnectionString => Keywords(Url);
        public static implicit operator (string Store, string Url, string Name)(UploadsValues link) => (link.Store, link.Url, link.Name);
        private bool PrintMembers(System.Text.StringBuilder builder) { builder.Append($"Store = {Store}, Name = {Name}"); return true; }
    }
}

internal static class Fixtures
{
    public const string Db = """{"postgres":{"extensions":["vector"],"structure":"./sql"}}""";
    public const string Cache = """"cache"""";
    public const string Files = """"bucket"""";
    public const string Uploads = """{"queue":{"name":"uploads"}}""";
}
```

App code, as trial 08[06] ran it with GLIDE, and with SE.Redis in place of GLIDE through `ConnectionMultiplexer.Connect(r.Cache.Configuration)`:

```csharp
using Amazon.S3;
using Npgsql;
using Valkey.Glide;
using static Zirbana.Worker.Workers;

var builder = WebApplication.CreateSlimBuilder(args);
var r = Resources.Load(builder.Configuration);

builder.Services.AddNpgsqlDataSource(r.Db.PoolConnectionString);
builder.Services.AddSingleton(_ => GlideClient.CreateClient(new ConnectionConfiguration.StandaloneClientConfigurationBuilder()
    .WithAddress(r.Cache.Host, (ushort)r.Cache.Port).WithAuthentication(r.Cache.User, r.Cache.Password).Build()).GetAwaiter().GetResult());
builder.Services.AddSingleton<IAmazonS3>(new AmazonS3Client(r.Files.AccessKeyId, r.Files.SecretAccessKey,
    new AmazonS3Config { ServiceURL = r.Files.Endpoint.ToString(), ForcePathStyle = true, AuthenticationRegion = r.Files.Region }));
var uploads = Queue<Upload>(r.Uploads);
```

Tests pass a fixture's values to the host:

```csharp
await using var host = new WebApplicationFactory<Program>().WithWebHostBuilder(b => { foreach (var (name, value) in values) b.UseSetting(name, value); });
```

Packages an app installs, each its own choice and none the engine's:

| [INDEX] | [STORE]    | [PACKAGE]                                                              | [REASON]                                                                          |
| :-----: | :--------- | :--------------------------------------------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL | `Npgsql` 11.0.0                                                        | One maintained provider, AOT-compatible, DI inside it, prepares through PgBouncer |
|  [02]   | Valkey     | `Valkey.Glide` 1.2.0 or `StackExchange.Redis` 3.4.35                   | Owner's gap [02] of section 10; `Configuration` serves both                       |
|  [03]   | Bucket     | `AWSSDK.S3` 4.1.2.1                                                    | One maintained S3 client; defaults pass both members with `ForcePathStyle`        |
|  [04]   | Queue      | `Zirbana.Worker`, or `Npgsql` with `pgmq.send`                         | No pgmq client names `Npgsql` 11                                                  |
|  [05]   | Tests      | `xunit.v3` 4.0.3, `Microsoft.AspNetCore.Mvc.Testing` 11.0.0, `Zirbana` | Host settings per factory run tests in parallel                                   |

## [10]-[CONTRADICTIONS_AND_GAPS]

Lines of the plan and the decisions that C# contradicts:

| [INDEX] | [LINE]                                                                     | [FACT]                                                                                                                                         |
| :-----: | :------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Decision [287], reason "Every client of each language reads those schemes" | Npgsql 11 refuses `postgresql://`, and neither GLIDE nor SE.Redis reads `redis://` (trials 08[01], 08[03])                                     |
|  [02]   | Decision [295], `static Resources Load()`                                  | Tests cannot give each host its own values through `Environment`; `Load(IConfiguration)` reads `builder.Configuration` (trial 08[08])          |
|  [03]   | Decision [297], "every other property text"                                | Npgsql needs a keyword string the file composes, and `POOL_URL`'s host and port exist in no other variable                                     |
|  [04]   | Decision [292] and S12, "the record of `resources()` returned"             | `Zirbana` compiles against no app's record; a map of variable names serves `UseSetting` and `Load` (section 06 row [06])                       |
|  [05]   | SHAPE section 07.2, `Queue<Upload>(r.Uploads)`                             | Holds only where the binding takes a type the file can convert to; a tuple through an implicit operator compiled and ran (section 04 row [03]) |
|  [06]   | Plan gap [04.10][06], C# kept file waits on phase [08]                     | Kept file compiles with the SDK alone under `latest-all`, since analyzers skip the file (section 04 row [01]); `mise.toml` already holds .NET  |
|  [07]   | `ARCHITECTURE.md` section 07 row [10], ".NET 11 released 2026-11-10"       | Holds; `accessor-shapes.md` section 01 row [07] dates SDK 11.0.100 2026-10-21                                                                  |

Choices that are the owner's:
1. What the file hands over: values alone (section 09); values with `builder.AddResources()`, a C# 14 extension that registers the record for injection and needs no package (trial 08[10]); an options class needing `Microsoft.Extensions.Configuration.Binder` in a console project; or ready clients registered by the file, which needs the engine to read each app's package references and writes a different file per reference set
2. Which Valkey client the docs and kept files show: GLIDE (Valkey's own, Valkey 9 commands, client-side caching, 14.9 MB native library, no musl) or SE.Redis (managed, Aspire and `HybridCache` build on it)
3. Whether the file derives Npgsql's keyword form, a computed member beyond decision [297]'s plain data, or each app parses `URL` itself
4. Whether `Load` names the first missing variable (decision [297]) or every missing one, as `OptionsValidationException` does
5. How a fixture hands a C# test its values: a map of `ZIRBANA_` names, or a record the test project's own compilation declares, which `research/csharp-app-file.md` decides with its namespace

## [11]-[UNVERIFIED]

- Unverified: SE.Redis 3.4.35 on native AOT, client-side caching, and Valkey 9 commands; settled by a `PublishAot` of `probe` and a `CLIENT TRACKING` call
- Unverified: GLIDE on Linux under `dotnet test` and in a chiseled image; settled by trial 08[06] in `mcr.microsoft.com/dotnet/aspnet:11.0-noble-chiseled`
- Unverified: whether `AWSSDK.S3`'s default checksums reach either store as a trailer, or the SDK fell back; settled by a proxy capture of one `PutObject`
- Unverified: whether VS Code, C# Dev Kit, and Rider send `workspace/didChangeWatchedFiles` for a file under a folder whose `.gitignore` is `*`, which trial 08[09] shows the server needs; settled by rewriting the file with the project open in each
- Unverified: the options form of section 05 rows [06] and [07] under native AOT, and its message for two missing values; settled by a `PublishAot` of an options class bound with `[ConfigurationKeyName]` and `ValidateOnStart`
- Unverified: which process decision [246] names as the runner under Microsoft.Testing.Platform, where `dotnet test` starts the test project as an executable that would start `attach`; settled by `ps -o ppid` of `attach` under `dotnet test`
- Unverified: a send through `pgmq.send` from Npgsql, since `postgres:19` holds no pgmq files; settled in the member image of trial [12]
