# [APPS]

Every app reads what its declaration requested, connection values of each `needs` key and its settings, as environment variables typed by one file the engine writes in the app's own language, and reading them needs no piece of this product in production.

## [01]-[PROCESSES]

Process rows of an app hold `entry`, `port`, `once`, `gpus`, `memory`, `cpus`, and `keep` of `ready` and `stop` alone:
- `entry` is an argument list whose first word is a file of app code or a program of its image
- `once` makes a task that runs to completion at a release, in place of a process that runs continuously
- Processes restart whenever they exit under every `scheduling`, since workload controllers force `restartPolicy: Always`
- `keep` of a process for that reason takes no `start`, `restart`, or `attempts`
- Containers and daemons take the whole `keep`
- Instances take no `keep`, and their member holds how they are kept, since a field a hosted form refuses would be deleted at a move to a vendor

## [02]-[SETTINGS_AND_SECRETS]

- Apps declare each setting they read: `setting(<default>)` for a plain value, and `secret()` for a value never written in code
- Setting values are text reaching a process as one environment variable, so `setting` requires its default and a bare app is valid everywhere
- Environments override a plain setting by `set(app, values)`, printed `{ "app": "app:<name>", "values": {...} }`, text by setting key
- Check refuses a `set` row naming a key its app lacks or a `secret()` key, and a second row for one app in one environment
- Secret values sit in the secret store, and a plan refuses a missing secret by name
- `secret()` whose variable is the root key's or an owned machine's key's fails at check, naming both
- Under `local`, a `secret()` takes its value from `ZIRBANA_<SETTING>` of the environment that runs `up` or `exec`
- `local` holds no account and so no secret store: a person passes a secret through `op run` or an export, and no file holds it
- Secrets missing under `local` are refused by their variable before any part starts

## [03]-[VARIABLES]

- Connection values reach a process as `ZIRBANA_<KEY>_<PROPERTY>`, one per property of the key's category, and settings as `ZIRBANA_<SETTING>`
- Settings take an environment's `set` rows applied
- Every name holds the one prefix `ZIRBANA_`, which keeps it clear of `PATH`, `HOME`, and an app's own variables, as SST prefixes its links and Aspire its resources
- Keys and setting names are written in upper case with an underscore at each word boundary (`logLevel` as `LOG_LEVEL`, `ZIRBANA_DB_POOL_URL`)
- One variable per property, since one variable cannot hold a bucket and its key
- Names join words with single underscores and hold no `__`, since .NET configuration binds a section only at `__`
- .NET configuration reads each name as one flat key (`builder.Configuration["ZIRBANA_DB_URL"]`), and C# app code reads values through its file
- `needs` keys and settings share one namespace: check refuses distinct names yielding one variable, one key in both, and keys equal but for case
- Any language reads the variables with no library, and the app's file types them
- OpenTelemetry's own variables reach every process beside them under their standard names, which no SDK reads under a prefix

Each output of a part has one value per consumer, and only its address differs, since no one address serves a host process and a container on a Mac:
- Host processes receive `127.0.0.1` and the part's published port in `HOST`, `PORT`, and every URL
- Declared containers of `local` map outputs to the names their image reads through their `env`, with the part's alias and container port
- Fixtures return their values to test code and set no variable
- `USER`, `PASSWORD`, `DATABASE`, `BUCKET`, `PREFIX`, `NAME`, and every other value are equal for every consumer

## [04]-[CONNECTION_VALUES]

Each category has one list of properties that every member of it emits, ending in `TLS`, modelled on Aspire's connection properties:

| [INDEX] | [REQUEST]                | [PROPERTIES]                                                                                             |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `postgres`               | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `URL`, `POOL_URL`, `READ_URL`, `TLS`                     |
|  [02]   | `clickhouse`             | `HOST`, `PORT`, `USER`, `PASSWORD`, `DATABASE`, `ENDPOINT`, `TLS`                                        |
|  [03]   | `cache`, `kv`            | `HOST`, `PORT`, `USER`, `PASSWORD`, `PREFIX`, `URL`, `TLS`                                               |
|  [04]   | `bucket`                 | `ENDPOINT`, `REGION`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `TLS`, `PUBLIC_URL` if public      |
|  [05]   | `queue`, `receive`       | `STORE`, `URL`, `NAME`, `TLS`                                                                            |
|  [06]   | `stream`                 | `STORE`, `URL`, `NAME`, `APP`, `TLS`                                                                     |
|  [07]   | `mail`                   | `STORE`, `URL`, `NAME`, `FROM`, `TLS`                                                                    |
|  [08]   | `identity`               | `ISSUER`, `DISCOVERY_URL`, `JWKS_URL`, `AUDIENCE`, `TLS`                                                 |
|  [09]   | `identity({ callback })` | As `identity`, adding `CLIENT_ID`, `CLIENT_SECRET`, `CALLBACK`, `SCOPES`, a `files` app taking no secret |
|  [10]   | Another app's process    | `HOST`, `PORT`, and no `URL`, named by a `needs` key holding its reference                               |

Rules of each value:
- Each client constructor takes those parts, and an S3 client takes an endpoint and keys and no URL
- `TLS` is `true` or `false`, and every URL names its TLS mode, so a hosted form that requires TLS changes no app code
- URLs of a database are `postgresql://<user>:<password>@<host>:<port>/<database>?sslmode=<mode>`, `POOL_URL` at the pooler's port
- `POOL_URL` is a pooled endpoint and `READ_URL` a read-only one
- `pg`, Postgres.js, psycopg, asyncpg, `sqlx`, and `tokio-postgres` each read `postgresql://`
- `READ_URL` connects from the first day as a role with `default_transaction_read_only = on`, so a write through it fails in tests
- `READ_URL` equals `URL` in host until a standby exists, so adding one changes no app code
- Plans adding a standby name each app holding `READ_URL` and state that its reads can now lag, since a read of its own write then breaks
- `URL` of a cache and of a `kv()` is `redis://<user>:<password>@<host>:<port>`, `rediss://` where `TLS` is `true`
- `redis`, `ioredis`, redis-py, valkey-py, and Rust's `redis` read `redis://`, and `ioredis` and redis-py refuse `valkey://`
- `PREFIX` is the share's key prefix, `<spelling>:`
- `ENDPOINT` is `http://<host>:<port>`, or `https://` where `TLS` is `true`
- `REGION` is `us-east-1` on a self-hosted member, which ignores the region every SDK requires
- `STORE` of a queue and a stream is the member word its request resolved to, `postgres` for both
- Queue's `URL` names its home for its receiver and for a sender holding no PostgreSQL request
- Any other sender's queue `URL` names its first PostgreSQL request by key
- `URL` of a stream names the stream's database, and `APP` is the reading app's name
- No engine runs beside a sender in production to trim a stream for it, and a worker reads only what its link states
- Npgsql refuses a `postgresql://` URL and neither C# client of Valkey reads `redis://`, so C#'s file builds each one's own string
- ClickHouse values reach its HTTP interface, which every official client of the four languages speaks, and no app reaches its native port
- Analytical database's `ENDPOINT` is `http://<host>:<port>`, or `https://` where `TLS` is `true`, and holds no credential
- No ClickHouse `URL` holds credentials, since the Rust client sends a user from `with_user` alone and reads none inside its URL
- Python's ClickHouse client takes TLS from `secure` or the port, never from a scheme
- `PORT` of a self-hosted ClickHouse is its HTTP port 8123, published at a drawn loopback port under `up` and `exec`, and ClickHouse Cloud's is 8443
- C#'s file gives ClickHouse's `ConnectionString` in ClickHouse.Driver's keywords: `Host`, `Port`, `Protocol`, `Username`, `Password`, `Database`
- `Protocol` is `https` where `TLS` is `true`, else `http`
- TypeScript app code passes `endpoint` as `url` of `createClient` and never spreads the record, since `host` is that client's deprecated URL name
