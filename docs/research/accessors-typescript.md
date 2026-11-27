# [ACCESSORS_TYPESCRIPT]

Facts on what a TypeScript app's file of decision [344] hands app code for each request, read for TypeScript alone on 2026-11-24 from each package's source at its newest release, its release notes, and runs on this Mac: client packages for PostgreSQL 19, Valkey 9, and S3 on SeaweedFS and RustFS, what a file hands over and who owns a client's lifetime, how the file reads values and fails, how a test reaches it, and TypeScript peers missing from `research/accessor-peers.md`. It starts where `research/accessor-shapes.md`, `research/accessor-mechanisms.md`, `research/accessor-consumers.md`, and `research/accessor-peers.md` stop and repeats none of their rows. Spec files read: `CLAUDE.md`, `BRIEF.md`, and `STANDARD.md` whole, `SHAPE.md` sections 03.3, 03.6, 04 to 07, `DESIGN.md` decisions [16], [56], [57], [246], [247], [269], [279], [284] to [298], [331] to [333], [338], [344] to [353], [361], [363], [376], [388], and [393], `research/phase-06-plan.md` slices S10 to S12 with their gaps, `research/queue-store.md` sections 08 to 13, and open rows [73], [94], and [119]. Packages were read from npm tarballs installed in a scratch project, and runs used Node 26.13.1, Bun 1.4.5, Deno 2.9.8, TypeScript `7.1.0-beta`, and Docker 29.5.2 under Colima with `postgres:19` (19.0), PgBouncer 1.26.1 from PGDG, `valkey/valkey:9.2.0`, `chrislusf/seaweedfs:4.55`, and `rustfs/rustfs:1.0.6`, each container named `zirbana-trial-tsacc-...` and removed with its volume. Scripts sit in the scratchpad under `agents/accessors-typescript/lab/`: `pg-trial.mjs`, `kv-trial.mjs`, `s3-trial.mjs`, `exit-trial.mjs`, `src/`, `bunapp/`, and `t/`. A citation is `<package>@<version>:<path>:<line>` for a package's published files. Like `research/accessor-shapes.md`, section 09 holds a sketch because its question asked for one, and it changes no governing file.

## [01]-[VERSIONS]

Newest on npm on 2026-11-24, with the date of the version read:

| [INDEX] | [CONCERN]   | [PACKAGE]                                                       | [NEWEST]                                     | [DATE]     |
| :-----: | :---------- | :-------------------------------------------------------------- | :------------------------------------------- | :--------- |
|  [01]   | PostgreSQL  | `pg`, `pg-pool`, `pg-protocol`                                  | 8.23.1, 3.14.0, 1.16.1                       | 2026-09-30 |
|  [02]   | PostgreSQL  | `postgres` (Postgres.js)                                        | 4.1.1                                        | 2026-11-11 |
|  [03]   | PostgreSQL  | `@effect/sql-pg`, `effect`                                      | 4.1.5                                        | 2026-11-20 |
|  [04]   | Valkey      | `@valkey/valkey-glide`                                          | 2.6.0, `next` 2.6.0-rc5                      | 2026-11-10 |
|  [05]   | Valkey      | `iovalkey`                                                      | 0.4.0                                        | 2026-07-27 |
|  [06]   | Valkey      | `ioredis`                                                       | 6.1.0                                        | 2026-11-23 |
|  [07]   | Valkey      | `redis`, `@redis/client`                                        | 6.4.0                                        | 2026-11-23 |
|  [08]   | S3          | `@aws-sdk/client-s3`, `s3-request-presigner`, `lib-storage`     | 3.1177.0                                     | 2026-11-24 |
|  [09]   | S3          | `minio`, `aws4fetch`                                            | 8.0.7, 1.0.20                                | 2026-02-27 |
|  [10]   | Queue       | `pg-boss`, `pgmq-js`                                            | 12.39.0, 1.3.1                               | 2026-11-21 |
|  [11]   | Tests       | `vitest`                                                        | 5.1.1, `beta` 5.1.0-beta.1                   | 2026-11-18 |
|  [12]   | Tests       | `testcontainers`                                                | 12.2.2                                       | 2026-11-19 |
|  [13]   | Types       | `@types/node`, `@types/bun`, `@types/pg`                        | 26.6.7, 1.4.5, 8.23.1                        | 2026-11-24 |
|  [14]   | Validation  | `zod`, `valibot`, `arktype`, `@standard-schema/spec`            | 4.6.7, 1.5.0, 2.2.10, 1.1.0                  | 2026-11-18 |
|  [15]   | Environment | `@adonisjs/env`, `@nestjs/config`, `nitro`, `envalid`, `dotenv` | 7.1.1, 12.1.1, 3.0.261103-rc, 9.0.0, 18.0.10 | 2026-11-23 |

- `ioredis` and `redis` are Redis Inc.'s, `iovalkey` and GLIDE the Valkey organization's: `valkey-io/iovalkey` was last pushed 2026-07-27, `valkey-io/valkey-glide` on 2026-11-24
- `pnpm add @valkey/valkey-glide` under pnpm 12.23.0 ends `ERR_PNPM_IGNORED_BUILDS` on `protobufjs@7.6.6`'s install script, with every package installed, until `pnpm approve-builds` runs
- GLIDE's Node package is a native addon in six platform packages, `darwin` and `linux` on `x64` and `arm64`, `gnu` and `musl` (`@valkey/valkey-glide@2.6.0:package.json`, `optionalDependencies`)
- Postgres.js 4 has no dependency, requires Node 20 or later, Bun, or Cloudflare Workers through a `workerd` export condition, and runs on Deno through its Node compatibility alone (`postgres@4.1.1:package.json`, v4.0.0 release notes)
- `@effect/sql-pg` 4.1.5 has no dependency: it holds its own wire codec, pool, and authentication (`@effect/sql-pg@4.1.5:dist/PgProtocol.js`, `PgPool.js`, `PgAuth.js`)
- Every peer of `research/accessor-peers.md` section 01 had no newer release, except `wrangler` 4.168.0 of 2026-11-24

## [02]-[POSTGRESQL]

What each TypeScript client does with PostgreSQL 19's protocol and authentication, read in source:

| [INDEX] | [CLIENT]         | [PROTOCOL] | [SCRAM_PLUS]           | [DIRECT_TLS]     | [PIPELINE]                        | [DISPOSE]         |
| :-----: | :--------------- | :--------- | :--------------------- | :--------------- | :-------------------------------- | :---------------- |
|  [01]   | `pg`             | 3.0        | `enableChannelBinding` | `sslnegotiation` | `pg-native` with `pipeline` alone | None              |
|  [02]   | Postgres.js 4    | 3.0        | `prefer` by default    | `sslnegotiation` | Across a pool, `sql.batch`        | `await using sql` |
|  [03]   | `Bun.SQL`        | 3.0        | Not read               | Not read         | Not read                          | `await using`     |
|  [04]   | `@effect/sql-pg` | 3.0        | Not implemented        | Not read         | Not read                          | A `Layer`'s scope |

Sources of each row:
- [01]: startup writes `addInt16(3).addInt16(0)` (`pg-protocol@1.16.1:dist/serializer.js:8`), the parser has no case for `NegotiateProtocolVersion` (`dist/parser.js:97-160`), channel binding is off unless `enableChannelBinding` (`pg@8.23.1:lib/client.js:87`), `sslnegotiation` reads `PGSSLNEGOTIATION` (`lib/connection-parameters.js:104`), and pipelining sits in the native client alone (`lib/native/client.js:39`)
- [01]: `pg-pool` takes `min`, `maxUses`, `allowExitOnIdle`, and `maxLifetimeSeconds` (`pg-pool@3.14.0:index.js:90-93`)
- [02]: startup writes `i32(196608)` (`postgres@4.1.1:src/protocol.js:166`), `NegotiateProtocolVersion` is `unsupported` (`src/connection.js:903`), `prepare: true` and `max_pipeline: 100` are defaults (`src/index.js:499`, `:503`), and `sql[Symbol.asyncDispose]` ends the pool (`src/index.js:83`)
- [02]: v4.0.0 notes add SCRAM-SHA-256-PLUS at `channel_binding: 'prefer'`, direct TLS, `unref_sockets`, `min`, tracing channels `postgres:query`, `postgres:connect`, `postgres:transaction`, and a statement prepared again under a new name when a pooler answers `42P05`; v4.1.0 adds `query_timeout` and `sql.batch`
- [03]: startup writes `int4(196608)` (`oven-sh/bun@bun-v1.4.5:src/sql/postgres/protocol/StartupMessage.rs:34`)
- [04]: `PROTOCOL_VERSION_3_0 = 196608` (`@effect/sql-pg@4.1.5:dist/PgProtocol.js:812`), "`SCRAM-SHA-256-PLUS` is not implemented" (`dist/PgAuth.js:10`), and `layerConfig` takes `Config.Wrap<PgPoolConfig>` with `url` as `Redacted` (`dist/PgClient.d.ts:79`, `:229`)

No client of TypeScript asks for protocol 3.2: a search of `pg`, `pg-protocol`, Postgres.js, Bun's source, and `@effect/sql-pg` for `196610` and `NegotiateProtocolVersion` handling found none.

Each client through PgBouncer 1.26.1 in `pool_mode = transaction` with `auth_type = scram-sha-256` against 19.0, 60 parameterized queries over a pool of 10, on each runtime:

| [INDEX] | [CASE]                                 | [DEFAULT_SETTING] | [MAX_PREPARED_STATEMENTS_0]                           |
| :-----: | :------------------------------------- | :---------------- | :---------------------------------------------------- |
|  [01]   | `pg`, unnamed statements               | 60 answered       | 60 answered                                           |
|  [02]   | `pg`, `name` given                     | 60 answered       | `42P05 prepared statement "q1" already exists`        |
|  [03]   | Postgres.js, prepared                  | 60 answered       | 60 answered, each `42P05` prepared again              |
|  [04]   | Postgres.js, inside `sql.begin`        | 60 answered       | `42P05 prepared statement "9ekbn6w91" already exists` |
|  [05]   | `Bun.SQL` through PgBouncer, Bun alone | 60 answered       | Not run                                               |

- Node 26.13.1, Bun 1.4.5, and Deno 2.9.8 gave the same column under the default setting
- PgBouncer tracks protocol-level named statements in transaction mode when `max_prepared_statements` is not zero, and its default is 200 (`pgbouncer/pgbouncer@pgbouncer_1_26_1:doc/config.md:370-373`, `:463`)

## [03]-[VALKEY]

What each client offers against Valkey 9.2, read in source:

| [INDEX] | [CLIENT]          | [TAKES_URL] | [KEY_PREFIX] | [RESP3]           | [CLIENT_CACHE]    | [NATIVE]   |
| :-----: | :---------------- | :---------- | :----------- | :---------------- | :---------------- | :--------- |
|  [01]   | GLIDE 2.6.0       | No          | No           | `ProtocolVersion` | `ClientSideCache` | Rust addon |
|  [02]   | `redis` 6.4.0     | Yes         | `keyPrefix`  | `RESP: 3`         | `clientSideCache` | No         |
|  [03]   | `ioredis` 6.1.0   | Yes         | `keyPrefix`  | `protocol: 3`     | Not read          | No         |
|  [04]   | `iovalkey` 0.4.0  | Yes         | `keyPrefix`  | Not found         | Not found         | No         |
|  [05]   | `Bun.RedisClient` | Yes         | No           | Not read          | Not read          | Built in   |

- [01]: GLIDE takes `addresses` and `credentials` with no URL form, and its connection options hold `useTLS`, `readFrom` with availability-zone affinity, `lazyConnect`, `clientSideCache`, compression, `IsolatedScope` for `WATCH` and `MULTI`, and `ClientPool` for blocking commands (`@valkey/valkey-glide@2.6.0:build-ts/BaseClient.d.ts:441-646`, `IsolatedScope.d.ts`, `ClientPool.d.ts`)
- [01]: GLIDE types Valkey 9's conditional set as `conditionalSet: "onlyIfEqual"` and has `hsetex` (`build-ts/Commands.d.ts:25-35`, `:820-867`)
- [02]: `keyPrefix` is "ioredis-compatible" and `clientSideCache` needs `RESP: 3` (`redis@6.4.0`, `@redis/client:dist/lib/client/index.d.ts:56-72`, `:125-147`)
- [03]: RESP3 arrived in 6.0.0 of 2026-07-31, and 6.1.0 adds smart client handoffs for Redis Enterprise and Redis 8.12 commands (`redis/ioredis` releases)

Each client as decision [279]'s share user, `user n on >npw resetkeys ~n:* resetchannels &n:* +@all -@admin -@dangerous`, reached by `redis://n:npw@127.0.0.1:<port>`:

| [INDEX] | [CLIENT]              | [NODE_BUN_DENO]      | [OUTPUT]                                                                                  |
| :-----: | :-------------------- | :------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | GLIDE                 | Refused on all three | `PermissionDenied: User n has no permissions to run the 'info' command` at `createClient` |
|  [02]   | GLIDE, `readOnly`     | Node                 | Connects and reads, and a write fails `write commands are not allowed in read-only mode`  |
|  [03]   | `redis`               | Set and read         | Nothing                                                                                   |
|  [04]   | `ioredis`, `iovalkey` | Set and read         | `Skipping the ready check because INFO command fails: "NOPERM ..."` on each connect       |
|  [05]   | `Bun.RedisClient`     | Set and read, on Bun | Nothing                                                                                   |

- GLIDE's standalone client runs `INFO REPLICATION` to find a primary, and `readOnly` alone skips it (`build-ts/GlideClient.d.ts:108-124`); `INFO` sits in `@dangerous`, which decision [279] removes
- `redis` with `RESP: 3`, `keyPrefix: 'n:'`, and `clientSideCache` under that user served a second read from its cache (`hitCount` 1) and read a value another client wrote 100 ms later

## [04]-[OBJECT_STORAGE]

`@aws-sdk/client-s3` 3.1177.0 computes and checks checksums by default: `requestChecksumCalculation` and `responseChecksumValidation` default to `WHEN_SUPPORTED`, and `AWS_REQUEST_CHECKSUM_CALCULATION` sets the first from the environment (`@aws-sdk/checksums@3.1002.7:dist-es/submodules/flexible-checksums/constants.js:5`, `:10`, `NODE_REQUEST_CHECKSUM_CALCULATION_CONFIG_OPTIONS.js:3`). Each operation on SeaweedFS 4.55 and RustFS 1.0.6 under Node, with the SDK's default settings unless the case names one:

| [INDEX] | [CASE]                                                     | [SEAWEEDFS]                     | [RUSTFS]         |
| :-----: | :--------------------------------------------------------- | :------------------------------ | :--------------- |
|  [01]   | `PutObject` and `GetObject`, endpoint `127.0.0.1`          | 200, read back                  | 200, read back   |
|  [02]   | `PutObject` with `IfNoneMatch: '*'` twice                  | Second 412 `PreconditionFailed` | Second 412       |
|  [03]   | `Upload` of 12 MB in 5 MB parts                            | 200                             | 200              |
|  [04]   | Presigned `GetObject`, read by `fetch`                     | 200                             | 200              |
|  [05]   | Presigned `PutObject`, sent by `fetch`                     | 400 `BadDigest`                 | 200              |
|  [06]   | Row [05] under `WHEN_REQUIRED` or that variable            | 200                             | 200              |
|  [07]   | `ListObjectsV2`, endpoint `localhost`, no `forcePathStyle` | Empty listing, no error         | Refused          |
|  [08]   | `GetObject`, endpoint `localhost`, no `forcePathStyle`     | `NoSuchBucket`                  | `InvalidRequest` |
|  [09]   | Rows [07] and [08] with `forcePathStyle: true`             | 6 keys listed, read back        | Not run          |

- Row [05]: the presigned address held `x-amz-checksum-crc32` and `x-amz-sdk-checksum-algorithm=CRC32` computed over no body, and SeaweedFS answered `<Code>BadDigest</Code>`; `AWS_REQUEST_CHECKSUM_CALCULATION=when_required` removed both parameters and the upload passed
- Rows [01] and [07]: the SDK addressed `127.0.0.1` by path and `localhost` as `<bucket>.localhost`, so a host name (a container's network alias of decision [284] among them) needs `forcePathStyle`
- Bun 1.4.5 gave the same column for SeaweedFS in rows [01] to [06], and Deno 2.9.8 in rows [01] to [05]
- `Bun.S3Client` wrote, read, presigned a `GET` answered 200, and wrote 12 MB in 5 MB parts on SeaweedFS, addressing by path by default

## [05]-[QUEUES]

What a TypeScript app does with each queue form of `research/queue-store.md`:
- Queues of `postgres` are SQL any client sends (`select pgmq.send($1, $2)`), and a TypeScript app sends with no package of this product through the client it holds
- Decision [287] names database `queue` in a queue's `URL`, so a send shares no transaction with the app's own database, where SHAPE:499 promises a send "inside its own transaction"
- Streams of `valkey` are `XADD` and `XREADGROUP` that every client of section 03 sends, and its share user meets the refusal of section 03 under GLIDE
- `pg-boss` 12.39.0 and `pgmq-js` 1.3.1 are queue libraries of their own over PostgreSQL, and neither reads pgmq's keyed send of `research/queue-store.md` section 03

## [06]-[LIFETIME]

What each client does in a process that ends without closing it, run under Node 26.13.1 with a 40 s bound:

| [INDEX] | [CLIENT]                         | [EXIT]                                      |
| :-----: | :------------------------------- | :------------------------------------------ |
|  [01]   | `S3Client`                       | At once                                     |
|  [02]   | `pg.Pool`                        | After 11 s, its `idleTimeoutMillis` of 10 s |
|  [03]   | `pg.Pool` with `allowExitOnIdle` | At once                                     |
|  [04]   | Postgres.js                      | Not within 40 s                             |
|  [05]   | `redis`                          | Not within 40 s                             |

- Postgres.js and Bun's `SQL`, `RedisClient`, and `S3Client` declare `Symbol.asyncDispose`, and a search of every other installed client's declarations found none
- Clients at module scope are one per process and per worker thread, since each `worker_threads` worker loads its own module graph
- App code with `await using sql = postgres(url)`, `await kv.close()`, and `s3.destroy()` exited at once on Node, Bun, and Deno

## [07]-[FILE]

How the file of decision [344] behaves in TypeScript, tried with the sketch of section 09 in `src/zirbana/resources.ts` and app code in `src/server.ts` building Postgres.js, `redis`, and `@aws-sdk/client-s3` from its records:

| [INDEX] | [CASE]                                                                                                                                                                                                     | [RESULT]                                                                     |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | `tsc -p` under `strict`, `exactOptionalPropertyTypes`, `noUncheckedIndexedAccess`, `noPropertyAccessFromIndexSignature`, `verbatimModuleSyntax`, `erasableSyntaxOnly`, `isolatedDeclarations`, `types: []` | Exit 0, with and without `skipLibCheck`                                      |
|  [02]   | `db.poolURL` under `@ts-expect-error`                                                                                                                                                                      | Refused, so the directive passes                                             |
|  [03]   | `new S3Client({ ...files, credentials: files })`                                                                                                                                                           | Compiles: a spread checks no excess property                                 |
|  [04]   | `new Bun.S3Client(files)` under `types: ["bun"]`                                                                                                                                                           | Compiles and runs on Bun                                                     |
|  [05]   | `node src/server.ts`, `bun src/server.ts`, `deno run -A src/server.ts`                                                                                                                                     | Each printed the query, the cached value, and wrote the object               |
|  [06]   | `ZIRBANA_DB_POOL_URL` unset, under Node                                                                                                                                                                    | `Error: ZIRBANA_DB_POOL_URL is not set: start this process with ...`         |
|  [07]   | File alone under `deno run --allow-env='ZIRBANA_*'`                                                                                                                                                        | Runs                                                                         |
|  [08]   | File alone under `deno run` with no env permission                                                                                                                                                         | `NotCapable: Requires env access to "ZIRBANA_DB_HOST"`                       |
|  [09]   | App code importing `@aws-sdk/client-s3` under `--allow-env='ZIRBANA_*'`                                                                                                                                    | `NotCapable: Requires env access to "AWS_LAMBDA_NODEJS_NO_GLOBAL_AWSLAMBDA"` |
|  [10]   | File alone under `node --permission --allow-fs-read='*'`                                                                                                                                                   | Runs: Node 26's permission model gates no variable                           |
|  [11]   | Generated function with `await import('pg')`, in an app without `pg`                                                                                                                                       | `tsc` TS2307, and Node runs every other export                               |
|  [12]   | `tsc --showConfig` of a config whose `extends` names a file that does not exist                                                                                                                            | Exit 0, where `tsc -p` refuses the config (TS5083)                           |

- Decision [293]'s `globalThis` cast reads `process.env` on Node, Bun, and Deno, which expose `process` as a global
- Nitro reads its runtime configuration through the same `globalThis.process?.env` and caches it once per process (`nitro@3.0.261103-rc:dist/runtime/internal/runtime-config.mjs:3-7`)
- Row [11] means a file that builds a client imports that client's package, and an app without it fails its type check at that file
- Row [12] means `rootDir` read through `--showConfig` alone misses a broken `extends` chain, so a reader takes the config's diagnostics too
- A project's `include` picks its sources and `rootDir` only bounds them, so two projects of one folder can hold disjoint roots
- Vitest's `vi.stubEnv` sets a variable for one test (`vitest@5.1.1:dist/index.d.ts:809`), and a `resources()` that reads at its call (decision [297]) sees it

## [08]-[TESTS]

Each runner's processes for three test files, each file appending `process.pid` and `process.ppid`, from one shell:

| [INDEX] | [RUNNER]                    | [PROCESSES]       | [PARENT_OF_TEST_CODE]   |
| :-----: | :-------------------------- | :---------------- | :---------------------- |
|  [01]   | `vitest run`, pool `forks`  | One per file      | Vitest's own process    |
|  [02]   | `vitest run --pool threads` | One, Vitest's own | `npx`                   |
|  [03]   | `node --test`               | One per file      | `node --test`'s process |
|  [04]   | `bun test`                  | One, Bun's own    | Shell                   |
|  [05]   | `deno test --parallel`      | One, Deno's own   | Shell                   |

- Vitest 5.1.1 defaults to pool `forks` (`vitest@5.1.1:dist/chunks/config.d.BpJq6tRA.d.ts:2580`)
- Vitest 5's `test.extend` takes a fixture with `{ scope: 'test' | 'file' | 'worker' }` and a builder form `test.extend(name, { scope }, async (context, { onCleanup }) => value)` (`config.d.BpJq6tRA.d.ts:2878-2915`)
- Testcontainers 12.2.2 declares `Symbol.asyncDispose` on a started container and a network (`testcontainers@12.2.2:build/generic-container/abstract-started-container.d.ts:33`, `build/network/network.d.ts:17`)
- Rows [02], [04], and [05] start the engine from the runner's own process, so decision [246]'s parent of that process is a shell or a package manager, and two runs launched by one parent hold one label

## [09]-[SKETCH]

File for an app `api` with `db: postgres()`, `cache: cache()`, `files: bucket()`, `jobs: queue()`, `logLevel: setting('info')`, and `stripeKey: secret()`, the form section 07 ran:

```typescript
// apps/api/src/zirbana/resources.ts, written by each command that starts from the definition
const env = (globalThis as unknown as { process: { env: Readonly<Record<string, string | undefined>> } }).process.env;

const read = (name: string): string => {
    const value = env[name];
    if (value === undefined || value === '') throw new Error(`${name} is not set: start this process with \`zirbana exec api -- <command>\``);
    return value;
};
const port = (name: string): number => {
    const value = Number(read(name));
    if (!Number.isInteger(value) || value < 1 || value > 65535) throw new Error(`${name} is not a port: ${env[name]}`);
    return value;
};

export interface Postgres { readonly host: string; readonly port: number; readonly user: string; readonly password: string; readonly database: string; readonly url: string; readonly poolUrl: string }
export interface Cache { readonly host: string; readonly port: number; readonly user: string; readonly password: string; readonly prefix: string; readonly url: string }
export interface Bucket { readonly endpoint: string; readonly region: string; readonly bucket: string; readonly accessKeyId: string; readonly secretAccessKey: string; readonly forcePathStyle: true }
export interface Queue<Store extends 'postgres' | 'valkey'> { readonly store: Store; readonly url: string; readonly name: string }
export interface Resources { readonly db: Postgres; readonly cache: Cache; readonly files: Bucket; readonly jobs: Queue<'postgres'>; readonly logLevel: string; readonly stripeKey: string }

export const resources = (): Resources => ({
    db: { host: read('ZIRBANA_DB_HOST'), port: port('ZIRBANA_DB_PORT'), user: read('ZIRBANA_DB_USER'), password: read('ZIRBANA_DB_PASSWORD'),
          database: read('ZIRBANA_DB_DATABASE'), url: read('ZIRBANA_DB_URL'), poolUrl: read('ZIRBANA_DB_POOL_URL') },
    cache: { host: read('ZIRBANA_CACHE_HOST'), port: port('ZIRBANA_CACHE_PORT'), user: read('ZIRBANA_CACHE_USER'), password: read('ZIRBANA_CACHE_PASSWORD'),
             prefix: read('ZIRBANA_CACHE_PREFIX'), url: read('ZIRBANA_CACHE_URL') },
    files: { endpoint: read('ZIRBANA_FILES_ENDPOINT'), region: read('ZIRBANA_FILES_REGION'), bucket: read('ZIRBANA_FILES_BUCKET'),
             accessKeyId: read('ZIRBANA_FILES_ACCESS_KEY_ID'), secretAccessKey: read('ZIRBANA_FILES_SECRET_ACCESS_KEY'), forcePathStyle: true },
    jobs: { store: 'postgres', url: read('ZIRBANA_JOBS_URL'), name: read('ZIRBANA_JOBS_NAME') },
    logLevel: env['ZIRBANA_LOG_LEVEL'] ?? 'info',
    stripeKey: read('ZIRBANA_STRIPE_KEY'),
});

export const fixtures = { db: { postgres: {} }, cache: 'cache', files: 'bucket', jobs: 'queue' } as const;
```

App code on Node builds each client once, at its own composition root:

```typescript
// apps/api/src/server.ts
import postgres from 'postgres';
import { createClient } from 'redis';
import { S3Client } from '@aws-sdk/client-s3';
import { queue, send } from '@zirbana/worker';
import { resources } from './zirbana/resources.ts';

const { db, cache, files, jobs } = resources();
await using sql = postgres(db.poolUrl);
const kv = await createClient({ url: cache.url, keyPrefix: cache.prefix, RESP: 3 }).connect();
const s3 = new S3Client({ ...files, credentials: files, requestChecksumCalculation: 'WHEN_REQUIRED' });
await send(queue<{ id: string }>(jobs), { id: '<id>' });
```

App code on Bun builds the same three from its runtime with no package, as section 07 row [04] ran:

```typescript
const { db, cache, files } = resources();
await using sql = new Bun.SQL(db.poolUrl);
const kv = new Bun.RedisClient(cache.url);
const s3 = new Bun.S3Client(files);
```

Tests pass a fixture's record where app code passes a field of `resources()` (decision [292]):

```typescript
// apps/api/test/orders.test.ts
import { fixture } from 'zirbana/test';
import { fixtures } from '../src/zirbana/resources.ts';
import { orders } from '../src/orders.ts';

test('orders', async () => {
    await using db = await fixture(fixtures.db);
    await orders(db).place({ id: '<id>' });
});
```

- File imports nothing, and each app installs the client packages it chooses
- `forcePathStyle: true` is a literal of the file, since section 04 rows [07] to [09] show S3 clients addressing by host name otherwise
- `import type { Postgres }` names a record in app code's own function parameters and is erased at run time

## [10]-[SECRETS]

Each means of keeping a secret out of what a runtime prints, tried on section 09's `Postgres` record with its password in `password`, `url`, and `poolUrl`, under Node 26.13.1, Bun 1.4.5, Deno 2.9.8, and TypeScript `7.1.0-beta` with section 07 row [01]'s flags. Scripts sit in the scratchpad under `agents/ts-secrets/`. Forms are `console.log(r)`, `console.log({ db: r })`, `util.inspect(r)`, `JSON.stringify(r)`, an uncaught `Object.assign(new Error(), { db: r })`, and an uncaught `new Error('', { cause: r })`. Each form cell gives Node, Bun, and Deno in order, `S` where output held the secret and `H` where it did not:

| [INDEX] | [MEANS]                                      | [LOG] | [NESTED] | [INSPECT] | [JSON] | [ERROR] | [CAUSE] | [SPREAD] | [CLONE]          |
| :-----: | :------------------------------------------- | :---: | :------: | :-------: | :----: | :-----: | :-----: | :------- | :--------------- |
|  [01]   | Plain object                                 |  SSS  |   SSS    |    SSS    |  SSS   |   SSH   |   SHS   | Plain    | Plain            |
|  [02]   | Secret fields non-enumerable                 |  HSH  |   HSH    |    HHH    |  HHH   |   HSH   |   HHH   | Lost     | Lost             |
|  [03]   | Secret accessors on a prototype              |  HHH  |   HHH    |    HHH    |  HHH   |   HHH   |   HHH   | Lost     | Lost             |
|  [04]   | Secret accessors on the object               |  HHH  |   HHH    |    HHH    |  SSS   |   HHH   |   HHH   | Plain    | Plain            |
|  [05]   | Inspect symbol and `toJSON` on the object    |  HHH  |   HHH    |    HHH    |  HHH   |   SSH   |   SHH   | Plain    | `DataCloneError` |
|  [06]   | Inspect symbol and `toJSON` on a prototype   |  HHH  |   HHH    |    HHH    |  HHH   |   SSH   |   SHH   | Plain    | Plain            |
|  [07]   | Frozen class with private fields and getters |  HHH  |   HHH    |    HHH    |  HHH   |   HHH   |   HHH   | Lost     | Lost             |
|  [08]   | `Proxy` hiding secret keys                   |  SSS  |   SSS    |    SSS    |  HHH   |   SSH   |   SHS   | Lost     | `DataCloneError` |
|  [09]   | Row [04] under row [06]'s prototype          |  HHH  |   HHH    |    HHH    |  HHH   |   HHH   |   HHH   | Plain    | Plain            |
|  [10]   | Row [04] under a prototype holding `toJSON`  |  HHH  |   HHH    |    HHH    |  HHH   |   HHH   |   HHH   | Plain    | Plain            |

- `SPREAD` is `{ ...r }` and `postgres({ ...r })`'s `options.pass`, `CLONE` is `structuredClone(r)` and a `worker_threads` worker's message, each alike on each runtime
- Deno's worker message threw `TypeError` where `structuredClone` threw `DataCloneError`
- Template string `${r}` printed `[object Object]` under every means, and a property read and a destructuring gave plain text under every means
- Node's and Bun's uncaught-error rendering skips `Symbol.for('nodejs.util.inspect.custom')` and prints a record's own enumerable fields, which rows [05] and [06] cannot hide
- Deno prints no own property of an uncaught error, and Bun prints no `cause`
- Node, Bun, and Deno print an accessor as `[Getter]` without calling it, while `JSON.stringify` calls it
- Bun's `console.log` prints non-enumerable own properties, and Node's prints a `Proxy`'s target
- Deno and Bun read `Symbol.for('nodejs.util.inspect.custom')`, `Bun.inspect.custom` is that symbol, and `Deno.customInspect` differs from `Symbol.for('Deno.customInspect')`, which Deno also reads
- Copies of rows [09] and [10] (`{ ...r }`, `structuredClone(r)`) hold data fields and print the secret

Declarations emitted under `isolatedDeclarations` give `() => Postgres` for every means with the interface unchanged, and no means imports anything. In a literal returned as `Postgres`, `__proto__`, `toJSON`, and a computed key from a `const` holding `Symbol.for(...)` each fail TS2353, while `[Symbol.for('nodejs.util.inspect.custom')]` written inline passes.

Row [10] is the file's means: each record holding a secret, `Resources` with a `secret()` setting among them, comes from one helper of the file, with app code unchanged:

```typescript
const hiding = {
    toJSON(this: object): object {
        return Object.fromEntries(Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [key, field.get ? '<hidden>' : field.value]));
    },
};
const sealed = <Open extends object, Secret extends object>(open: Open, secret: Secret): Open & Secret => Object.setPrototypeOf(
    Object.defineProperties(open, Object.fromEntries(Object.entries(secret).map(([key, value]) => [key, { get: () => value, enumerable: true }]))), hiding);

db: sealed({ host: read('ZIRBANA_DB_HOST'), port: port('ZIRBANA_DB_PORT'), user: read('ZIRBANA_DB_USER'), database: read('ZIRBANA_DB_DATABASE') },
           { password: read('ZIRBANA_DB_PASSWORD'), url: read('ZIRBANA_DB_URL'), poolUrl: read('ZIRBANA_DB_POOL_URL') }),
```

- `Open & Secret` keeps a missing or misspelled field a TS2741 error and checks no excess field
- `resources()` still reads every variable at its call, and each getter returns a value read once
- `new S3Client({ ...files, credentials: files })` signs from a sealed `files`, its credential provider returning the record itself, and `new Bun.S3Client(files)` presigns as from a spread copy

What each client printed of its secret when it threw, built from a URL and from options, at a closed port (`ECONNREFUSED`) and at a local server refusing its login (`28P01`, `WRONGPASS`, a 403 `SignatureDoesNotMatch`), read through `util.inspect`, `String`, `stack`, and `JSON.stringify`, alike on each runtime:

| [INDEX] | [CLIENT]                                                   | [ERROR]   | [CLIENT_INSPECT]            |
| :-----: | :--------------------------------------------------------- | :-------- | :-------------------------- |
|  [01]   | `postgres` 4.1.1                                           | No secret | `options.pass`              |
|  [02]   | `redis` 6.4.0                                              | No secret | `Class { _eventsCount: 1 }` |
|  [03]   | `@aws-sdk/client-s3` 3.1177.0, `{ ...files, credentials }` | No secret | `config.secretAccessKey`    |
|  [04]   | `@aws-sdk/client-s3` 3.1177.0, `credentials` alone         | No secret | `[Getter/Setter]`           |

- Row [01]: `util.inspect(sql)` prints the password Postgres.js parsed from a URL or took as an option
- Row [03]: decision [496]'s spread calls each getter and copies `secretAccessKey` into `s3.config`, which `util.inspect(s3)` prints under every means

## [11]-[PEERS]

TypeScript peers that `research/accessor-peers.md` lacks, read at their newest release:

| [INDEX] | [PEER]         | [VERSION]               | [READS]                                                   | [CLIENT_OWNER]    | [TEST_REPLACES]    |
| :-----: | :------------- | :---------------------- | :-------------------------------------------------------- | :---------------- | :----------------- |
|  [01]   | Effect         | 4.1.5                   | `Config.Redacted('<NAME>')` into `PgClient.layerConfig`   | A `Layer`'s scope | Another `Layer`    |
|  [02]   | Nitro          | 3.0.261103-rc           | `NITRO_<KEY>_<SUBKEY>` onto a typed runtime configuration | App code          | Variables          |
|  [03]   | AdonisJS       | `@adonisjs/env` 7.1.1   | `Env.create(appRoot, schema)` validated at boot           | Its container     | Container bindings |
|  [04]   | NestJS         | `@nestjs/config` 12.1.1 | `ConfigService` injected into a provider factory          | Its container     | `overrideProvider` |
|  [05]   | Testcontainers | 12.2.2                  | Started container's host and port                         | Test code         | Not applicable     |

- [01]: `layerConfig: (config: Config.Wrap<PgPoolConfig>) => Layer` (`@effect/sql-pg@4.1.5:dist/PgClient.d.ts:229`), with `url` typed `Redacted` (`:79`), and `Config.Redacted` hides a value from logs and `toString` (`effect@4.1.5:dist/Config.d.ts:1405-1422`)
- [02]: `applyEnv` walks the configuration with prefix `NITRO_` and the snake case of each key path (`nitro@3.0.261103-rc:dist/runtime/internal/runtime-config.mjs:7-30`)
- [03]: `static create<Schema>(appRoot: URL, schema: Schema): Promise<Env<{ [K in keyof Schema]: ReturnType<Schema[K]> }>>` (`@adonisjs/env@7.1.1:build/src/env.d.ts:35-39`)
- Frameworks that own a container or a runtime (Effect, AdonisJS, NestJS, Encore, Nitric, Convex) hand app code a client, and tools outside the app (SST, Aspire, Nitro, Railway) hand it values

## [12]-[CONTRADICTIONS]

Spec lines these facts contradict:

| [INDEX] | [LINE]                            | [SPEC]                                                | [FACT]                                                                                       |
| :-----: | :-------------------------------- | :---------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | DESIGN decision [279], [280]      | Share users hold `-@dangerous`                        | GLIDE, the Valkey organization's client, refuses to connect without `INFO` (section 03)      |
|  [02]   | DESIGN decision [333]             | Object storage gives five properties                  | S3 clients need path addressing and SeaweedFS refuses a default presigned `PUT` (section 04) |
|  [03]   | DESIGN decision [246]             | Runner is the parent of the process starting `attach` | `bun test`, `deno test`, and Vitest's `threads` pool start it from the runner (section 08)   |
|  [04]   | DESIGN decision [269]             | PgBouncer in transaction mode, `POOL_URL` passes it   | Named statements need `max_prepared_statements` above zero, its default (section 02)         |
|  [05]   | SHAPE:499                         | Processes send "inside its own transaction"           | A queue's `URL` names database `queue`, apart from the app's (section 05)                    |
|  [06]   | `phase-06-plan.md` gap [04.8][07] | `cors` lets a browser upload through a presigned URL  | The SDK's default presigned `PUT` fails `BadDigest` on SeaweedFS 4.55 (section 04 row [05])  |

## [13]-[UNVERIFIED]

- Unverified: whether `pg-native` over libpq of PostgreSQL 18 or later reaches protocol 3.2 through `max_protocol_version` in its connection string, settled by a `pg-native` connection to 19.0 with that parameter and `pg_stat_ssl` or a packet capture
- Unverified: `Bun.SQL`'s channel binding, direct TLS, and pipelining, settled by reading `oven-sh/bun@bun-v1.4.5:src/sql/postgres`
- Unverified: whether `iovalkey` 0.4.0 speaks RESP3, where a search of its declarations for `protocol` and `resp3` found none, settled by `HELLO 3` in a capture
- Unverified: GLIDE under RESP3 and its client cache against Valkey 9.2 with a user that holds `INFO`, not run
- Unverified: S3 path addressing from a container through a network alias of decision [284], settled by the S3 case run inside a container on the member's network
- Unverified: RustFS rows [07] and [09] of section 04 under `forcePathStyle`, not run
- Unverified: Node 27's `--allow-env`, which `research/versions.md` names, settled by section 07 rows [07] and [08] under `v27.0.0-alpha`
- Unverified: an editor's hover of a sealed field of section 10, where only emitted declarations were read, settled by a language server's `textDocument/hover`
- Unverified: what a structured logger (`pino`) writes of a sealed record, settled by one log line of each
- Unverified: whether `zirbana/test`'s record can carry `Symbol.asyncDispose` and stay assignable to the file's interfaces under `exactOptionalPropertyTypes`, settled by the S12 client's type test
