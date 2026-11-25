# [OPEN_ROWS_7]

Read at `HEAD` `8abc189` on 2026-11-24, for rows [165], [166], [170], [172], [179], [181], and [182] of `STANDARD.md` section 08 and decision [477]. Peer facts rest on two files beside the trials, each citing `owner/repo@sha:path:line`: `<scratchpad>/agents/open-rows-7/peers/placement-peers.md` and `<scratchpad>/agents/open-rows-7/queues/queue-in-app-db.md`. Trials ran on this Mac: `cargo deny` 0.21.0 over exports of `HEAD`, seven test runners under one probe, and PostgreSQL 19.0 with pgmq 1.13.2 and PgBouncer 1.26.1 in one container, removed after. Drafted decision rows use `[new-N]` for their index, and this file decides nothing.

## [01]-[PLACEMENT]

Row [165] asks three questions. Peers read at their newest commit:

| [INDEX] | [PEER]  | [REPLICAS]                                                     | [HOST_PORT]                                       | [PROXY]                                          |
| :-----: | :------ | :------------------------------------------------------------- | :------------------------------------------------ | :----------------------------------------------- |
|  [01]   | Kamal   | No count, one container per host per role                      | None, kamal-proxy reaches each on network         | Hosts of proxied roles alone, never across hosts |
|  [02]   | Uncloud | Round-robin over shuffled machines, stacked past their count   | Ingress or host mode, conflicts unchecked         | Caddy on every machine, routes across its mesh   |
|  [03]   | Swarm   | Node with fewest tasks of the service, stacked past node count | Ingress conflict refused, host-mode task waits    | Routing mesh on every node                       |
|  [04]   | Nomad   | Binpack with an anti-affinity penalty, `distinct_hosts` hard   | Port collision refused at planning                | None of its own                                  |
|  [05]   | Coolify | One full copy per additional server                            | From `ports_mappings`, duplicates checked per app | One per server unless its type is `NONE`         |

Citations, in row order:
- Kamal: `basecamp/kamal@e3ec7b6:lib/kamal/configuration/role.rb:124-130`, `:167-176`, `commands/app.rb:16-35`, `cli/app/boot.rb:46-57`
- Uncloud: `psviderski/uncloud@0d0abc4:pkg/client/deploy/strategy.go:88-91`, `:158-161`, `pkg/api/service.go:189` (a `TODO` on port conflicts), `internal/machine/caddyconfig/controller.go:135`
- Swarm: `moby/swarmkit@a34f01e:manager/scheduler/scheduler.go:708-735`, `filter.go:315-354`, `manager/controlapi/service.go:565-635`
- Nomad: `hashicorp/nomad@359056d:scheduler/feasible/rank.go:245-256`, `:849-864`, `feasible.go:916-942`
- Coolify: `coollabsio/coolify@7b666d9:app/Jobs/ApplicationDeploymentJob.php:3812-3858`, `:5315`, `app/Models/Server.php:2218-2226`

Specs that already bind each answer:
- Under `'cluster'` the scheduler spreads `replicas`, and app rows are identical under both values of `scheduling` (`DESIGN.md` 07.3), so `replicas` is a total under both
- Plans are hashed and compared, so placement is deterministic, and Uncloud's shuffle cannot enter
- Decision [40] refuses a routed process on two machines, so a proxy reaches its own machine alone, and an instance on a machine with no route serves nothing
- Releases start beside the old one with no published port (`DESIGN.md` 09.3), and a part reached from another machine is published on its private address alone (decision [258])
- `local` already refuses two processes of one port as `Refusal::Duplicate` of `Subject::Port` (`crates/resolver/src/lib.rs:118-123`, decision [255])

> | [new-1] | Under `'machine'` a process's `replicas` is its total, spread over the machines its `place` rows name in name order, each taking `replicas` divided by their count and the first machines one more for the remainder, and `replicas` fewer than those machines is refused as `Unhonored` of `replicas` | Under `'cluster'` `replicas` is the total a scheduler spreads, and app rows are identical under both values (DESIGN 07.3); Swarm gives the same sums (`swarmkit@a34f01e:manager/scheduler/scheduler.go:708-735`); a plan is compared, so Uncloud's shuffle cannot enter; a row that places nothing is a placement no writer sees, as Nomad's `distinct_hosts` fails it (`nomad@359056d:scheduler/feasible/feasible.go:916-942`) (open row [165], 2026-11-24) |

> | [new-2] | An app process publishes no host port: its machine's proxy reaches it over the environment's Docker network, a process or part on its machine by its alias there, and one on another machine through its machine's private address alone at its `port`, and two holders of one host port on one machine, a proxy instance's 80 and 443 among them, are refused at planning as `Refusal::Duplicate` of `Subject::Port` by both | Kamal's app containers publish none (`kamal@e3ec7b6:lib/kamal/commands/app.rb:16-35`), a release starts with no published port (DESIGN 09.3), decision [258] publishes a part the same way, Nomad refuses a collision at planning (`rank.go:245-256`) where Uncloud leaves it unchecked (`service.go:189`), and `local` refuses one port twice as decision [255] states (open row [165], 2026-11-24) |

> | [new-3] | Under `'machine'` a reverse proxy instance runs on each machine a route lands on, and on no other | Decision [40] keeps a route on its target's machine, categories left out create nothing (DESIGN 05), and Kamal boots its proxy on hosts of proxied roles alone (`role.rb:167-176`), where Uncloud and Coolify run one everywhere because they route across machines (`controller.go:135`) or serve a dashboard (open row [165], gap [15] of `research/resolver.md`, 2026-11-24) |

Hosted form under `hosting: 'vendor'`:
- Coolify sends app traffic through a Cloudflare Tunnel to its own proxy at `http://localhost:80`, with TLS ending at Cloudflare and its HTTPS redirect off (`coollabsio/coolify-docs@7e97a72:content/docs/integrations/networking/cloudflare/tunnels/all-resource.mdx:122-160`)
- Uncloud has no tunnel and no proxied-record mode
- Vendor proxies forward to an origin, so a machine's instance stays and holds its routes

> | [new-4] | The hosted form of a reverse proxy is the account's DNS vendor proxying each route's record in front of the machine's own instance, which keeps ports 80 and 443 and its routes, so a move to the hosted form changes each record and the instance's certificate source alone | A vendor proxy forwards to an origin that routes by host name, as Coolify's Cloudflare guide sends traffic to its own proxy (`coolify-docs@7e97a72:…/all-resource.mdx:122-160`), and decision [40] already holds routes per machine (open row [165], 2026-11-24) |

Which certificate the instance holds behind a proxied record stays open (section 08).

## [02]-[OPTION_A_FORM_LACKS]

Decisions [169] and [193] leave a test of a refused option without four things:
- First option a form lacks is decision [464]'s `versions` under R2, and `bucket(...)` holds it in `crates/document/src/app.rs:136`
- Cloudflare's S3 page marks `PutBucketVersioning` and `PutBucketPolicy` unimplemented and `PutBucketCors` and `PutBucketLifecycleConfiguration` implemented (`developers.cloudflare.com/r2/api/s3/api/`), so `public`, which decision [464] sets through `PutBucketPolicy`, fails under R2 too
- `By` holds `Hosted` ("where its form is a vendor's") and no variant that names a form (`crates/types/src/refusal.rs:160-203`), where `DESIGN.md` 05 has a refusal name part, option, and form
- Decision [193] names a role in the description and no key or value, and a `Field` for each of the four bucket options is unstated

> | [new-5] | Under R2 a bucket's `public` and `versions` are refused as `Unhonored` by that form, and `cors` and `expire` pass; each field's annotation in the description lists the forms that hold it, and the refusal names the form by its vendor's word, amending decision [464] | R2 implements neither `PutBucketPolicy` nor `PutBucketVersioning` and implements both CORS and lifecycle calls (Cloudflare's S3 API page, 2026-11-24), and DESIGN 05 names the form in the refusal (open row [165], 2026-11-24) |

Golden case then states `forms` with `cloudflare.r2(...)` and an app's `bucket({ versions: true })`, and expects one refusal naming the share, `versions`, and `r2`.

## [03]-[SQLX]

Row [170], tried in exports of `HEAD` with `sqlx` 0.9.1 at `postgres` and `runtime-tokio` added to `crates/drivers`:

| [INDEX] | [ROUTE]                                             | [ALL_TARGETS] | [FIVE_TARGETS] | [COST]                                                       |
| :-----: | :-------------------------------------------------- | :------------ | :------------- | :----------------------------------------------------------- |
|  [01]   | `sqlx` 0.9.1 as released                            | Bans fail     | Bans fail      | `hashbrown` 0.16.1 beside 0.17.2                             |
|  [02]   | Lockfile holds `indexmap` at 2.13.1                 | Pass          | Pass           | Against newest only, undone by `cargo update`                |
|  [03]   | `sqlx` `main` as a Git dependency                   | Sources fail  | Sources fail   | `jiff-sqlx` would pull the released `sqlx` beside it         |
|  [04]   | `sqlx` `main` by `[patch.crates-io]`, Git row       | Pass          | Pass           | One `allow-git` row; crates.io refuses it at a first publish |
|  [05]   | `tokio-postgres` 0.7.18, `deadpool-postgres` 0.14.2 | Bans fail     | Pass           | Moves decision [275] and ledger row [19]; no `jiff` 1 type   |

Sources of each row:
- `sqlx-core` 0.9.1 names `hashbrown` 0.16 and `hashlink` 0.11 itself and re-exports `hashbrown::HashMap` (`sqlx-core-0.9.1/src/lib.rs:100`), so no `hashlink` release removes the second copy; `hashlink` 0.12.2 and `indexmap` 2.14 read `hashbrown` 0.17, `indexmap` 2.13.1 reads 0.16.1
- `launchbadge/sqlx@c7f014b897` (2026-11-24, "Bump hashbrown to v0.17 (#4548)") names `hashlink` 0.12 and `hashbrown` 0.17 in `sqlx-core/Cargo.toml:102-105`, three commits past `v0.9.1`, and crates.io's newest is 0.9.1 of 2026-11-18
- Row [04] patches `sqlx`, `sqlx-core`, and `sqlx-postgres` to that commit with `allow-git = ["https://github.com/launchbadge/sqlx"]`, and the lock then holds one `sqlx`, one `hashbrown` 0.17.2, and `jiff-sqlx` 1.0.0
- Row [05] fails over all targets on `wasi` 0.11.1 beside 0.14.7, the second through `whoami` 2.1.3's default features under `tokio-postgres`, and passes with `-t` for the five targets of `rust-toolchain.toml`, the `[graph] targets` ledger row [23] already needs
- `postgres-types` 0.2.14 has `with-jiff-0_1` and `with-jiff-0_2` and no `jiff` 1 feature, at its release and on `master` `6c161e3226` of 2026-10-03
- `skip` row for `hashbrown@0.16` widens `STANDARD.md` section 01's rule, since a normal dependency pins it and no macro does, and builds two copies of `hashbrown` into the engine and the worker

Row [172], `jiff-sqlx` 1.0.0 read in source:
- Features `postgres`, `sqlite`, and `serde`; it names `sqlx` ^0.9.0 with no default feature and `jiff` ^1.0.0 at `std` (`Cargo.toml`)
- `Timestamp` wraps `jiff::Timestamp` as `timestamptz`, OID 1184 with array 1185, and decodes binary microseconds from 2000-01-01 and text by `jiff`'s parser (`src/postgres.rs:69-120`)
- `ToSqlx` converts a `jiff` value into its wrapper, and `From` converts both ways (`src/wrappers.rs:16-30`, `:110-135`)
- `ZonedDateTime` has no PostgreSQL encode, since PostgreSQL stores no zone (`src/wrappers.rs:24-70`)
- It passes every check beside `sqlx` with `indexmap` held and beside the patched `sqlx`

> | [new-6] | `sqlx` enters at `launchbadge/sqlx` `c7f014b897` through `[patch.crates-io]` for `sqlx`, `sqlx-core`, and `sqlx-postgres`, with `deny.toml` allowing that one Git source, and both leave in the commit that takes the first release past 0.9.1; `jiff-sqlx` 1.0.0 at `postgres` decodes `enqueued_at` into `jiff::Timestamp`, amending decision [303]'s reason | That commit holds one `hashbrown` and passes every check over every target with `jiff-sqlx` (trial, 2026-11-24); holding `indexmap` keeps a release older than the newest, a `skip` row covers a pin no macro makes, and `tokio-postgres` holds no `jiff` 1 type and moves decision [275] (open rows [170] and [172], 2026-11-24) |

## [04]-[ANOTHER_APP]

Row [181]. Each peer gives a caller:

| [INDEX] | [PEER]  | [GIVES]                                                                  | [SOURCE]                                                            |
| :-----: | :------ | :----------------------------------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Aspire  | `{NAME}_{ENDPOINT}` as a URL, and `services__{name}__{scheme}__{index}`  | `microsoft/aspire@2d325b1:…/ResourceBuilderExtensions.cs:1086-1114` |
|  [02]   | Render  | `host`, `port`, and `hostport`, `connectionString` for data stores alone | `render.com/docs/blueprint-spec`                                    |
|  [03]   | Railway | `RAILWAY_PRIVATE_DOMAIN`, the caller adding the port                     | `docs.railway.com/guides/private-networking`                        |
|  [04]   | Kamal   | Accessory's name on the `kamal` network, no stable name for an app       | `kamal@e3ec7b6:lib/kamal/configuration/accessory.rb:29-31`          |
|  [05]   | SST     | `Resource.X.service` and `Resource.X.url`                                | SST's linking docs                                                  |

Aspire writes a URL because its endpoint holds a scheme (`EndpointReference.cs:469-500`). A process row states `port` and no scheme, and no `needs` value names another app's process today.

> | [new-7] | An app names another app's process by a key of its `needs` holding that process's reference, and receives `HOST` and `PORT`: the process's alias and `port` on its machine's Docker network, its machine's private address under decision [new-2] from another machine, and `127.0.0.1` with its `port` under `local`, with no `URL` | Render gives `host` and `port` (`render.com/docs/blueprint-spec`), Railway a name and the caller's port, Aspire's URL needs a scheme its endpoint holds and a process row lacks, decision [150] already references a process, and decision [255] holds one port per process under `local` (open row [181], 2026-11-24) |

## [05]-[QUEUE_DATABASE]

Row [182]. Facts from the queue file and its trial:
- `pgmq.send` is one plain `INSERT` with no autonomous transaction (`pgmq/pgmq@51468f6:pgmq-extension/sql/pgmq.sql:836-866`), and an order insert and a send in one transaction were both kept on `COMMIT` and both gone on `ROLLBACK`, through PgBouncer's transaction mode too (trial)
- pgmq maintainers call an app's transaction "one of the big selling points of pgmq over queues outside the database" (pgmq issue #257)
- Each database owner, no superuser, ran `CREATE EXTENSION pgmq` in its own database, and each database got a separate `pgmq` schema (trial)
- Queue tables belong to the role that ran `pgmq.create`, and the owner's `ALTER DEFAULT PRIVILEGES` did not cover a queue another role created (trial)
- PgBouncer keeps one pool per database and user, so one pool served data and queue (`pgbouncer/pgbouncer@f03e9bf:doc/usage.md:419`, trial)
- Queues beside app tables share their vacuum horizon: an open repeatable-read transaction left 1005 dead queue rows unremovable in its database while the other database removed all 1000 (`postgres@5c839a2a:src/backend/storage/ipc/procarray.c:1778-1803`, trial)
- Second apps cannot reach a queue in another app's database, since a connection reaches one database (`manage-ag.sgml:36-38`), and `postgres_fdw` commits its remote side apart, with no two-phase commit (`postgres-fdw.sgml:1123-1131`)

Peers:

| [INDEX] | [PEER]          | [QUEUE_TABLES]                        | [ENQUEUE_IN_APP_TRANSACTION]                                                       |
| :-----: | :-------------- | :------------------------------------ | :--------------------------------------------------------------------------------- |
|  [01]   | River           | App's database, encouraged            | `InsertTx` (`riverqueue/river@8468ff2:client.go:1940-1946`)                        |
|  [02]   | Oban            | App's database, `prefix` for a schema | `Ecto.Multi` in `Repo.transaction` (`oban-bg/oban@0704bf0:README.md:75-79`)        |
|  [03]   | Graphile Worker | Schema `graphile_worker` of the app   | `add_job` from app SQL (`graphile/worker@4cda192:website/docs/sql-add-job.md:6-9`) |
|  [04]   | pg-boss         | Its own schema, `db` adapter          | Through the app's connection (`timgit/pg-boss@7afc62d:docs/api/adapters.md:3`)     |
|  [05]   | Solid Queue     | Separate `queue` database by default  | Same database called "a sharp tool" (`rails/solid_queue@b9c646a:README.md:850`)    |

Rails' guide chose the separate database "precisely to avoid implicit coupling" and offers `enqueue_after_transaction_commit`, off by default (`rails/rails@3f290b7:guides/source/active_job_basics.md:1126-1172`).

> | [new-8] | A queue request that names a PostgreSQL key of its own app's `needs` lives in that share's database, its `URL` that database's, so a send joins the app's transaction, and the engine installs decision [300]'s SQL there as that database's owner; such a queue belongs to its app alone, another app naming it is refused as `Unresolved`, and a queue that names no key keeps decision [287]'s `queue` database | pgmq's send is plain SQL that commits and rolls back with the app's writes, River, Oban, Graphile Worker, and pg-boss enqueue in the app's transaction, a database owner installs pgmq with no superuser, one PgBouncer pool serves both, and a connection reaches one database, so a shared queue stays in `queue` (open row [182], 2026-11-24) |

Owner's question, since the request gains a field a consumer writes:
- Field beside the `queue` default, as drafted: transactional enqueue where asked, and that queue's dead rows wait on the app's long transactions
- Every queue in its app's database: every send transactional, and no queue shared between apps
- No such field: `SHAPE.md` section 05.2's "inside its own transaction" names the `queue` database's transaction, and an app needing atomicity writes an outbox table

## [06]-[SESSION_LABEL]

Row [179], a trial on 2026-11-24. A probe stood in for `attach`: test code started it as a child, and it logged its ancestors with each one's process group and session. Runners: `bun test` 1.4.5, `deno test --parallel` 2.9.8, Vitest 5.1.1 on Node 26.13.1 with `--pool forks` and `--pool threads`, pytest 9.2.0 with and without pytest-xdist 3.8.0 `-n 3`, and `dotnet test` on SDK 11.0.100 over two MSTest.Sdk 4.5.3 projects on Microsoft.Testing.Platform. Each ran twice in five ways: in sequence from one shell, at once from one shell, at once and in sequence from one shell under job control (`set -m`), and once from each of two sessions.

| [INDEX] | [RUNNER]         | [TEST_CODE_IN]       | [PARENT] | [PARENT_SHARED]      | [GROUP_SHARED]      |
| :-----: | :--------------- | :------------------- | :------- | :------------------- | :------------------ |
|  [01]   | `bun test`       | Bun's own process    | Shell    | One shell, every way | Without job control |
|  [02]   | `deno test`      | Deno's own process   | Shell    | One shell, every way | Without job control |
|  [03]   | Vitest `threads` | Vitest's own process | Shell    | One shell, every way | Without job control |
|  [04]   | Vitest `forks`   | One fork per file    | Vitest   | Never                | Without job control |
|  [05]   | pytest           | pytest's own process | Shell    | One shell, every way | Without job control |
|  [06]   | pytest-xdist     | Three workers        | pytest   | Never                | Without job control |
|  [07]   | `dotnet test`    | One host per project | `dotnet` | Never                | Without job control |

Results:
- One run gave one parent, one process group, and one session to every test process under all seven, so decision [246] never splits a run
- Two sessions gave two labels under every key
- No key from ancestry separates two runs a shell without job control starts at once under rows [01], [02], [03], and [05], where test code runs in the runner's own process
- Process groups outlive their leader's exit while a member lives, and POSIX reuses no process group id until that group's lifetime ends

> | [new-9] | A session label is the SHA-256 in hex of `<pid>:<start>:<pgid>`, the pid and start of decision [246]'s runner and the process group of `attach`, read by `rustix::process::getpgrp` | The trial of 2026-11-24 gave one parent and one group to each run of seven runners, the parent alone joined every run of one shell where test code runs in the runner, the group separated every run a shell under job control starts, the parent separated each run of a runner with workers, and `rustix` 1.1.6 already in use reads the group (`src/process/id.rs:195`) (open row [179], 2026-11-24) |

Two runs sharing a label lose no work: the later one joins fixtures the earlier one left within decision [247]'s 10 seconds, or waits on their removal under decision [437].

## [07]-[WORKER_SETTINGS]

Row [166], its half on settings:
- `ARCHITECTURE.md` section 05 lists five messages (envelope, poll result, complete, send, shutdown) and none holds a worker's `source`, `timeout`, or `retry`
- `Memory::new(retry, timeout)` takes `Duration` (`crates/worker/src/memory.rs:60`), and `Memory::shutdown` takes its grace as `Duration` (`:154`)
- Core already reads a message's `delay` as stated text through one decoder with its field path (`crates/worker/src/decisions.rs:210-219`), as decision [119] states
- `concurrency` and dispatch belong to each language (`ARCHITECTURE.md` section 05), so no message holds them

> | [new-10] | A binding opens each worker with one message holding `source` as its link (`{ "store": "memory" }` for `memory()`), `timeout` as stated text, and `retry` as `{ attempts, cap, dead }`, and asks for shutdown with `{ "grace": <text> }`; the core reads each time as decision [119] reads `delay`, an absent field takes decision [96]'s value, and `Memory::new`, `shutdown`, and each store take the decoded message in place of durations | No message holds them (ARCH 05), the core reads `cap` and `timeout`, and a binding that parsed `'2m'` would hold a second grammar against decision [119] (open row [166], 2026-11-24) |

## [08]-[BOLLARD]

Decision [477] and ledger row [14]:
- crates.io's newest `bollard` is 0.21.1 of 2026-08-16 and its newest `bollard-stubs` 1.53.2-rc.29.3.1 of 2026-11-15
- `master` is `b12ebd0` of 2026-11-24 19:14, the commit `behind/docker-api-150-newest.md` read, at version 0.22.0 unreleased, still naming `API_DEFAULT_VERSION` 1.53 and pinning `bollard-stubs = "=1.53.1-rc.29.3.1"` (`Cargo.toml:67`)
- `master` pins the version of every client its constructors build, `connect_with_custom_transport` among them, and writes it as a `/v1.53` path prefix (`src/docker.rs:262-295`, `:790`, `src/uri.rs:88-91`), where 0.21.1 holds no pinned state, so decision [202]'s transport, which writes `/v1.53` itself, doubles the prefix on 0.22.0
- Breaking changes on `master` since 0.21.1: `rustls-platform-verifier` in place of `rustls-native-certs` (#860) and export options on `export_image` (#870)

What a request `bollard` does not type would give:
- Per-device blkio update: `ContainerUpdateBody` already holds the five lists at 1.53 (`codegen/swagger/src/models.rs:2172-2196`), and only a path at `/v1.55` or later makes the daemon apply them, so nothing is untyped, and no `SHAPE.md` field states such a limit
- JSON logs: `with_request_modifier` adds an `Accept` header (`bollard-0.21.1/src/docker.rs:1339`), but `bollard`'s framing reads `application/jsonl` as neither multiplexed nor raw and falls back to the TTY guess (`master src/docker.rs:1777-1791`), so the engine would decode each line itself for a stream and a timestamp that multiplexed frames with `timestamps` already give, from a handler Docker marks experimental

## [09]-[CONTRADICTED]

- `DESIGN.md` decision [303]'s reason, that `sqlx` decodes no `timestamptz` into `jiff`: `jiff-sqlx` 1.0.0 does (`src/postgres.rs:69-120`)
- `STANDARD.md` row [170]: `sqlx-core` itself names `hashbrown` 0.16, beside `hashlink` 0.11
- `DESIGN.md` decision [464] names `versions` alone under R2, where R2 also lacks `PutBucketPolicy`, which sets `public`
- `SHAPE.md` section 05.2's "inside its own transaction" holds only the `queue` database's transaction under decision [287]
- `BRIEF.md` decision [13] and `DESIGN.md` 06.3's "each machine runs one instance" read as every machine, against [new-3]
- `DESIGN.md` decision [202]'s prefix written by the transport doubles once `bollard` 0.22.0 is taken

## [10]-[UNVERIFIED]

- Certificate of a machine's instance behind a proxied Cloudflare record, whether Traefik's TLS challenge completes there or a Cloudflare origin certificate replaces it: one route on a real zone with `proxied: true`
- Backblaze B2's versioning, bucket policy, CORS, and lifecycle calls: Backblaze's per-call S3 reference pages
- Release of `sqlx` past 0.9.1 that holds `c7f014b897`: crates.io's `sqlx` versions
- Interactive zsh and fish, and a CI step, against `set -m` and plain `bash -c`: the probe under each
- POSIX section number for process group reuse: XBD "Process ID Reuse" in POSIX.1-2024
- Railway's `PORT` as a reference variable and Render's full `RENDER_*` list: `docs.railway.com/guides/public-networking` and `render.com/docs/environment-variables`
- Stacked Uncloud replica on one host port failing at start: one trial on two machines
