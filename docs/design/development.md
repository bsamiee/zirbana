# [DEVELOPMENT]

Local development uses deployment's app graph and native service interfaces. Durable local apply, development sessions, fixtures and timed sandboxes have distinct lifetimes.

[CLI usage](../../cli/README.md), and the fixtures of [TypeScript](../../sdks/typescript/zirbana/README.md), [Python](../../sdks/python/zirbana/README.md) and [.NET](../../sdks/dotnet/Zirbana.Engine/README.md) cover available operations. Selecting apps for a session, source synchronization, checkout cloning, timed sandboxes and fixtures for other services are [planned](../ROADMAP.md).

## [01]-[LOCAL_ENVIRONMENT]

`zirbana up` starts all apps and their dependencies. Pass `local(...)` to `backend(...)` for local instances, containers, daemons, Docker settings and PostgreSQL defaults. The engine reserves the name `local`. Omit `local(...)` to use pinned local services. An agent starts the same session with the `up` tool of `zirbana mcp`, which holds it until the server ends.

Local deployments reuse a digest-pinned image when the selected Docker daemon holds it for its platform. References with only a tag and digests missing on that platform resolve at the registry.

Future [local development work](../ROADMAP.md) adds selecting individual apps (`zirbana up [app]`), hosted services and captures for mail, SMS, push and payment effects. Captures let developers inspect receipts and redeliver events without contacting customers.

| [INDEX] | [OPERATION] | [LIFETIME]                                          |
| :-----: | :---------- | :-------------------------------------------------- |
|  [01]   | Local apply | Owned services and volumes persist across commands  |
|  [02]   | `up`        | Processes and transient services follow the session |
|  [03]   | `exec`      | One command with the app's environment              |
|  [04]   | Fixture     | Allocation follows a disposable handle              |
|  [05]   | Sandbox     | Planned allocation with an expiry and no project    |

[Changes](../../crates/infrastructure/deployment/README.md#02-local_apply) of a session or local apply proceed together and wait for what they use alone.

Sessions can reuse compatible durable resources while holding their dependencies. Ending a session leaves durable services available. Durable apply can replace conflicting allocations only after their session releases them. Port reservations use the checkout or lease identity and actual listener address family and can recover after restart.

- Host programs receive a forwarded loopback endpoint. Containers receive a reachable name and internal port
- Managed Mac guests forward endpoints to laptop loopback. The guest's Docker address is distinct
- Routes use checkout-specific local names and include the allocated listener port in their output
- Each app receives local connection values and telemetry endpoints. The planned dashboard identifies checkout, session, app, process and release

## [02]-[EDITING_AND_COMMANDS]

Planned source synchronization starts with a development image containing the app's dependencies. A source edit reloads or restarts the processes that read it. A dependency or build input change produces a new image. A failed rebuild preserves the prior runnable process where possible and prints the build result. Changes to the definition use the same resolution and dependency relationships as apply.

`zirbana exec app:<name> -- <command>` runs on the laptop in the app's folder, with the settings, the connection values and the `PORT` its process gets, and holds missing dependencies for the command's lifetime. Stdout and stderr retain their separate streams. The exit status comes from the command, and completion closes its session even when descendants keep a descriptor open.

## [03]-[CHECKOUTS]

Each checkout has independent ports, containers, service names, volumes and credentials. A checkout can seed compatible services from the primary local checkout. Use a consistent snapshot or reflink where the filesystem and service support it. Copy durable application data and regenerate credentials and listener state. Active leases and queued external effects belong to the source checkout.

- Ending a session releases transient workloads. Explicitly durable services and volumes remain available
- Use the service move contract for local supplier changes or explicitly request a separate empty service
- Use the checkout's recorded Docker daemon for apply, development sessions and removal. Set `DOCKER_HOST` if its socket changes
- Retire checkout workloads and list retained volumes on removal. Prune keeps records when volume listings are incomplete
- Recover a moved checkout's local ownership by moving its recorded identity

## [04]-[FIXTURES]

One fixture call yields the app's generated interface and releases its allocation at scope exit. Each fixture gets isolation appropriate to its contract. A shared server lowers startup cost. A dedicated server gives fault and restart tests control over the whole service. Both use the pinned implementation and schema selected for the fixture.

| [INDEX] | [RESOURCE]     | [ISOLATED_ALLOCATION]                              |
| :-----: | :------------- | :------------------------------------------------- |
|  [01]   | PostgreSQL     | Database from schema template with fresh roles     |
|  [02]   | Object storage | Bucket and scoped access identity                  |
|  [03]   | Cache          | Key and channel prefix with a scoped login         |
|  [04]   | Queue, stream  | Store or database with independent work state      |
|  [05]   | Identity       | Directory client or authorization store            |
|  [06]   | Communications | Captured events and independently replayable sends |

Templates key by service version and effective schema, extensions and settings. Copying a PostgreSQL database also applies settings and grants outside its template contents. Tests receive runtime roles. A fixture can use the hosted service when the definition explicitly supplies one. Durability changes are an explicit fixture choice because they affect observed behavior.

## [05]-[LEASING_AND_HOSTS]

Local lease processes track holders by connection and allocations by handle. Exit or disconnection releases that holder's references. Transient cleanup begins after the last release. Allocations that finish after cancellation return to their owner for release. Retain identity for failed releases. Delete transient allocations only after observing release or expiry.

One lease process serves each home and engine version. It removes a session's containers, networks and session volumes 10 seconds after the last holder leaves, however that holder ended. Before it removes them it records which tasks had finished, so the next `up` does not run those again. A starting lease process first removes what earlier sessions left, those of other engine versions included.

Each lease process starts one reaper container, which removes the same objects once Docker closes the connection to its lease process. A killed process closes it at once. A laptop that sleeps with its own engine or guest keeps it, so its sessions continue after it wakes. An engine on another machine keeps it until the network connection expires. Sessions do not wait for the reaper to start.

Each reaper holds the Docker socket as root, has no network, and stops and removes only objects labeled with its home, its engine version and a session. Sessions end with their lease process and with its reaper, a session that is still starting included. Volumes that `up` keeps, applied services and expiring containers carry no session label.

Set `ZIRBANA_REAPER=false` to run without the reaper. When Docker cannot run it, the lease process logs the cause and continues. Without a reaper, a killed lease process leaves its objects until the next session of that home or `zirbana prune`.

Each reaper mounts the socket its lease process uses, and `/var/run/docker.sock` where the engine has no such socket. It starts once the engine behind the mounted socket lists the reaper itself. This covers Docker Engine, rootless Docker, Docker Desktop and the managed guest. Local environments run on this computer. When `DOCKER_HOST` or the Docker context names an engine on another machine over `tcp://` or `ssh://`, they use this computer's own engine, or the managed guest on macOS.

Helper containers of readiness probes, file changes, connection counts, dependency readings and PostgreSQL programs end when the command that started them does, also when it is killed. A command killed while Docker creates a helper leaves a container that never ran, which the next cleanup removes.

Linux uses Docker Engine through a configured or local socket. macOS uses the selected Docker Engine or an engine-managed Lima guest. A managed guest owns its socket, ports and storage, and keeps existing user-managed guests separate. Changes to its CPU, memory, engine version or scripts report workloads that stop for a restart. Readiness on a Mac includes reachability through the guest's forwarded endpoint.
