# [ACCESSORS_PYTHON]

Facts on what the Python file of decision [344] can hand app code, read on 2026-11-24 for Python alone, with no reading of the TypeScript, C#, or Rust research: client packages for each store at their newest release, read in their installed source and release notes, trials of each against the pinned members on this Mac, what Python 3.15 and its checkers accept in a generated module, how a test reaches a fixture, and how Python peers hand a program its resources. Spec files read: `CLAUDE.md`, `BRIEF.md`, and `STANDARD.md` whole, `SHAPE.md` sections 03.3, 03.6, 04 to 07, and 09, `DESIGN.md` section 05's variable rules and decisions [16], [57], [246], [262], [265], [266], [269], [279], [280], [284] to [298], [331], [344] to [353], [376], and [388], `research/accessor-consumers.md`, `accessor-mechanisms.md`, `accessor-peers.md`, and `accessor-shapes.md` whole, `research/phase-06-plan.md` sections 03 and 04, and `research/queue-store.md` sections 01 and 02. Code read: `packages/python/zirbana/pyproject.toml` and the catalog's `*.pin` files at `HEAD`. A package citation is `<package>@<version>:<path>:<line>` inside its installed wheel, a repository citation `<owner>/<repo>@<tag>:<path>:<line>`, and `trial` cites a row of section 03 or 06. Scripts that rerun each trial sit in the scratchpad under `agents/accessors-python/`: `src/t_pg.py`, `src/t_vk.py`, `src/t_s3.py`, `lsp.py`, and the scratch app `w/api`. This file records facts and decides nothing: section 06 holds the form the trials ran, and no row picks it.

## [01]-[VERSIONS]

The runtime is CPython 3.15.2, the newest stable release, which `BRIEF.md:194` names as the app runtime, and 3.16.0a2, its newest prerelease. Every package below was read at its newest PyPI release on 2026-11-24, a prerelease named where one is newer:

| [INDEX] | [PACKAGE]                       | [VERSION]                | [RELEASED] | [CP315_WHEEL]           |
| :-----: | :------------------------------ | :----------------------- | :--------- | :---------------------- |
|  [01]   | `psycopg`, `psycopg-binary`     | 3.3.9                    | 2026-11-12 | Yes                     |
|  [02]   | `psycopg-pool`                  | 3.3.3                    | 2026-09-22 | Pure Python             |
|  [03]   | `asyncpg`                       | 0.32.0                   | 2026-10-06 | Yes, and `cp315t`       |
|  [04]   | `sqlalchemy`                    | 2.1.9                    | 2026-11-16 | Pure Python wheel used  |
|  [05]   | `pgmq` (pgmq-py)                | 1.1.5                    | 2026-11-19 | Pure Python             |
|  [06]   | `redis` (redis-py)              | 8.2.0, after 8.2.0b1     | 2026-11-23 | Pure Python             |
|  [07]   | `valkey` (valkey-py)            | 6.2.0                    | 2026-10-12 | Pure Python             |
|  [08]   | `valkey-glide`, `-sync`         | 2.6.0                    | 2026-11-06 | No: `cp39` to `cp314`   |
|  [09]   | `boto3`, `botocore`             | 1.44.11                  | 2026-11-24 | Pure Python             |
|  [10]   | `aiobotocore`, `aioboto3`       | 3.10.0, 15.5.0           | 2026-10-23 | Pure Python             |
|  [11]   | `obstore`                       | 0.12.1                   | 2026-10-27 | `cp315-abi3.abi3t`      |
|  [12]   | `minio`                         | 7.2.20                   | 2025-11-27 | Pure Python             |
|  [13]   | `pydantic-settings`, `pydantic` | 2.16.3, 2.14.4           | 2026-11-19 | `pydantic-core` `cp315` |
|  [14]   | `msgspec`                       | 0.22.0                   | 2026-09-29 | Yes, and `cp315t`       |
|  [15]   | `pytest`, `pytest-xdist`        | 9.2.0, 3.8.0             | 2026-10-27 | Pure Python             |
|  [16]   | `pytest-asyncio`                | 1.5.0, and 2.0.0a1       | 2026-11-13 | Pure Python             |
|  [17]   | `ty`, Pyright, basedpyright     | 0.0.109, 1.1.414, 1.40.2 | 2026-11-23 | Binary or Node          |
|  [18]   | `ruff`                          | 0.17.6                   | 2026-11-24 | Binary                  |
|  [19]   | `testcontainers`                | 4.15.0                   | 2026-07-24 | Pure Python             |
|  [20]   | `svcs`, `dagster`, `sst-sdk`    | 26.2.0, 1.13.31, 4.17.2  | 2026-11-19 | Pure Python             |
|  [21]   | uv                              | 0.13.9                   | 2026-11-17 | Binary                  |

- `aiobotocore` 3.10.0 pins `botocore>=1.43.115,<1.43.118`, so it and `boto3` 1.44.11 refuse to resolve in one project (`uv add`, run)
- `valkey-glide` 2.6.0 on Python 3.15 builds from its source distribution, which needs Cargo and `protoc`, and `uv add` failed with `protoc binary not found` (run)
- `dagster` 1.13.31 states `requires-python = ">=3.11,<3.15"` (`dagster-io/dagster@1.13.31:python_modules/dagster/pyproject.toml:12`), so it installs on no 3.15 app
- `minio` was last released 2025-11-27, twelve months before this reading

## [02]-[CLIENTS]

### [02.1]-[POSTGRESQL]

| [INDEX] | [FACT]                                                                                                                                                                                 | [SOURCE]                                                                                |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | `psycopg-binary` 3.3.9 bundles libpq 18.6 (`pq.version()` is 180006)                                                                                                                   | Run                                                                                     |
|  [02]   | `psycopg` holds sync and async connections and pools in one package, and runs t-strings of PEP 750 as queries through `string.templatelib`                                             | `psycopg@3.3.9:psycopg/_compat.py:34`, `psycopg/_queries.py:18-19`                      |
|  [03]   | `prepare_threshold` defaults to 5 and `None` turns off server-side prepares                                                                                                            | `psycopg@3.3.9:psycopg/_connection_base.py:392-407`, run                                |
|  [04]   | An `AsyncConnectionPool` opened in its constructor warns "deprecated and will not be supported anymore", naming `await pool.open()` or `async with`                                    | `psycopg-pool@3.3.3:psycopg_pool/pool_async.py:166-173`                                 |
|  [05]   | `asyncpg` 0.32.0 adds Python 3.15 and PostgreSQL 19, and makes pool `min_size` a maintained floor beside a new `init_size`                                                             | `MagicStack/asyncpg` release `v0.32.0`                                                  |
|  [06]   | `asyncpg` is async alone and writes the protocol itself: no protocol version negotiation appears in its source                                                                         | `rg` of `NegotiateProtocol`, `max_protocol` over the package                            |
|  [07]   | SQLAlchemy 2.1.9 reads `postgresql://` as the `psycopg` dialect, and `create_async_engine` over that URL takes psycopg's async driver                                                  | Run                                                                                     |
|  [08]   | pgmq-py requires `psycopg[binary,pool]` even for its asyncpg extra, reads `DATABASE_URL` and `PG_*` by default, and runs `CREATE EXTENSION IF NOT EXISTS pgmq CASCADE` at construction | `pgmq@1.1.5:METADATA:22-30`, `pgmq/_client_fields.py:20-28`, `pgmq/queue.py:68-71, 122` |
|  [09]   | pgmq-py's `send` takes queue, message, headers, and delay, with no key of decision [324]                                                                                               | `pgmq@1.1.5:pgmq/sync_operations.py:169-177`                                            |
|  [10]   | PgBouncer 1.26.1 defaults `max_prepared_statements` to 200, tracking protocol-level prepared statements in transaction mode                                                            | `pgbouncer/pgbouncer@pgbouncer_1_26_1:src/main.c:305`, `doc/config.md:370-376`          |

### [02.2]-[VALKEY]

| [INDEX] | [FACT]                                                                                                                                                         | [SOURCE]                                                              |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | redis-py and valkey-py each hold sync, `asyncio`, cluster, and sentinel clients and `from_url`, and each ships `py.typed`                                      | Installed trees                                                       |
|  [02]   | valkey-py is the Valkey organization's fork of redis-py                                                                                                        | `valkey-io/valkey-py@v6.2.0:README.md:146`                            |
|  [03]   | redis-py refuses client-side caching unless `server_name` is `redis` at 7.4 or later, and Valkey 9.2.0 answers `server_name:valkey` with `redis_version:7.2.4` | `redis@8.2.0:redis/connection.py:2253-2258`, run                      |
|  [04]   | valkey-py takes `cache_enabled=True` with RESP3 on its sync and its `asyncio` client                                                                           | `valkey@6.2.0:valkey/client.py:240-241`, run                          |
|  [05]   | redis-py 8.2 sends `CLIENT MAINT_NOTIFICATIONS` under `enabled="auto"` and ignores its failure                                                                 | `redis@8.2.0:redis/maint_notifications.py:633-649`                    |
|  [06]   | No client applies a key prefix to commands: `key_prefix` in redis-py filters keyspace notifications alone                                                      | `redis@8.2.0:redis/client.py:823-834`, `rg` of both                   |
|  [07]   | GLIDE takes `NodeAddress` lists and `ServerCredentials` and has no URL constructor, and holds `ClientSideCache` over RESP3                                     | `valkey-glide@2.6.0:glide_shared/cache.py:30-102`, `rg` of `from_url` |
|  [08]   | GLIDE requires `anyio[trio]`, `cffi`, and `protobuf`, and publishes its sync client as a second package                                                        | `valkey-glide@2.6.0:METADATA:12-15`                                   |
|  [09]   | Pyright strict reports `redis.asyncio.Redis.from_url` as partially unknown, and valkey-py's `from_url` as typed                                                | Trial 06[05]                                                          |

### [02.3]-[OBJECT_STORAGE]

| [INDEX] | [FACT]                                                                                                                                            | [SOURCE]                                                    |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------- |
|  [01]   | obstore is Python's binding of the Rust `object_store` crate, with sync and async calls on one store and `.pyi` types                             | `obstore@0.12.1:obstore/_put.pyi:98-176`, `_sign.pyi:24-31` |
|  [02]   | obstore's `S3Config` keys `endpoint`, `region`, `bucket`, `access_key_id`, and `secret_access_key` are the bucket's five properties in lower case | `obstore@0.12.1:obstore/_store/_aws.pyi:73-406`             |
|  [03]   | obstore takes `mode="create"` as a conditional write, uploads in parts above `chunk_size`, and signs URLs                                         | `obstore@0.12.1:obstore/_put.pyi:105-155`                   |
|  [04]   | obstore refuses an `http://` endpoint unless `client_options={"allow_http": True}`, failing with `HTTP error: builder error`                      | Trial 03[09]                                                |
|  [05]   | boto3 under a custom `endpoint_url` addresses buckets by path, for an IP address and for `localhost` alike                                        | Trial 03[08]                                                |
|  [06]   | boto3 1.44 sends `x-amz-checksum-crc32` and `x-amz-sdk-checksum-algorithm` on every `PutObject` by default                                        | Trial 03[08]                                                |
|  [07]   | boto3 is sync alone; its async form is aiobotocore, which lags botocore (section 01)                                                              | Section 01                                                  |

## [03]-[STORE_TRIALS]

Each ran on 2026-11-24 under Colima, Docker Engine 29.5.2 at API 1.54, from the catalog's pins: `postgres:19@sha256:e99b3320…`, PgBouncer 1.26.1 installed from PGDG in that image under `pool_mode=transaction` and `auth_type=scram-sha-256`, `valkey/valkey:9.2.0@sha256:1c2b25b0…` with a user made as decision [279] makes one (`~orders:*`, `+@all -@admin -@dangerous`), `chrislusf/seaweedfs:4.55@sha256:7ca46aea…` as `weed server -s3`, and `rustfs/rustfs:1.0.6@sha256:ee717072…`. Every container was named `zirbana-trial-py-…` and removed with its volume:

| [INDEX] | [CASE]                                                                              | [RESULT]                                                                              |
| :-----: | :---------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | `psycopg.connect` direct, default, then `?max_protocol_version=latest`              | `full_protocol_version` 30000, then 30002 against 19.0                                |
|  [02]   | Same through PgBouncer                                                              | 30000 both ways: PgBouncer negotiates 3.0                                             |
|  [03]   | `ConnectionPool` through PgBouncer, 60 runs of one query, default threshold         | Passed; the last server session held 3 rows in `pg_prepared_statements`               |
|  [04]   | `AsyncConnectionPool` and `asyncpg.create_pool` through PgBouncer with defaults     | Both passed with no `prepare_threshold` or `statement_cache_size` change              |
|  [05]   | redis-py and valkey-py, sync and `asyncio`, RESP2 and RESP3, through the share user | Each read and wrote `orders:*`; a key outside the prefix answered `NoPermissionError` |
|  [06]   | Client-side caching with RESP3                                                      | redis-py: `ConnectionError … supported by Redis 7.4 or later`; valkey-py: passed      |
|  [07]   | boto3 defaults: create, put, get, presigned `GET`, 12 MiB `upload_fileobj` in parts | Passed on SeaweedFS 4.55 and RustFS 1.0.6                                             |
|  [08]   | boto3 `PutObject` headers and address                                               | `/orders/<key>` path, CRC32 checksum headers, accepted by both stores                 |
|  [09]   | obstore put, get, 12 MiB in 5 MiB parts, signed `GET`, with `allow_http`            | Passed on both stores; without `allow_http` every call failed before a request        |
|  [10]   | `IfNoneMatch="*"` by boto3 and `mode="create"` by obstore, sent twice               | Second send refused: `PreconditionFailed` and `AlreadyExistsError`, on both stores    |

- No checksum default of boto3 1.44 was refused by either pinned member, so `request_checksum_calculation="when_required"` changed no result
- psycopg prepares a statement on its sixth run on one connection, so case [03] ran 60 times over a pool of 3 connections to pass the threshold

## [04]-[LANGUAGE]

| [INDEX] | [FACT]                                                                                                                                                            | [SOURCE]                                                               |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `frozendict` is a builtin on 3.15.2 and 3.16.0a2, hashable, and its union with a `dict` returns a `frozendict`                                                    | Run                                                                    |
|  [02]   | `lazy import` and `lazy from … import` of PEP 810 import an absent module without error, and its first use raises `ModuleNotFoundError`                           | Run, 3.15.2 and 3.16.0a2                                               |
|  [03]   | Annotations are evaluated lazily, so `def f() -> absent.Pool` defines with no import, and `annotationlib` reads it as a `ForwardRef`                              | Run                                                                    |
|  [04]   | PEP 695 generics (`class Fixture[R]`) type a record's class through `type[R]` in ty and Pyright                                                                   | Trial 06[06]                                                           |
|  [05]   | `field(repr=False)` keeps a value out of a frozen dataclass's `repr`, which logging and tracebacks print                                                          | Trial 06[08]                                                           |
|  [06]   | ty 0.0.109 and Pyright 1.1.414 parse `lazy from` and report an absent module as `import-not-found` and `reportMissingImports`                                     | Trial 06[07]                                                           |
|  [07]   | Pyright 1.1.414 and basedpyright 1.40.2 refuse every argument to `frozendict(...)`, from a stub declaring `__init__(self) -> None` beside the `__new__` overloads | `pyright@1.1.414:typeshed-fallback/stdlib/builtins.pyi:1372-1392`, run |
|  [08]   | Typeshed's `main` branch holds `frozendict`'s `__new__` overloads with no `__init__`, and Pyright's newest release is 1.1.414 of 2026-09-09                       | `python/typeshed@main:stdlib/builtins.pyi:1418`, GitHub releases       |
|  [09]   | ty reads `.gitignore`: a folder of ignored files is "No python files found", while imports into it resolve; `respect-ignore-files = false` checks it              | Run                                                                    |
|  [10]   | Ruff 0.17.6 skips the ignored folder under `--select ALL`                                                                                                         | Run                                                                    |
|  [11]   | Pyright checks every file under `include`, ignored or not                                                                                                         | Trial 06[05]                                                           |

## [05]-[HANDOVER]

What each form of handover gives in Python, with the trial that showed it:

| [INDEX] | [CONCERN]           | [RECORDS_ALONE]                                            | [CLIENT_FACTORY]                                                    | [READY_CLIENT]                                        |
| :-----: | :------------------ | :--------------------------------------------------------- | :------------------------------------------------------------------ | :---------------------------------------------------- |
|  [01]   | File imports        | `dataclasses`, `os`, `typing`                              | Each client the app chose, lazily                                   | Each client, at import                                |
|  [02]   | Client absent       | Nothing breaks                                             | Runs until first call; strict checkers fail the file (trial 06[07]) | Import fails                                          |
|  [03]   | Async and sync      | One record serves both                                     | One factory per form: `ConnectionPool` and `AsyncConnectionPool`    | A loop must run before an async pool opens (02.1[04]) |
|  [04]   | Lifetime and pool   | App code: a framework's lifespan, a `with`, or a container | Factory returns, app code closes                                    | File holds it for the process                         |
|  [05]   | Test replacement    | A record built by hand, or the fixture's (trial 06[06])    | A record, then the same factory                                     | Patching the module                                   |
|  [06]   | Short-lived process | `resources()` per call, a client per run                   | Same                                                                | Pays every client's start at import                   |
|  [07]   | Engine must know    | Keys, categories, properties                               | Which client and form each app installed, read from its lock        | Same                                                  |

- Python's frameworks open a pool inside their own lifetime: FastAPI's lifespan "for the whole app, … shared among requests, … clean up afterwards. For example, a database connection pool" (`fastapi/fastapi@0.165.0:docs/en/docs/advanced/events.md:9`), Dagster's resources in `setup_for_execution` and `teardown_after_execution` (`dagster-io/dagster@1.13.31:python_modules/dagster/dagster/_config/pythonic_config/resource.py:449, 455`), and svcs registers factories with "automatic cleanup and health checks" (`hynek/svcs@26.2.0:README.md:28`)
- URL properties pass whole to `psycopg`, `psycopg_pool`, `asyncpg`, SQLAlchemy 2.1, redis-py, and valkey-py, and a bucket needs five keyword arguments under boto3 and obstore alike
- App code applies a cache's `PREFIX` to each key, since no client holds a prefix (section 02.2 row [06])
- Queue records pass to a worker binding that declares its link as a `Protocol` of read-only `store`, `url`, and `name`, under ty and Pyright (trial 06[04])

## [06]-[FORM_TRIED]

The scratch app `api` (`uv init --app --package`, src layout, `uv_build`) requests `db: postgres()`, `cache: cache()`, `jobs: queue()`, `files: bucket()`, `logLevel: setting('info')`, and `stripeKey: secret()`. Its module `src/api/zirbana/__init__.py`, beside a `.gitignore` of `*`, stood in for the engine's writer:

```python
# Written by zirbana from the definition on each command that starts from it. Edits are lost at the next write.
"""What app `api` requested: `resources()` reads each value at its call, and `fixtures` holds each request."""

from dataclasses import dataclass, field
from os import environ
from typing import Final, Literal


class Unset(LookupError):
    """A variable this app reads is not set."""

    def __init__(self, name: str) -> None:
        super().__init__(f"{name} is not set; run app `api` through `zirbana exec api -- <command>`")
        self.name: Final = name


def _text(name: str) -> str:
    if (value := environ.get(name)) is None:
        raise Unset(name)
    return value


def _port(name: str) -> int:
    if not (text := _text(name)).isdecimal() or not 1 <= (port := int(text)) <= 65535:
        raise ValueError(f"{name} is {text!r}, not a port from 1 to 65535")
    return port


@dataclass(frozen=True, slots=True, kw_only=True)
class Db:
    host: str
    port: int
    user: str
    password: str = field(repr=False)
    database: str
    url: str = field(repr=False)
    pool_url: str = field(repr=False)


@dataclass(frozen=True, slots=True, kw_only=True)
class Jobs:
    store: Literal["postgres"]
    url: str = field(repr=False)
    name: str


@dataclass(frozen=True, slots=True, kw_only=True)
class Files:
    endpoint: str
    region: str
    bucket: str
    access_key_id: str
    secret_access_key: str = field(repr=False)


@dataclass(frozen=True, slots=True, kw_only=True)
class Resources:
    db: Db
    cache: Cache
    jobs: Jobs
    files: Files
    log_level: str
    stripe_key: str = field(repr=False)


def resources() -> Resources:
    """Read every value of app `api`, failing on the first one missing."""
    return Resources(
        db=Db(host=_text("ZIRBANA_DB_HOST"), port=_port("ZIRBANA_DB_PORT"), user=_text("ZIRBANA_DB_USER"),
              password=_text("ZIRBANA_DB_PASSWORD"), database=_text("ZIRBANA_DB_DATABASE"),
              url=_text("ZIRBANA_DB_URL"), pool_url=_text("ZIRBANA_DB_POOL_URL")),
        jobs=Jobs(store="postgres", url=_text("ZIRBANA_JOBS_URL"), name=_text("ZIRBANA_JOBS_NAME")),
        ...
    )


@dataclass(frozen=True, slots=True)
class Fixture[R]:
    request: str
    record: type[R]


@dataclass(frozen=True, slots=True, kw_only=True)
class Fixtures:
    db: Fixture[Db]
    cache: Fixture[Cache]
    jobs: Fixture[Jobs]
    files: Fixture[Files]


fixtures: Final = Fixtures(
    db=Fixture('{"postgres":{"extensions":["vector"],"structure":"./sql"}}', Db),
    cache=Fixture('"cache"', Cache),
    jobs=Fixture('"queue"', Jobs),
    files=Fixture('"bucket"', Files),
)
```

`Cache` (`host`, `port`, `user`, `password`, `prefix`, `url`) and the cache, bucket, and setting reads follow `Db`'s form and are cut above. App code built each client from the records:

```python
from obstore.store import S3Store
from psycopg_pool import AsyncConnectionPool
import redis.asyncio
from zirbana_worker import queue, send

from api.zirbana import resources

r = resources()
async with AsyncConnectionPool(r.db.pool_url, open=False) as db, redis.asyncio.Redis.from_url(r.cache.url, protocol=3) as cache:
    files = S3Store(r.files.bucket, endpoint=r.files.endpoint, region=r.files.region, access_key_id=r.files.access_key_id,
                    secret_access_key=r.files.secret_access_key, client_options={"allow_http": True})
    await cache.set(f"{r.cache.prefix}last", "1")
    await send(queue(r.jobs, Order), Order(id="1"), key="1")
```

A test took a fixture through a stand-in `zirbana.test`, whose `fixture[R](requested: Requested[R])` reads any object with a `request` text and a `record` callable returning `R`, and yields `requested.record(**values)`:

```python
from zirbana.test import fixture

from api.main import pool
from api.zirbana import fixtures

def test_takes_a_database() -> None:
    with fixture(fixtures.db) as db:
        pool(db)
```

Each case ran with ty 0.0.109, Pyright 1.1.414 under `"typeCheckingMode": "strict"`, and basedpyright 1.40.2 on CPython 3.15.2:

| [INDEX] | [CASE]                                                                                                    | [RESULT]                                                                                                       |
| :-----: | :-------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | `r.db.poolurl`, `r.dbx`, `fixtures.cache2`                                                                | ty `missing-attribute`, Pyright and basedpyright `reportAttributeAccessIssue`, on each                         |
|  [02]   | `d: str = r.db.port`                                                                                      | ty `invalid-assignment`, Pyright `reportAssignmentType`                                                        |
|  [03]   | `r.db.url = "changed"`                                                                                    | ty "Property `url` defined in `Db` is read-only", Pyright "Attribute "url" is read-only"                       |
|  [04]   | `queue(r.jobs, Order)` against a `Protocol` of `store`, `url`, `name`                                     | No finding in any checker                                                                                      |
|  [05]   | The module itself, Pyright strict and ty with `respect-ignore-files = false`                              | No finding; app code's one finding is redis-py's `from_url` partially unknown                                  |
|  [06]   | `reveal_type(db)` inside `with fixture(fixtures.db) as db`                                                | `Db` in ty, Pyright, and basedpyright: the fixture yields the app's own record class                           |
|  [07]   | A factory `def pool(self) -> AsyncConnectionPool` under `lazy from psycopg_pool import …`, psycopg absent | Import and construction ran; first call `ModuleNotFoundError`; Pyright strict 12 errors, ty `import-not-found` |
|  [08]   | `python -m api.main` with every variable set from the trial stores                                        | Queried, wrote a key, uploaded an object; `print(r)` showed no password, URL, key, or secret                   |
|  [09]   | Same with `ZIRBANA_DB_POOL_URL` unset                                                                     | `api.zirbana.Unset: ZIRBANA_DB_POOL_URL is not set; run app `api` through …`                                   |
|  [10]   | Same with `ZIRBANA_DB_PORT=70000`                                                                         | `ValueError: ZIRBANA_DB_PORT is '70000', not a port from 1 to 65535`                                           |
|  [11]   | `fixtures` as decision [294] states, `frozendict(postgres=frozendict(…))`                                 | ty passed; Pyright and basedpyright failed `reportCallIssue` on every call (section 04 row [07])               |

- Case [06] holds with no import of the app's module by `zirbana.test`: `Requested[R]` is a `Protocol`, matched by structure
- Case [11] runs under CPython, so the module ran while Pyright refused it

## [07]-[RUN_TIME]

| [INDEX] | [FACT]                                                                                                                                              | [SOURCE]                                                             |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Python's own reader is `os.environ`, a `Mapping` of the process's variables, and the module reads it at each `resources()` call                     | Trial 06                                                             |
|  [02]   | pydantic-settings 2.16.3 under `env_prefix="ZIRBANA_"`, `env_nested_delimiter="_"`, `env_nested_max_split=1` reads `ZIRBANA_DB_PORT` into `db.port` | Run                                                                  |
|  [03]   | Its failure names field paths (`db.url Field required`) and every failing field at once, never a variable name                                      | Run                                                                  |
|  [04]   | sst-sdk reads every `SST_RESOURCE_*` variable as JSON and raises at the first read of an unlinked name                                              | `anomalyco/sst@v4.17.2:sdk/python/src/sst/__init__.py:16-17, 90-103` |
|  [05]   | pgmq-py and testcontainers each read or write their own unprefixed names (`DATABASE_URL`, `PG_HOST`), with no prefix option                         | Section 02.1 row [08]                                                |

## [08]-[TESTS]

| [INDEX] | [FACT]                                                                                                                                          | [SOURCE]                                                                                                           |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Under `pytest -n 2` and `-n 3`, every xdist worker's parent is the controller process, so decision [246]'s runner is one per run                | Run                                                                                                                |
|  [02]   | Under `uv run pytest` with no xdist, the test process's parent is `uv`'s process, one per invocation                                            | Run                                                                                                                |
|  [03]   | `pytest_configure` runs in the controller and again in each worker, the workers holding `config.workerinput`                                    | Run                                                                                                                |
|  [04]   | A sync context manager serves a sync test and an async test's fixture alike, and `pytest-asyncio` 1.5.0 and `anyio`'s plugin run async fixtures | Trial 06[06]                                                                                                       |
|  [05]   | testcontainers 4.15.0's `PostgresContainer` defaults `driver` to `psycopg2`, so its URL reads `postgresql+psycopg2://` until `driver=None`      | `testcontainers/testcontainers-python@testcontainers-v4.15.0:src/testcontainers/community/postgres/__init__.py:55` |
|  [06]   | testcontainers removes containers through its Ryuk reaper per language, which decision [51] replaces with one engine process per user           | `BRIEF.md:261`                                                                                                     |

## [09]-[EDITORS]

A client for the Language Server Protocol opened `src/api/probe_lsp.py` holding `r.db.`, asked for completion, rewrote the module with a field `replica_url`, asked again, then sent `workspace/didChangeWatchedFiles` for the module and asked a third time:

| [INDEX] | [SERVER]                          | [BEFORE]                                        | [REWRITE_ALONE] | [AFTER_EVENT]      |
| :-----: | :-------------------------------- | :---------------------------------------------- | :-------------- | :----------------- |
|  [01]   | `ty server`                       | `database host password pool_url port url user` | Unchanged       | Adds `replica_url` |
|  [02]   | `basedpyright-langserver --stdio` | Same                                            | Unchanged       | Adds `replica_url` |
|  [03]   | `pyright-langserver --stdio`      | Same                                            | Unchanged       | Adds `replica_url` |

- Each server reads a rewrite with no restart once its client reports the change, and none reads it without that event

## [10]-[PEERS]

| [INDEX] | [PEER]            | [HANDS_OVER]                                                                           | [LIFETIME]                  | [SOURCE]                                                                        |
| :-----: | :---------------- | :------------------------------------------------------------------------------------- | :-------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | SST, `sst-sdk`    | `Resource.<Name>.<prop>` through `__getattr__`, typed by a generated `sst.pyi`         | App code                    | Section 07 row [04], `accessor-peers.md` section 02                             |
|  [02]   | Aspire            | `os.getenv("<NAME>_URI")`                                                              | App code                    | `accessor-peers.md` section 03                                                  |
|  [03]   | Dagster           | `EnvVar(str)` read by `get_value`, and a `ConfigurableResource` that builds its client | Resource hooks per run      | `dagster@1.13.31:python_modules/dagster/dagster/_config/field_utils.py:526-551` |
|  [04]   | FastAPI           | Nothing of configuration; a lifespan holding a pool                                    | Lifespan                    | Section 05                                                                      |
|  [05]   | svcs              | A registry of factories keyed by type, acquired per request                            | Container close, with pings | Section 05                                                                      |
|  [06]   | pydantic-settings | A `BaseSettings` record validated from variables at construction                       | None                        | Section 07 rows [02], [03]                                                      |
|  [07]   | testcontainers    | A container object and `get_connection_url()`                                          | `with` block, Ryuk          | Section 08 rows [05], [06]                                                      |
|  [08]   | pgmq-py           | A queue client built from its own variables or arguments                               | Client's pool               | Section 02.1 rows [08], [09]                                                    |

- Nitric's Python SDK 1.2.4 was last released 2024-12-04, and Encore holds no Python runtime, so neither has a Python form newer than `accessor-peers.md` records

## [11]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                      | [STATES]                                                                        | [FACT]                                                                                                                                                                                        |
| :-----: | :------------------------------------------ | :------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `DESIGN.md` decision [294]                  | `fixtures` is a `frozendict` of each key's request                              | `fixtures.<key>` of decision [352] and `SHAPE.md:577` needs attribute access, which a `frozendict` lacks, and Pyright 1.1.414 refuses any `frozendict(...)` call (trial 06[11])               |
|  [02]   | `DESIGN.md` decision [292]                  | A fixture returns the record `resources()` holds, with the same names and types | Python checks classes by name: a record class of `zirbana.test` fails where app code annotates `Db`, and a `Fixture[R]` holding `record: type[R]` makes the fixture yield `Db` (trial 06[06]) |
|  [03]   | `research/phase-06-plan.md` gap [04.10][06] | Gate [09] checks the Python kept file with `ty`                                 | ty passed the `frozendict` form that Pyright and basedpyright refused (trial 06[11]), and ty skips a file `.gitignore` names (section 04 row [09])                                            |
|  [04]   | `research/phase-06-plan.md` gap [04.12][11] | A `pytest11` plugin writes the app's file at `pytest_configure`                 | Under xdist that hook runs in the controller and each worker (section 08 row [03]), so a write outside the controller races                                                                   |
|  [05]   | `research/phase-06-plan.md` gap [04.12][02] | `fixture` is answered by the record of decision [292]                           | The engine's answer reaches Python as values keyed by property, which the record class takes as lower-case keyword names (`pool_url`)                                                         |
|  [06]   | `DESIGN.md` decision [297]                  | `resources()` fails naming the first variable missing                           | Python's own validators (pydantic-settings, section 07 row [03]) report every failing value in one error                                                                                      |
|  [07]   | `SHAPE.md:645`                              | `from .zirbana import resources`                                                | A relative import runs only in a module inside the package; a script run by path or `main.py` of an app with no package writes `from <package>.zirbana import resources`                      |

## [12]-[UNVERIFIED]

- Unverified: whether VS Code with Pylance or the ty extension sends `workspace/didChangeWatchedFiles` for a folder whose `.gitignore` is `*`; settled by rewriting the module with the project open in each editor
- Unverified: whether valkey-py's `asyncio` client caches with `cache_enabled=True`, which it accepted; settled by `CLIENT TRACKING` state in `CLIENT LIST` and a read served with the server stopped
- Unverified: whether `CREATE EXTENSION IF NOT EXISTS pgmq` by a queue role of decision [302] passes when the extension exists; settled by pgmq-py's constructor under that role in trial [12]'s image
- Unverified: whether a Pyright release past 1.1.414 takes typeshed's `frozendict` without `__init__`; settled by `pyright` over `frozendict({"a": 1})` at its next release
- Unverified: whether boto3's checksum defaults pass behind a vendor form (R2, B2), where both pinned members passed; settled by trial 03[08] against each vendor's endpoint
- Unverified: whether `minio-py` is maintained, beyond its last release date; settled by its repository's state, which GitHub's API did not answer during this reading
- Unverified: whether psycopg's `max_protocol_version=latest` passes through PgBouncer once a release negotiates 3.2; settled by trial 03[02] at that release
