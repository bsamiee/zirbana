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
|  [03]   | `files`                  | [App files](#012-files)            | Replace files by path             |
|  [04]   | `port`                   | 8787 for a file server             | Listening port and default `PORT` |
|  [05]   | `memory`, `cpus`, `gpus` | No request                         | Capacity per replica              |
|  [06]   | `keep.ready`             | [Image or port](#02-readiness)     | Startup probe and deadline        |
|  [07]   | `keep.reload`            | Signal `HUP`                       | [Reload of files](#012-files)     |
|  [08]   | `keep.stop`              | Image signal or `TERM`, 10 seconds | Shutdown signal and grace         |
|  [09]   | `run`                    | `continuous`                       | When the process runs             |
|  [10]   | `timeout`                | No limit                           | Deadline for one task             |

Only continuous app processes take replicas. `place` selects one copy by default, a count or `replicas: 'each'` for one on every eligible machine. It can override resources for a process in one environment. `cpus` accepts up to 3 decimal places from 0.01. Tasks accept neither a port nor a readiness probe. File servers supply their own program and run continuously.

First copies on each machine publish an explicit app port at `127.0.0.1:<port>` unless routed or in a preview. Other copies and routed processes get assigned loopback ports. Use [ingress](routes.md) for outside callers. A standalone container's `port` serves readiness and routing without publishing a loopback port.

### [01.1]-[VOLUMES]

Use `mounts` to map absolute container paths to [declared volumes](machines.md#051-volumes). An explicit mount at an image `VOLUME` path supplies that storage. Named environments keep other image volumes per continuous app replica. Stable continuous containers also keep theirs. Use explicit mounts for files a task needs on its next run.

State records each retained volume's owner, machine and native identity. Removing a workload or replica retains its image volumes. Restoring the declaration on the same machine reopens them, including after a rename declared through `aliases`. A conflicting volume at the destination blocks the rename. A workload declared later at the former name starts empty.

Plans list unused image volumes and refuse to move their owner to another machine or start it over missing storage. To accept an empty replacement, apply once without that workload or replica, then declare it again. Use `destroy --delete` with a process, replica or container address for [unused data](machines.md#051-volumes). Locally, `up` and `apply` warn about a missing container volume and can start empty at once.

For a temporary container, `lifetime: expiring('2h', { renew: true })` extends its deadline when cleanup detects new incoming TCP connections from outside its network. Omit `renew` for a fixed deadline. Renaming a running container keeps the remaining time when the duration and renewal policy stay the same. Cleanup records the expired lifetime and removes the container and its temporary image volumes. Applying that same lifetime leaves it expired. Volumes retained before adding a deadline stay.

### [01.2]-[FILES]

`files` on an app, a process, a container or a daemon maps an absolute path to the same values `env` takes. The files are in place before the program starts.

```ts
import { app, daemon, join, node, secret } from 'zirbana';

const api = app('api', node('./api'), {
    files: {
        '/etc/api/log.conf': 'level = info\n',
        '/etc/api/signing.key': secret('API_SIGNING_KEY'),
        '/etc/api/queue.conf': { content: join`token = ${secret('QUEUE_TOKEN')}`, owner: 'node', mode: '0440' },
    },
});

const broker = daemon('broker', {
    command: ['mosquitto', '-c', '/etc/shop/mosquitto.conf'],
    user: 'mosquitto',
    files: {
        '/etc/shop/mosquitto.conf': 'listener 8883\ncertfile /etc/shop/tls.pem\nkeyfile /etc/shop/tls.key\n',
        '/etc/shop/tls.pem': { content: secret('MQTT_CERTIFICATE'), change: 'reload' },
        '/etc/shop/tls.key': { content: secret('MQTT_KEY'), change: 'reload' },
    },
});
```

- Files belong to the user the program runs as. `owner` states another user, with or without a group, as in `node:tls`. The image or the host has to know a name, and takes any number
- Contents with a private part get mode `0600`, all others `0644`. `mode` states another one
- `change` says what the program needs when these contents change while it runs: `restart` by default, `reload`, or `none` when it watches the file
- For a container, a restart is a replacement, as after a changed variable. Another path, owner or mode always needs one. For a daemon, `change` covers those too
- `keep.reload` says how it reloads: `{ signal: 'HUP' }` by default, or `{ command: ['nginx', '-s', 'reload'] }`
- Daemons with systemd's reload protocol take `keep.reload: 'notify'`, which needs `keep.ready: 'notify'` too
- All files change before one reload. When it or the readiness probe after it fails, the former contents return
- When the program of a container does not handle the signal, none of its files change
- Nothing answers a signal, so only a command and `'notify'` report a file that the program refuses
- Release, scheduled and on-demand tasks get the same files. A scheduled daemon reads them at each run, so its files take no `change`
- No file can lie inside or above a mount of its workload
- File servers run no program that could read a file, so definitions refuse one there
- `exec` runs its command on your computer, where none of these files exist. It leaves out what a file alone needs

Files of a daemon stand on its host. Daemons can share a path when contents, mode and owner agree, and the file leaves with the last of them. Daemons of different users have to state the `owner` of such a file. Plans name the other readers of a file that changes. The engine refuses a path with a file it did not write. In user scope, `~/` is the home folder, and files belong to that user.

Servers whose certificate comes from a private authority bring one more file to each program that connects to them. The field `authority` of the connection holds its path. It has mode `0644` and belongs to `root`, or to the user of a daemon in user scope, so daemons of different users share it. Another certificate restarts the program. Plans refuse a declared file at such a path.

| [INDEX] | [PROGRAM]              | [CERTIFICATE_AUTHORITY]                   |
| :-----: | :--------------------- | :---------------------------------------- |
|  [01]   | App or container       | `/etc/ssl/<instance>.pem`                 |
|  [02]   | Daemon in system scope | `/etc/ssl/<project>.<instance>.pem`       |
|  [03]   | Daemon in user scope   | `~/.zirbana/ssl/<project>.<instance>.pem` |

`apply` and the [controller](releases.md#041-controllers) deliver a renewed secret to every file that holds it.

Plans name the source of each file and which of them changed. Its contents stay out of plans, reports, images and build inputs.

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

Startup has a 60-second deadline by default. Change it with `keep.ready.within`. During that interval after a restart, the engine requires fresh evidence of readiness. It recognizes a restart from Docker's restart count or a previous finish time, even after an explicit restart with a count of zero. Docker can repeat a command health check after startup. A failed check alone leaves the program running.

### [02.1]-[LIVENESS]

Machines with routed workloads run a liveness daemon. After the startup grace, it sends HTTP requests directly to the container's serving port every five seconds. It sets `Host` to each route's hostname. If HTTP readiness uses that port, the daemon requests the readiness path. Otherwise it requests the route prefix or `/`.

Each request has 2 seconds to finish, including up to 1 second to connect. Probes accept 2xx and 3xx without following redirects. Probes of the route prefix or `/` without an HTTP readiness path also accept 4xx except 408 and 429.

Timeouts count while waiting for headers on an established connection or reading the body of an accepted response. A rejected status breaks the streak immediately, even if the body stalls. Connection failures and timeouts while connecting also break the streak. After 3 consecutive timeouts for the same hostname and path, the daemon requests a restart if the same container still runs with the same start time.

Ingress hosts and machines with disk-backed volumes also run the daemon. It retries startup after Docker reports a network setup failure for a routed or ingress container, or a managed mount failure for a container with automatic restart. [Traefik](routes.md#04-new_versions) decides separately which backends receive requests.

## [03]-[HANDOVER]

After release and seed tasks finish, the engine starts new copies. Each overlapping pair needs memory and database connections for both versions. Both can take jobs and must work with the same data and callers. A process can call a peer on its own machine by name, and that name can reach a ready replacement before public routes switch.

When both copies can run together, the engine starts the replacement with automatic restart disabled. It waits for readiness and repeats the probe after attaching any deferred network names. It then enables automatic restart and confirms the replacement is still running. An earlier exit fails the update and leaves the predecessor in place. Without overlap, a restarting copy can still pass within the startup deadline.

1. Wait for readiness, then confirm that the proxy can connect to every backend it will serve
2. Record the prior routing configuration, install the new routes and wait for Traefik to load them
3. Wait for proxy connections to old backends, then for connections on each old copy's listening ports
4. Send the old copies their stop signal. Docker can force them to exit after the shutdown grace
5. Retain stopped app containers for [rollback](releases.md#05-rollback) and remove superseded standalone containers

Proxy draining uses the longest `keep.stop.within` among the targets of the release that leaves. The same holds when an app, a preview or the environment is removed. Each old container gets its own drain interval and another shutdown interval. At the default of ten seconds each, a connection can see up to twenty seconds before the stop signal and ten more before forced exit. Waits end early when connections close. Handle the signal in the container's main program so a worker can finish its current job.

Replacements that need the same fixed port, GPU or writable volume stop their predecessors first, without waiting for connections to finish. Plans estimate interruption from observed ports, devices and storage. Docker can update CPU or memory limits in place. Removing a limit replaces the container.

For a routed standalone container, a replacement that needs the same writable volume interrupts service by default. The plan reports `interruption: service`. Set `keepRunning: true` on the container to refuse a replacement that cannot start beside the running copy. This applies while the route is declared or still published. The setting cannot prevent an outage of the proxy or machine.

On failure, the same run restores previous routes and containers, including copies it stopped first. What it cannot restore, for example because Docker did not answer, the next `apply` or `state repair` restores before anything else changes there. Schema changes and completed tasks stay. Independent apps can finish their releases. On a first release, ready copies can remain for the next `apply`.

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

Restore access to an unreachable machine before repeating a task with an unknown outcome. If the machine is gone, recover it or take it out of the definition, then [settle the request of the task](../../cli/README.md#043-order_without_answer) with `--absent`. Settle an outstanding failure before turning the task into a continuous process.

### [04.1]-[SCHEDULED_AND_REQUESTED_RUNS]

Use `run.schedule` on an app process or `schedule` on a daemon. Calendars take five cron fields and default to UTC. The [example](#01-declarations) schedules `settle` for 02:00 in Vienna. The engine considers times after registration and remembers the last time it processed. Changing the cron expression starts a new calendar.

1. `missed` defaults to `newest`. It selects the latest due time. Use `all` for every due time or `skip` for the current minute alone
2. `overlap` defaults to `skip` when a run is queued or active. `queue` waits in time order and `allow` permits concurrent runs

With `missed: 'all'`, the scheduler processes up to 128 due times per pass, oldest first. Later passes continue where it stopped. To run every missed time in order, combine `missed: 'all'` and `overlap: 'queue'`.

During catch-up, `overlap: 'skip'` also skips times that fell within a previous run on the same calendar. Changing the overlap policy keeps these intervals. Changing the cron expression clears them. Each interval starts at the scheduled time or the time of an extra request and excludes the recorded exit time.

Each invocation gets a fresh container or service unit with its recorded configuration. Containers use pinned images. Host-supplied programs can change at their installed paths.

When a scheduled daemon uses an uploaded binary, the engine records its path and digest as it queues the work. Each invocation gets a hard link where possible or a copy. While the run is queued, the engine can restore a missing file from the original path. It compares the invocation's file with the recorded digest again just before asking the supervisor to start it. If the file is missing or its digest differs, the engine withholds the start request and records `unknown` once it observes the missing result.

Set `run: 'manual'` on an app process or standalone container to register a command without starting it. Omit the port, readiness probe and any expiry policy. An app registration becomes active with its release. Use these commands to start the example export and read its history.

```sh
zirbana workload run app:api/process:export production --id <uuid>
zirbana workload runs app:api/process:export production --limit 20
```

`workload run` also accepts a scheduled app process for an extra run under its overlap policy. The engine records the request before dispatch. With an enrolled controller or an active local workload service, the caller tries to dispatch the work and returns the latest receipt. Otherwise it waits for the outcome when possible. Losing contact can leave the caller with an earlier receipt.

Choose a UUID once for each intended invocation. After an error or lost reply, repeat the command with the same `--id`, workload and environment to follow the request or retrieve its outcome. Omitting `--id` generates a new UUID and can repeat earlier effects. If you lost the ID, inspect `workload runs` first.

[Controllers](releases.md#041-controllers) advance named workloads in the background after a whole-environment release. Locally, `up` advances app schedules during its session. A user service handles scheduled daemons and requested standalone containers. Without an active caller or background service, queued work, result collection and cleanup can stall.

While a command runs, the engine only reads its state on the machine. It claims the app when there is something to record, so a long job leaves the app free for an `apply`. A workload that is slow to start, or whose machine does not answer, holds up no other schedule.

### [04.2]-[INVOCATION_RESULTS]

Receipts give the workload, UUID, request time and status. Scheduled runs include the due time and named environments include the machine. Pending runs show `queued`, `starting` while awaiting confirmation or `running`.

For manual, extra and scheduled container runs, the engine records the container ID before launching a worker on the host. One worker at a time holds the lock for that attempt. It attaches to stdout and stderr, subscribes to exit notifications and records its decision to start before sending Docker the request. It can kill an overdue container and save the result with the container ID on the host even after the caller disconnects.

After an interruption, the engine first looks for a saved result for that container ID. Otherwise a replacement worker can start a prepared command, follow a running container or read its exit status and retained logs. It never repeats a recorded start. If Docker still shows an unstarted container without a start error after that decision, the worker tries to remove it without force. Without evidence of the outcome, the receipt shows `unknown`.

Workers count runtime from Docker's recorded start time across worker restarts. When Docker reports both timestamps, a command that finished before `timeout` counts as on time even if the exit notification arrived late. If Docker confirms a forced stop at the deadline, the worker always records a timeout.

For scheduled daemons, systemd enforces the runtime limit. On macOS, launchd starts a supervisor that sends `SIGKILL` to the child at expiry and exits by `SIGALRM`. The engine treats that signal as a timeout. It also asks an overdue daemon to stop when it observes one.

`exited` receipts report the end time, timeout status and available exit code or signal. Docker can report why it refused to start a container without giving an exit code. Capture keeps up to 32 KiB at each end of the combined output and marks omitted bytes. For daemons it reads the last 1,000 log lines.

Once the worker knows the container exited, it waits up to 60 seconds for remaining output and the final inspection in parallel. Reading retained logs after an interruption or failed capture gets a separate 60 seconds, including the response body. If output remains unavailable, the receipt keeps the exit result and explains the read failure in `reason`. Time spent collecting output does not count toward `timeout`.

[Data recovery](backup-and-movement.md#05-recovery) can stop active writers, skip queued work and refuse new requests while their data is unavailable. Recovery and removal can withdraw a prepared container command before the worker records its decision to start. `skipped` receipts distinguish missed times, overlaps, recovery and removed registrations. Missing machine records or lost exit status can leave the outcome `unknown`.

Before removing finished containers, units and temporary files, the engine records the outcome in the journal. Later passes retry pending cleanup. Repeating a request with its `--id` can retry cleanup without running the command again.

`workload runs` reads history without dispatching work, updating the journal or retrying cleanup. For a pending container it can show the host's saved result before the journal records it. If the host is unreachable or the saved result does not match the container ID, it shows the journal entry. Canceling the request or reaching its deadline interrupts the history read.

Each workload keeps all active runs and the 128 newest finished receipts by scheduled or request time, including skips. It also keeps the last 128 `exited` or `unknown` outcomes the journal recorded. Later skips cannot displace those results. Higher UUIDs take precedence for equal times or outcomes in the same journal write.

History remains available after workload removal. It lists each retained run once, newest first by scheduled or request time, then UUID. Increase `--limit` from its default of ten to see recent results for older runs. The limit must be positive.

Scheduled receipts outside both groups expire. Older manual and extra requests leave the list, but repeating their `--id` still returns the outcome without output.

## [05]-[HOST_SUPERVISORS]

`daemon` runs one `command` on one host. Name an installed program or give `binary` a project file to upload under the command's name. Named Linux environments default to system scope and `root` unless `user` selects another login. On your computer a daemon defaults to your user and starts at login. User scope on Linux depends on a systemd user session. Without a reachable user manager locally, the engine can install files and report that it could not start them.

- `launchd` refuses `keep.ready: 'notify'`, `keep.reload: 'notify'`, finite `keep.attempts`, other daemons in `after` and stop signals other than `TERM`
- `launchd` refuses `limits.memory` and `limits.cpus` in either scope and `limits.files` in system scope
- `launchd` refuses `files` and `cwd` below `~/Desktop`, `~/Documents` and `~/Downloads`
- `systemd` uses the journal and refuses `logs`

Updates stop the previous daemon first, unless all that changed are files whose `change` is `reload` or `none`. If startup fails, the engine tries to restore its previous unit, program and files. During apply, a failure can block daemons that name it in `after`. At boot, systemd gets `After` and `Wants` for those units. Apps do not wait for daemon readiness. HTTP readiness uses `localhost` with an explicit port, as in `:7000/health`.

Plans name files that override the engine's units and leave those daemons to their owners. Use `daemon restart` after updating a host-supplied program. Removing a daemon removes its unit, its uploaded program and its declared [files](#012-files), and keeps files it wrote.

`workloads` is reserved locally and in named environments. Named environments also reserve `backup`, `backup-prune`, `backup-sanitized`, `outbox-relay`, `liveness`, `collector` and `monitor` for host duties.

## [06]-[RESTARTS_AND_REBOOTS]

Docker restarts continuous processes and containers after exits under `unless-stopped`. It starts them after a reboot if they were running. Tasks stay ended. Apps must retry service connections or exit because Docker can start them before their dependencies.

Continuous daemons restart after failure by default. systemd backs off from one second to 32 seconds. launchd throttles starts to one every ten seconds. `keep.restart: 'always'` includes successful exits. A finite `keep.attempts` limits starts under systemd without a reset interval. System daemons normally start at boot and user daemons at login. Set `keep.start: 'manual'` for manual start. Scheduled daemons omit readiness and run once per invocation.

## [07]-[NOT_BUILT]

- Declare independent liveness for processes that can serve through dependency failures or workers that need probes without HTTP routes
- Drain a routed copy before stopping it for exclusive storage so callers can finish requests before the interruption
- Kubernetes and hosted compute use the same declarations only where each setting has a corresponding capability
- Isolate untrusted code in a fresh sandbox without host credentials or Docker access, so one request cannot affect another
