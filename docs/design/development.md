# [DEVELOPMENT]

Every folder with a definition is a checkout with its own containers, service ports, passwords and data. Its record is in `~/.zirbana/checkouts`. The [CLI](../../cli/README.md#011-this_computer) lists the commands for this computer.

## [01]-[SESSIONS]

Once the services, containers, daemons and apps run, `up` prints the addresses and waits:

```text
part main-app-api-db: 127.0.0.1:49731 for port 5432, 127.0.0.1:49732 for port 6432
app:api/process:web ready at 127.0.0.1:8080 (sha256:…)
```

- Service ports stay the same in later sessions. If another program took one, `up` chooses a new port and prints the move
- Checkouts that declare the same process `port` cannot serve at once
- Containers reach a program on this computer as `host.docker.internal`
- Agents use the `up` tool of `zirbana mcp`. Its session lasts until `down`, the next `up` there or the end of that server
- `up` shows no logs, which `zirbana logs app:api --follow` does. The collector in `telemetry` of the backend gets the signals of processes and tasks

Another `up` in a second terminal shares the containers, which follow the definition that was read last. The session ends with the last `up` or `exec` of the checkout.

### [01.1]-[EDITS]

`up` follows the files it [captures](builds.md#02-capture), the definition and the schema folders. Once you stop writing, it reads the definition again, builds what changed, brings the databases to the declared schema and replaces the processes that differ. It prints only what is new:

```text
app:api/process:web waits for app:api/artifacts
app:api/process:web stays at its earlier version
failed app:api/artifacts: …
```

- When the definition, a build, a schema or a `release` task fails, the old processes serve until an edit succeeds
- Each burst of writes counts once, such as a change of branch. It ends when readings 0.2 seconds apart find the same content
- Ignored files are not followed, except in schema folders. Ignore a file that a program writes all the time, as `up` waits for it to rest
- Settings come from the shell that started `up`. For a new value, start it again there
- Schema changes that lose data need [`structure.allow`](postgresql.md#03-declarative_schema), as in a deployment. No edit deletes data without it
- When the system refuses to watch more folders, `up` warns and goes on. On Linux, raise `fs.inotify.max_user_watches` and start it again

## [02]-[WHAT_STAYS]

| [INDEX] | [EVENT]                                    | [RESULT]                                                             |
| :-----: | :----------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Ctrl+C, a closed terminal or a killed `up` | Containers are stopped 10 seconds later. `up` before that keeps them |
|  [02]   | Sleep                                      | Session continues after waking                                       |
|  [03]   | Restart of Docker                          | `up` ends with a failure. Run it again                               |
|  [04]   | Power loss                                 | Next `up` removes what is left of the old session and starts new     |

Databases, key-value stores and buckets keep their data in Docker volumes. No end of a session deletes them, and the next `up` opens them with the same passwords. Cache entries go with the session, and so do files an app wrote in its container. Services of `apply`, daemons and containers with the default lifetime `stable` keep running. Finished `release` tasks do not run again until [something they use changes](../../crates/infrastructure/deployment/README.md#02-local_apply).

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

To remove a whole checkout, end its sessions, delete the folder and run `zirbana prune` elsewhere. That removes its containers, daemons and images, on the Docker engine it used last, whichever one `DOCKER_HOST` names now. It prints the names of the volumes and leaves them. Delete them with `docker volume rm`, and the next `prune` forgets the checkout. Every `up` prunes as well, so deleting a folder ends its services at the next `up` anywhere.

## [03]-[CHECKOUTS]

Checkouts are told apart by the path of their folder. Clones and Git worktrees start with empty databases. So does a folder you moved or renamed, and `prune` stops what ran for the old path. Move the folder back to get its data again.

Each record names the Docker engine that holds the data, and commands that need Docker refuse another one. If the engine is the same and its volumes are gone, `up` says so and starts empty servers.

After a reset or replacement, Docker has a new ID. The refusal then prints the command that gives up the old engine and binds the checkout to the one in use. It works for a deleted folder too, which `prune` can forget afterwards:

```sh
zirbana rebind 5f3c1a52-8d0e-4b7a-9c55-2f6f0c1f7f0a --folder /home/ada/shop
```

- While the old engine answers with containers or volumes of the checkout, `rebind` refuses and names its socket and these objects
- Stopped engines look like removed ones. Start yours if you want its data, as the `up` after `rebind` draws new passwords, which old volumes refuse
- When the old socket exists and cannot be asked, such as after a timeout or without permission, `rebind` changes nothing

## [04]-[COMMANDS]

```sh
zirbana exec app:api -- pnpm test
```

`exec` runs a program of this computer in the folder of the app, or in the project folder for an app made from an image. The program finds the connections, settings and secrets of the app under the names the app reads, with addresses that work outside the containers.

- `exec` starts the servers the app needs, brings its databases to the declared schema and holds them until the command ends
- When one process of the app serves, the program gets its port as `PORT`, so the server of the app runs under `exec` while no `up` holds that port
- After a `KILL` of `exec`, its program gets `TERM`, and `KILL` 10 seconds later, so that it does not run on with the secrets of the app
- In a terminal, a `KILL` in the instant in which `exec` starts the program leaves it running
- It starts no app. A command that calls another app needs `up` beside it, and a declared `port` on the called process
- `OTEL_EXPORTER_OTLP_` variables come from the definition and not from your shell

## [05]-[FIXTURES]

`fixture` of [TypeScript](../../sdks/typescript/zirbana/README.md#03-test), [Python](../../sdks/python/zirbana/README.md#03-test) and [.NET](../../sdks/dotnet/Zirbana.Engine/README.md#02-test) creates a PostgreSQL database for one scope of a test. It holds what the app declares, with these differences to `up`:

| [INDEX] | [PART]                | [CONTENT]                                                        |
| :-----: | :-------------------- | :--------------------------------------------------------------- |
|  [01]   | Schema                | SQL files as they are on disk when the test asks                 |
|  [02]   | Extensions, settings  | From the generated file. Run `zirbana generate` after a change   |
|  [03]   | Server settings       | Defaults, without `postgres` of `local(...)`                     |
|  [04]   | Logins                | New app and reader logins, with the privileges they have in `up` |
|  [05]   | Rows, queues, streams | None. Seeds and release tasks do not run                         |

Schema folders are looked up from the nearest folder above the tests where `zirbana generate` or `up` ran.

In each test process, the first fixture starts a server with its connection pooler and builds a template from the schema. Each further fixture copies the template. Runners with worker processes have one server for each worker. Requests with `pg_cron` or `pg_net` always get a server of their own, as these extensions serve one database of a server.

Ask for a server of its own (`instance: 'own'`) in tests that count connections or change logins.

Servers of fixtures hold their data in memory with `fsync` off and are deleted when they stop. To test a restart or a crash, lease a server on a volume [from Rust](../../crates/databases/postgres/README.md#05-test_databases).

## [06]-[DOCKER]

Local environments run on this computer. If `DOCKER_HOST` or the Docker context names an engine over `tcp://` or `ssh://`, the engine of this computer is used in its place.

- Linux uses the selected socket, then rootless Docker, then `/var/run/docker.sock`. If none answers, Zirbana installs or starts Docker with `sudo`
- Macs use the selected socket, then Docker Desktop. If neither exists, Zirbana creates a Linux virtual machine in `~/.zirbana/lima`
- This virtual machine needs macOS 13, or 15.5 on an Intel Mac. Once it exists, it is used before Docker Desktop
- It starts on first use and keeps running. `local({ docker: { start: 'login' } })` starts it at sign-in
- Set its size with `cpus` and `memory` in the same place

All checkouts of the Mac share this virtual machine:
- It gets the largest `cpus` and the largest `memory` that any checkout asks for, and starts at sign-in if any asks for that
- Checkouts that state no size ask for the default, up to 4 processors and 4 GiB
- Each one counts from its first command that needs Docker until its folder is gone. The next such command can then shrink the machine
- Another size restarts the machine, which stops the containers of all checkouts and ends their `up`
- `plan` names these containers with their folders, and `up` before it restarts
- When the Mac cannot give the largest size, no checkout can start the machine until the one that asks states less and runs again
- Commands can fail while it starts or stops. Repeat them

If the virtual machine hangs, end it as a power loss would. Its disk stays, and the next command starts it again:

```sh
LIMA_HOME=~/.zirbana/lima ~/.zirbana/tools/lima/bin/limactl stop --force zirbana
```

One background process for each user and engine version removes ended sessions and writes to `~/.zirbana/logs/session.log`. If it is killed, a container called the reaper removes them at once, and each `up` ends with a failure. The reaper holds the Docker socket as root, has no network and removes only objects with a session label of this user. Set `ZIRBANA_REAPER=false` before the first session to run without it. Objects of a killed process then stay until the next session or `zirbana prune`.

## [07]-[NOT_BUILT]

- Copy of data into a new checkout: create new passwords and ports, and leave out unsent messages, which both checkouts would deliver
- Mail, SMS and payments: deliver to a local capture unless the definition names a supplier here, so that no test reaches a customer
- Fixtures of other services: share one server and isolate each test in it, by bucket and key or by prefix and login
