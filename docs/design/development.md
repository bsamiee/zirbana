# [DEVELOPMENT]

`zirbana up` runs the whole backend on this computer until you stop it. `zirbana apply` without an environment starts the services alone and leaves them running. `zirbana exec` runs one command with the connections of an app. Fixtures give a test its own database.

Every folder with a definition is a checkout with its own containers, service ports, passwords and data. Its record is in `~/.zirbana/checkouts`.

## [01]-[SESSIONS]

`up` starts a server for each database, cache, key-value store and bucket the apps request, then builds the apps and starts their processes in containers. Containers and daemons of `local(...)` start too. [Local instances](../SHAPE.md#01-definition) put more than one database on a server. Once everything runs, `up` prints the addresses and waits:

```text
part main-app-api-db: 127.0.0.1:49731 for port 5432, 127.0.0.1:49732 for port 6432
app:api/process:web ready at 127.0.0.1:8080 (sha256:…)
```

- Ports are open to this computer alone. A process gets the `port` it declares, and services get free ones
- Service ports stay the same in later sessions. If another program took one, `up` chooses a new port and prints the move
- Checkouts that declare the same process `port` cannot serve at once. `up` reports the taken port and starts the other processes
- Each `secret()` comes from the shell that runs `up`, `stripeKey` of `app:shop` from `ZIRBANA_APP_SHOP__STRIPE_KEY`
- Containers reach a program on this computer as `host.docker.internal`
- Agents use the `up` tool of `zirbana mcp`. Its session lasts until `down`, the next `up` there or the end of that server
- `up` shows no logs, which `zirbana logs app:api --follow` does, and gives processes no `OTEL_` variables

`up` does not watch files. After an edit, run it again in a second terminal. It builds what changed, brings the databases to the declared schema and replaces the processes that differ. When the build fails, the old processes keep running as long as the first terminal does. `up` refuses a schema change that loses data unless [`structure.allow`](postgresql.md#03-declarative_schema) permits it, as in a deployment.

When one part fails, `up` holds back what needs it, names both and stays while a process of an app serves. When nothing serves, it ends with the failures.

Another `up` in the same checkout waits until the first has started, then shares its containers. Both terminals get the definition that was read last. The session ends with the last `up` or `exec` of the checkout.

## [02]-[WHAT_STAYS]

| [INDEX] | [EVENT]                                    | [RESULT]                                                             |
| :-----: | :----------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Ctrl+C, a closed terminal or a killed `up` | Containers are stopped 10 seconds later. `up` before that keeps them |
|  [02]   | Sleep                                      | Session continues after waking                                       |
|  [03]   | Restart of Docker                          | `up` ends with a failure. Run it again                               |
|  [04]   | Power loss                                 | Next `up` removes what is left of the old session and starts new     |

Databases, key-value stores and buckets keep their data in Docker volumes. No end of a session deletes them, and the next `up` opens them with the same passwords. Cache entries go with the session, and so do files an app wrote in its container. Services of `apply`, daemons and containers with the default lifetime `stable` keep running. Finished `release` tasks do not run again until [something they use changes](../../crates/infrastructure/deployment/README.md#02-local_apply), also after a killed `up`.

Images of an app go when a newer one replaces them, and the last one with the session. After a killed session process, `zirbana prune` removes it. The next `up` builds the image again from the build cache of Docker.

`up` uses the services `apply` started and leaves them running. In the other order, `apply` is refused with status 75 while a session runs the same services, and the error names that session and the version of its engine. End the session, wait 10 seconds and repeat `apply`. An updated engine is refused in the same way until the session of the old one has ended.

### [02.1]-[DELETE_DATA]

Removing a database from the definition keeps its data. To start over with one database, drop it from a second terminal while `up` runs, as `connect` needs its server. Then run `up` there, which creates the database again, empty, and runs its seeds.

```sh
zirbana connect instance:main-app-api-db -- psql -U postgres -c 'DROP DATABASE api_db WITH (FORCE)'
zirbana up
```

To start over with a whole server, end the session and delete its volume. The next `up` or `apply` warns that the data is gone and starts an empty server on the same port, with new passwords. Docker keeps a volume while a container uses it, so remove a server that `apply` started first. These commands empty all servers of the current folder:

```sh
docker ps --all --quiet --filter "label=zirbana.folder=$(pwd -P)" | xargs -r docker rm --force
docker volume ls --quiet --filter "label=zirbana.folder=$(pwd -P)" | xargs -r docker volume rm
```

To remove a whole checkout, end its sessions, delete the folder and run `zirbana prune` elsewhere. That removes its containers, daemons and images. It prints the names of the volumes and leaves them. Delete them with `docker volume rm`, and the next `prune` forgets the checkout. Every `up` prunes as well, so deleting a folder ends its services at the next `up` anywhere.

## [03]-[CHECKOUTS]

Checkouts are told apart by the path of their folder. Clones and Git worktrees start with empty databases. So does a folder you moved or renamed, and `prune` stops what ran for the old path. Move the folder back to get its data again.

Each record names the Docker engine that holds the data. When another engine is selected, commands that need Docker stop and print the recorded socket. Set `DOCKER_HOST` to that socket. If the engine lost its data, delete the record.

## [04]-[COMMANDS]

```sh
zirbana exec app:api -- pnpm test
```

`exec` runs a program of this computer in the project folder. The program finds the connections and settings of the app under the names the app reads, with addresses that work outside the containers.

- `exec` starts the servers the app needs, brings its databases to the declared schema and holds them until the command ends
- It starts no app. A command that calls another app needs `up` beside it, and a declared `port` on the called process
- Variables of your shell stay. Secrets change to the names the app reads, and `OTEL_EXPORTER_OTLP_` variables come from the definition
- Signals and output streams pass through. `exec` ends with the status of the command, or 128 plus the number of its signal
- Missing secrets and databases that are not ready end `exec` before the command starts

## [05]-[FIXTURES]

Each fixture is a PostgreSQL database for one scope of a test. [TypeScript](../../sdks/typescript/zirbana/README.md#03-test), [Python](../../sdks/python/zirbana/README.md#04-test) and [.NET](../../sdks/dotnet/Zirbana.Engine/README.md#02-test) take the generated fixture of an app or a request of your own. The engine refuses fixtures of other services.

| [INDEX] | [PART]                | [CONTENT]                                                        |
| :-----: | :-------------------- | :--------------------------------------------------------------- |
|  [01]   | Schema                | SQL files as they are on disk when the test asks                 |
|  [02]   | Extensions, settings  | From the generated file. Run `zirbana generate` after a change   |
|  [03]   | Server settings       | Defaults, without `postgres` of `local(...)`                     |
|  [04]   | Logins                | New app and reader logins, with the privileges they have in `up` |
|  [05]   | Rows, queues, streams | None. Seeds and release tasks do not run                         |

Schema folders are looked up from the nearest folder above the tests where `zirbana generate` or `up` ran.

In each test process, the first fixture starts a server with its connection pooler and builds a template from the schema. Each further fixture copies the template. Runners with worker processes have one server for each worker. Requests with `pg_cron` or `pg_net` always get a server of their own, as these extensions serve one database of a server.

Ask for a server of its own (`instance: 'own'`) in tests that count connections or change logins. Both kinds hold data in memory with `fsync` off and are deleted when they stop. A fixture cannot test a restart or recovery after a crash.

Leaving the scope drops the database, also after a failed test or with a connection open. When a test process is killed, its servers go 10 seconds later.

## [06]-[DOCKER]

Local environments run on this computer. If `DOCKER_HOST` or the Docker context names an engine over `tcp://` or `ssh://`, the engine of this computer is used in its place.

- Linux uses the selected socket, then rootless Docker, then `/var/run/docker.sock`. If none answers, Zirbana installs or starts Docker with `sudo`
- Macs use the selected socket, then Docker Desktop. If neither exists, Zirbana creates a Linux virtual machine in `~/.zirbana/lima`
- Once that virtual machine exists, it is used before Docker Desktop. Its ports are forwarded to the Mac
- It needs macOS 13, or 15.5 on an Intel Mac
- It starts on first use and keeps running. `local({ docker: { start: 'login' } })` starts it at sign-in
- Set its size with `cpus` and `memory` in the same place. A change restarts it and stops the containers in it, which `plan` names first
- Sizes that Lima refuses change nothing, and the machine keeps running
- Commands can fail while it starts or stops. Repeat them

If the virtual machine hangs, end it as a power loss would. Its disk stays, and the next command starts it again:

```sh
LIMA_HOME=~/.zirbana/lima ~/.zirbana/tools/lima/bin/limactl stop --force zirbana
```

One background process for each user and engine version removes ended sessions and writes to `~/.zirbana/logs/session.log`. If it is killed, a container called the reaper removes them at once, and each `up` ends with a failure. The reaper holds the Docker socket as root, has no network and removes only objects with a session label of this user. Set `ZIRBANA_REAPER=false` before the first session to run without it. Objects of a killed process then stay until the next session or `zirbana prune`. [Leases](../../crates/hosts/leases/README.md) is the library behind it.

## [07]-[NOT_BUILT]

- Copy of data into a new checkout: create new passwords and ports, and leave out unsent messages, which both checkouts would deliver
- Reload of edited files: restart only the processes that read the file, and build an image only when a dependency changes
- Mail, SMS and payments: deliver to a local capture unless the definition names a supplier here, so that no test reaches a customer
- Fixtures of other services: share one server and isolate each test in it, by bucket and key or by prefix and login
