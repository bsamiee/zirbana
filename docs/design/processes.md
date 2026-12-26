# [PROCESSES]

App processes share a Docker image and release. A standalone `container` runs an existing image independently of an app. A `daemon` runs a host program under systemd or launchd.

## [01]-[DECLARATIONS]

```ts
import { app, backend, environment, machine, node, place, postgres, ssh } from 'zirbana';

const api = app('api', node('./api'), {
    resources: { db: postgres() },
    processes: {
        web: { entry: ['node', 'server.ts'], port: 8080, keep: { ready: { http: '/health' }, stop: { within: '30s' } } },
        receipts: { entry: ['node', 'receipts.ts'], keep: { stop: { within: '2m' } } },
        reindex: { entry: ['node', 'reindex.ts'], run: 'release' },
        examples: { entry: ['node', 'examples.ts'], run: { seed: 'db' } },
        settle: { entry: ['node', 'settle.ts'], run: { schedule: { cron: '0 2 * * * [Europe/Vienna]' } } },
        export: { entry: ['node', 'export.ts'], run: 'manual', timeout: '10m' },
    },
});

const host = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }));

export default backend('shop', api, environment('production', host, place(api.processes.web, { replicas: 2 })));
```

Omitting `processes` gives an app one continuous process named `web`. An explicit process `entry` replaces the image entry point. A standalone container's `command` replaces the default arguments and keeps the image entry point.

| [INDEX] | [PROCESS_FIELD]          | [DEFAULT]                          | [EFFECT]                          |
| :-----: | :----------------------- | :--------------------------------- | :-------------------------------- |
|  [01]   | `entry`                  | Source or image command            | Program and arguments             |
|  [02]   | `env`                    | App environment                    | Replace values by variable name   |
|  [03]   | `port`                   | 8787 for `files`                   | Listening port and default `PORT` |
|  [04]   | `memory`, `cpus`, `gpus` | No request                         | Capacity per replica              |
|  [05]   | `keep.ready`             | [Image or port](#02-readiness)     | Startup probe and deadline        |
|  [06]   | `keep.stop`              | Image signal or `TERM`, 10 seconds | Shutdown signal and grace         |
|  [07]   | `run`                    | `continuous`                       | When the process runs             |
|  [08]   | `timeout`                | No limit                           | Deadline for one task             |

Only continuous app processes take replicas. `place` selects one copy by default, a count or `replicas: 'each'` for one on every eligible machine. It can override resources for a process in one environment. `cpus` accepts up to 3 decimal places from 0.01. Tasks accept neither a port nor a readiness probe. File servers supply their own program and run continuously.

First copies on each machine publish an explicit app port at `127.0.0.1:<port>` unless routed or in a preview. Other copies and routed processes get assigned loopback ports. Use [ingress](routes.md) for outside callers. A standalone container's `port` serves readiness and routing without publishing a loopback port.

### [01.1]-[VOLUMES]

Use `mounts` to map absolute container paths to [declared volumes](machines.md#051-volumes). An explicit mount at an image `VOLUME` path supplies that storage. Named environments keep other image volumes per continuous app replica. Stable continuous containers also keep theirs. Use explicit mounts for files a task needs on its next run.

State records each retained volume's owner, machine and native identity. Removing a workload or replica retains its image volumes. Restoring the declaration on the same machine reopens them, including after a rename declared through `aliases`. A conflicting volume at the destination blocks the rename. A workload declared later at the former name starts empty.

Plans list unused image volumes and refuse to move their owner to another machine or start it over missing storage. To accept an empty replacement, apply once without that workload or replica, then declare it again. Use `destroy --delete` with a process, replica or container address for [unused data](machines.md#051-volumes). Locally, `up` and `apply` warn about a missing container volume and can start empty at once.

For a temporary container, `lifetime: expiring('2h', { renew: true })` extends its deadline on new outside connections. Omit `renew` for a fixed deadline. Renaming a running container keeps the remaining time. Expiry removes its temporary image volumes and records the expired lifetime. Applying that same lifetime leaves it expired. Volumes retained before adding a deadline stay.

## [02]-[READINESS]

`keep.ready` selects one probe and overrides the image check. Otherwise the engine uses rows 4 through 6 in order.

| [INDEX] | [PROBE]                    | [PASSES]                  |
| :-----: | :------------------------- | :------------------------ |
|  [01]   | `{ http: '/health' }`      | HTTP status below 400     |
|  [02]   | `{ tcp: 8080 }`            | Port accepts a connection |
|  [03]   | `{ exec: ['./ready.sh'] }` | Command exits with zero   |
|  [04]   | Image health check         | Health command succeeds   |
|  [05]   | Declared port              | Port accepts a connection |
|  [06]   | Program without a probe    | Container is running      |

HTTP probes default to the workload port. Use `:9100/health` to probe another port. Listen on all container interfaces. A loopback listener cannot answer a network probe, and attaching network names during replacement can change the container's address.

Startup has a 60-second deadline by default. Change it with `keep.ready.within`. A copy starting beside its predecessor has restart disabled until it passes readiness, so its first exit can fail the update. Elsewhere, a restarting container can still pass within that deadline. Docker can repeat a command health check after startup. A failed check alone leaves the program running.

### [02.1]-[LIVENESS]

Machines with routed workloads run a liveness daemon. After the startup grace, it sends HTTP requests directly to the container's serving port every five seconds. It sets `Host` to each route's hostname. If HTTP readiness uses that port, the daemon requests the readiness path. Otherwise it requests the route prefix or `/`.

Each request has a 2-second deadline. The daemon restarts a still-running container after 3 consecutive post-connect timeouts for the same hostname and path if its start time remains the same. A refused connection, a connection timeout or an HTTP error status breaks the streak.

Ingress hosts and machines with disk-backed volumes also run the daemon. It retries startup after Docker reports a network setup failure for a routed or ingress container, or a managed mount failure for a container with automatic restart. [Traefik](routes.md#04-new_versions) decides separately which backends receive requests.

## [03]-[HANDOVER]

After release and seed tasks finish, the engine starts new copies. Each overlapping pair needs memory and database connections for both versions. Both can take jobs and must work with the same data and callers. A process can call a peer on its own machine by name, and that name can reach a ready replacement before public routes switch.

1. Wait for readiness, then confirm that the proxy can connect to every backend it will serve
2. Record the prior routing configuration, install the new routes and wait for Traefik to load them
3. Wait for proxy connections to old backends, then for connections on each old copy's listening ports
4. Send the old copies their stop signal. Docker can force them to exit after the shutdown grace
5. Retain stopped app containers for [rollback](releases.md#05-rollback) and remove superseded standalone containers

Proxy draining uses the longest `keep.stop.within` among its targets. Each old container gets its own drain interval and another shutdown interval. At the default of ten seconds each, a connection can see up to twenty seconds before the stop signal and ten more before forced exit. Waits end early when connections close. Handle the signal in the container's main program so a worker can finish its current job.

Replacements that need the same fixed port, GPU or writable volume stop their predecessors first, without waiting for connections to finish. Plans estimate interruption from observed ports, devices and storage. Docker can update CPU or memory limits in place. Removing a limit replaces the container.

For a routed standalone container, a replacement that needs the same writable volume interrupts service by default. The plan reports `interruption: service`. Set `keepRunning: true` on the container to refuse a replacement that cannot start beside the running copy. This applies while the route is declared or still published. The setting cannot prevent an outage of the proxy or machine.

On failure, the engine tries to restore previous routes and containers, including copies it stopped first. Unreachable hosts can delay recovery until another `apply`. Schema changes and completed tasks stay. Independent apps can finish their releases. On a first release, ready copies can remain for the next `apply`.

## [04]-[TASKS]

After applying the [schema](postgresql.md#03-declarative_schema), the engine runs release and seed tasks in the new image while earlier copies can still serve. Tasks of one app run one at a time in process name order. Design them to tolerate repetition.

`run: 'release'` runs once for new app contents. A changed image, schema, route, placement, setting or app secret can trigger it. It also repeats when an attached database, bucket or key-value store changes identity. Returning to the last successful contents after a failed release can reuse the earlier success. [Local sessions](development.md) retry failed tasks and track each release task's own inputs.

`run: { seed: 'db' }` runs when the engine creates or recreates that database. An existing database, including one under `existing` or `adopt`, gets no seed when you add the declaration. A failed seed holds later releases even after you correct its command. Repeat it explicitly or remove its declaration to load the rows yourself.

Task records include the container and machine before startup. The engine kills a task that exceeds its `timeout` while waiting for it. Interrupting `apply` can leave it running. A later `apply` looks on the original machine even after a move and counts time since startup against the deadline.

| [INDEX] | [ATTEMPT]         | [NEXT_APPLY]                                                              |
| :-----: | :---------------- | :------------------------------------------------------------------------ |
|  [01]   | Running           | Wait for its exit before starting a newer release task                    |
|  [02]   | Succeeded         | Reuse the result for matching inputs                                      |
|  [03]   | Failed            | Report the failure again unless a newer release runs its own release task |
|  [04]   | Container missing | Stop because earlier effects are unknown                                  |

Success removes the task container. Failure leaves it for inspection. `zirbana repeat app:api/process:reindex production` shows the machine, attempt and up to 100 output lines when available. Add `--apply` to run the task from the beginning with the current definition and release the app. Earlier effects remain. `--out` saves the repetition for `apply --plan` without the output. A later attempt or release of that task invalidates the plan. Only failed or lost attempts qualify.

Restore access to an unreachable machine before repeating a task with an unknown outcome. If the machine is gone and the task can no longer run there, [settle its request](../../cli/README.md#043-order_without_answer) with `--absent`. Settle an outstanding failure before turning the task into a continuous process.

### [04.1]-[SCHEDULED_AND_REQUESTED_RUNS]

Use `run.schedule` on an app process or `schedule` on a daemon. Calendars take five cron fields and default to UTC. The [example](#01-declarations) schedules `settle` for 02:00 in Vienna. The engine considers times after registration and remembers the last time it processed. Changing the cron expression starts a new calendar.

1. `missed` selects the newest due time by default. `all` considers every missed time and `skip` considers only the current minute
2. `overlap` defaults to `skip` when a run is queued or active. `queue` waits in time order and `allow` permits concurrent runs

To run every missed time in order, combine `missed: 'all'` and `overlap: 'queue'`. Each invocation gets a fresh container or service unit with its recorded configuration. A container uses a pinned image. For a scheduled daemon, the engine links the uploaded binary to the invocation when it queues the work. A host-supplied program can still change at its installed path.

Set `timeout` for one invocation. A worker on the container's machine starts it and can kill it at the deadline even when the caller disconnects. For daemons, systemd enforces a runtime limit. On macOS, launchd starts a supervisor that sends `SIGKILL` to the child at expiry and exits by `SIGALRM`. The engine treats that signal as a timeout. It also asks an overdue invocation to stop when it observes one.

Set `run: 'manual'` on an app process or standalone container to register a command without starting it. Omit the port, readiness probe and any expiry policy. An app registration becomes active with its release. Use these commands to start the example export and read its history.

```sh
zirbana workload run app:api/process:export production --id <uuid>
zirbana workload runs app:api/process:export production --limit 20
```

`workload run` records the invocation before trying to start it. It also accepts a scheduled app process for an extra run subject to its overlap policy. With an enrolled controller or an active local workload service, a new request normally returns a queued receipt. Otherwise the caller waits for the outcome when possible. A failure to follow the run can return its earlier receipt.

Choose a UUID once for each intended invocation. After an error or lost reply, repeat the same command with the same `--id`, workload and environment. The engine resumes following an active request or returns its recorded outcome. Omitting `--id` generates a new UUID and can repeat earlier effects. If you lost the ID, inspect `workload runs` first. History includes active runs and defaults to the ten most recent.

[Controllers](releases.md#041-controllers) advance named workloads in the background after a whole-environment release. Locally, `up` advances app schedules during its session. A user service handles scheduled daemons and requested standalone containers. Without an active caller or background service, queued work, result collection and cleanup can stall.

Each receipt gives the workload, invocation ID, request time, scheduled time when applicable, machine and status. A run can show `queued`, `starting` while awaiting confirmation, `running` and `exited`. Before removing a finished container or unit, the journal records exit code or signal, timeout and bounded output when available.

[Data recovery](backup-and-movement.md#05-recovery) can stop active writers, skip queued work and refuse new requests while their data is unavailable. A `skipped` receipt distinguishes missed times, overlaps, recovery and removed registrations. A missing machine record or lost exit status can leave the outcome `unknown`.

## [05]-[HOST_SUPERVISORS]

`daemon` runs one `command` on one host. Name an installed program or give `binary` a project file to upload under the command's name. Named Linux environments default to system scope and `root` unless `user` selects another login. On your computer a daemon defaults to your user and starts at login. User scope on Linux depends on a systemd user session. Without a reachable user manager locally, the engine can install files and report that it could not start them.

- `launchd` refuses `keep.ready: 'notify'`, finite `keep.attempts`, `after` and stop signals other than `TERM`
- `launchd` refuses `limits.memory` and `limits.cpus` in either scope and `limits.files` in system scope
- `systemd` uses the journal and refuses `logs`

Updates stop the previous daemon first. If startup fails, the engine tries to restore its previous unit and program. During apply, a failure can block daemons that name it in `after`. At boot, systemd gets `After` and `Wants` for those units. Apps do not wait for daemon readiness. HTTP readiness uses `localhost` with an explicit port, as in `:7000/health`.

Plans name files that override the engine's units and leave those daemons to their owners. Use `daemon restart` after updating a host-supplied program. Removing a daemon removes its unit and uploaded program and keeps files it wrote.

`workloads` is reserved locally and in named environments. Named environments also reserve `backup`, `backup-prune`, `outbox-relay`, `liveness`, `collector` and `monitor` for host duties.

## [06]-[RESTARTS_AND_REBOOTS]

Docker restarts continuous processes and containers after exits under `unless-stopped`. It starts them after a reboot if they were running. Tasks stay ended. Apps must retry service connections or exit because Docker can start them before their dependencies.

Continuous daemons restart after failure by default. systemd backs off from one second to 32 seconds. launchd throttles starts to one every ten seconds. `keep.restart: 'always'` includes successful exits. A finite `keep.attempts` limits starts under systemd without a reset interval. System daemons normally start at boot and user daemons at login. Set `keep.start: 'manual'` for manual start. Scheduled daemons omit readiness and run once per invocation.

## [07]-[NOT_BUILT]

- Declare independent liveness for processes that can serve through dependency failures or workers that need probes without HTTP routes
- Drain a routed copy before stopping it for exclusive storage so callers can finish requests before the interruption
- Retain scheduled and requested runs under an explicit history policy so an active schedule cannot grow its journal without bound
- Kubernetes and hosted compute use the same declarations only where each setting has a corresponding capability
- Isolate untrusted code in a fresh sandbox without host credentials or Docker access, so one request cannot affect another
