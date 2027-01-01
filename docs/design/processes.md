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

const host = machine('web', ssh('203.0.113.7', { user: 'deploy' }));

export default backend('shop', api, environment('production', host, place(api.processes.web, { replicas: 2 })));
```

Omitting `processes` gives an app one continuous process named `web`. An explicit process `entry` replaces the image entry point. A standalone container's `command` replaces the default arguments and keeps the image entry point.

| [INDEX] | [PROCESS_FIELD]          | [DEFAULT]                          | [EFFECT]                                                           |
| :-----: | :----------------------- | :--------------------------------- | :----------------------------------------------------------------- |
|  [01]   | `entry`                  | Source or image command            | Program and arguments                                              |
|  [02]   | `env`                    | App environment                    | Replace values by variable name                                    |
|  [03]   | `files`                  | [App files](#012-files)            | Replace files by path                                              |
|  [04]   | `port`                   | 8787 for a file server             | Listening port and default `PORT`                                  |
|  [05]   | `api`                    | Address alone for callers          | [Typed calls](definition.md#062-described_processes)               |
|  [06]   | `memory`, `cpus`, `gpus` | No request                         | Capacity per replica                                               |
|  [07]   | `keep.ready`             | [Image or port](#02-readiness)     | Startup probe                                                      |
|  [08]   | `keep.startTimeout`      | One minute                         | Time to become ready after a start                                 |
|  [09]   | `keep.live`              | [Routed copies](#021-liveness)     | Restart of a program that hangs                                    |
|  [10]   | `keep.reload`            | Signal `HUP`                       | [Reload of files](#012-files)                                      |
|  [11]   | `keep.drain`             | `keep.stop.within`                 | Time for open connections of a [leaving copy](#032-leaving_copies) |
|  [12]   | `keep.stop`              | Image signal or `TERM`, 10 seconds | Shutdown signal and grace                                          |
|  [13]   | `run`                    | `continuous`                       | When the process runs                                              |
|  [14]   | `timeout`                | No limit                           | Deadline for one task                                              |

Only continuous app processes take replicas. `place` selects one copy by default, a count or `replicas: 'each'` for one on every eligible machine. It can override resources for a process in one environment. `cpus` accepts up to 3 decimal places from 0.01. Tasks accept neither a port nor a probe. File servers supply their own program and run continuously.

Every process gets its address in `ZIRBANA_PROCESS`. In a named environment, `ZIRBANA_RELEASE` holds the ID of the release that created its container, and `ZIRBANA_REPLICA` the name of the copy. An `env` value under one of these names takes precedence.

First copies on each machine publish an explicit app port at `127.0.0.1:<port>` unless routed or in a preview. Every other copy gets its own host port from 10000 to 32767, at `127.0.0.1` and at the private addresses of its machine. It keeps that port as long as its container stands, also when its app loses its last route: the copy runs on, and the next release that replaces it publishes the app port. The [firewall](networks.md#021-host_firewall) of the machine admits declared callers alone. Use [ingress](routes.md) for outside callers. A standalone container's `port` serves readiness and routing without publishing a loopback port.

### [01.1]-[VOLUMES]

Use `mounts` to map absolute container paths to [declared volumes](machines.md#051-volumes). An explicit mount at an image `VOLUME` path supplies that storage. Named environments keep other image volumes per continuous app replica. Stable continuous containers also keep theirs. Use explicit mounts for files a task needs on its next run.

State records each retained volume's owner, machine and native identity. Removing a workload or replica retains its image volumes. Restoring the declaration on the same machine reopens them, including after a rename declared through `aliases`. A conflicting volume at the destination blocks the rename. A workload declared later at the former name starts empty.

Plans list unused image volumes and refuse to move their owner to another machine or start it over missing storage. To accept an empty replacement, apply once without that workload or replica, then declare it again. Use `destroy --delete` with a process, replica or container address for [unused data](machines.md#051-volumes). Locally, `up` and `apply` warn about a missing container volume and can start empty at once.

For a temporary container, `lifetime: { time: '2h', renew: true }` extends its deadline when cleanup detects new incoming TCP connections from outside its network. Omit `renew` for a fixed deadline. Renaming a running container keeps the remaining time when the duration and renewal policy stay the same. Cleanup records the expired lifetime and removes the container and its temporary image volumes. Applying that same lifetime leaves it expired. Volumes retained before adding a deadline stay.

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

- Files belong to the user the program runs as. `owner` states another user, with or without a group, as in `node:tls`
- Names in `owner` have to exist in the image or on the host, and any number works
- Contents with a private part get mode `0600`, all others `0644`. `mode` states another one
- `change` says what the program needs when these contents change while it runs: `restart` by default, `reload`, or `none` when it watches the file
- For a container, a restart is a replacement, as after a changed variable. Another path, owner or mode always needs one
- For a daemon, `change` covers another path, owner or mode too
- `keep.reload` says how it reloads: `{ signal: 'HUP' }` by default, or `{ command: ['nginx', '-s', 'reload'] }`
- Daemons with systemd's reload protocol take `notify: 'reload'` in its place, as in `daemon('broker', { command, notify: 'reload' })`
- Plans refuse that `notify` on a host with a systemd older than 253, as in Debian 12 and Ubuntu 22.04
- All files change before one reload. When it or the readiness probe after it fails, the former contents return
- When the program of a container does not handle the signal, none of its files change
- Nothing answers a signal, so only a command and `notify: 'reload'` report a file that the program refuses
- Release, scheduled and on-demand tasks get the same files. A scheduled daemon reads them at each run, so its files take no `change`
- No file can lie inside or above a mount of its workload
- File servers run no program that could read a file, so definitions refuse one there
- `exec` runs its command on your computer, where none of these files exist, and leaves out what a file alone needs
- Until that command ends, it has the certificate authorities of its endpoints

Files of a daemon stand on its host. Daemons can share a path when contents, mode and owner agree, and the file leaves with the last of them. Daemons of different users have to state the `owner` of such a file. Plans name the other readers of a file that changes. The engine refuses a path with a file it did not write. In user scope, `~/` is the home folder, and files belong to that user.

Servers whose certificate comes from a private authority bring one more file to each program that connects to them, also those at an [endpoint](definition.md#033-endpoints) that states its `authority`. The field `authority` of the connection holds its path. It has mode `0644` and belongs to `root`, or to the user of a daemon in user scope, so daemons of different users share it. Another certificate restarts the program. Plans refuse a declared file at such a path.

| [INDEX] | [PROGRAM]              | [CERTIFICATE_AUTHORITY]                         |
| :-----: | :--------------------- | :---------------------------------------------- |
|  [01]   | App or container       | `/etc/ssl/authorities/<instance>.pem`           |
|  [02]   | Daemon in system scope | `/etc/ssl/authorities/<project>.<instance>.pem` |
|  [03]   | Daemon in user scope   | `~/.zirbana/ssl/<project>.<instance>.pem`       |

- For an endpoint, `<app>.<request>` stands in place of `<instance>`, such as `/etc/ssl/authorities/shop.sessions.pem`
- Servers that the engine runs with a certificate of the environment share one file, which has `environment.crt` in place of `<instance>.pem`

`apply` and the [controller](releases.md#041-controllers) deliver a renewed secret to every file that holds it.

Plans name the source of each file and which of them changed. Its contents stay out of plans, reports, images and build inputs.

## [02]-[READINESS]

`keep.ready` selects one probe and overrides the image check. Otherwise the engine uses rows 5 through 7 in order.

| [INDEX] | [PROBE]                         | [PASSES]                         |
| :-----: | :------------------------------ | :------------------------------- |
|  [01]   | `{ http: '/health' }`           | HTTP status below 400            |
|  [02]   | `{ grpc: '/orders.v1.Orders' }` | Health service answers `SERVING` |
|  [03]   | `{ tcp: 8080 }`                 | Port accepts a connection        |
|  [04]   | `{ exec: ['./ready.sh'] }`      | Command exits with zero          |
|  [05]   | Image health check              | Health command succeeds          |
|  [06]   | Declared port                   | Port accepts a connection        |
|  [07]   | Program without a probe         | It has run for 5 seconds         |

Row 7 holds on machines and in a [cluster](clusters.md#05-guarantees). If such a program ends sooner, its version is not ready and the former one goes on serving. Release tasks and local sessions do not wait for it.

Processes with [`api: grpc(...)`](definition.md#062-described_processes) are asked through the gRPC health protocol by default, before rows 5 through 7. Without a health service, such a server is ready once it answers. A declared probe with a slash needs that service, and `{ grpc: '/' }` asks it about the whole server. HTTP and gRPC probes default to the workload port. Use `:9100/health` to probe another port. Listen on all container interfaces. A loopback listener cannot answer a network probe, and attaching network names during replacement can change the container's address.

Startup has a 60-second deadline by default. Change it with `keep.startTimeout`, also where the engine chooses the probe. During that interval after a restart, the engine requires fresh evidence of readiness. It recognizes a restart from Docker's restart count or a previous finish time, even after an explicit restart with a count of zero. Docker can repeat a command health check after startup. A failed check alone leaves the program running.

### [02.1]-[LIVENESS]

`keep.live` says how to tell that a running program hangs. Its machine asks, and restarts the program after failures in a row. No controller or `apply` takes part.

```ts
import { app, daemon, node } from 'zirbana';

const mail = app('mail', node('./mail'), {
    processes: {
        api: { port: 8080, keep: { ready: { http: '/health' }, live: { http: '/live' } } },
        worker: { entry: ['node', 'worker.ts'], keep: { live: { exec: ['node', 'alive.ts'], every: '15s', failures: 2 } } },
    },
});
const sync = daemon('sync', { command: ['syncd'], notify: 'ready', watchdog: '30s' });
```

| [INDEX] | [FIELD]                         | [DEFAULT] | [MEANING]                                    |
| :-----: | :------------------------------ | :-------- | :------------------------------------------- |
|  [01]   | `http`, `grpc`, `tcp` or `exec` | None      | One probe, as for [readiness](#02-readiness) |
|  [02]   | `every`                         | `10s`     | Time between probes                          |
|  [03]   | `within`                        | `2s`      | Time one probe has to pass                   |
|  [04]   | `failures`                      | 3         | Failures in a row before the restart         |

- Failures count once the readiness probe passed after a start, or once its time is over
- Without a readiness probe, the first liveness probe that passes ends the start
- Nothing restarts before the liveness probe has passed once, as the probe itself can be wrong. Plans name such a program
- Every failed answer counts, also a refused connection or a status of 400 and above
- Programs that start anew between probes, or get another address, have their whole time again. Paused ones are not asked
- Containers and daemons get their stop signal and the time of `keep.stop` to end
- Commands for a daemon run as its `user`, without its variables. In a container, one that takes too long is killed
- `watchdog` is the longest silence between `WATCHDOG=1` messages of a daemon, after which systemd restarts it. It can stand beside a probe
- Probes of a daemon need system scope in a named environment. They and `watchdog` need a `restart` other than `never`
- Tasks take no liveness probe
- Local runs do not probe. They accept the declaration, so that `local` and an environment can share it

Ask the program alone. When a probe asks a database, copies restart while the database is down. Such a probe belongs in `keep.ready`.

Routed copies without `keep.live` are asked too, every 5 seconds at the serving port, with `OPTIONS *`. This request is about the server as a whole and names no route, so a program that waits for its database can still answer it. Any answer counts, also an error or a closed connection. After 3 requests in a row that got nothing within 2 seconds, the copy restarts. A copy whose last route left is asked until something replaces it. [Traefik](routes.md#04-new_versions) decides separately which backends receive requests, by their readiness path.

Machines only end a program that hangs. Docker or systemd starts it again, as after a crash:
- What somebody stops or [fences](machines.md#07-loss) at that moment stays down, also when the machine had begun to restart it
- After `docker stop` or `docker kill`, the machine does not ask a container until its next start, so a copy can finish its open work
- Containers without automatic restart are left alone, such as candidates of an update and members of a replicated PostgreSQL server
- One program restarts at a time, so a machine that is slow as a whole does not restart everything on it
- Others that fail as well wait until that program answers or its time to start is over. Those that answer meanwhile stay
- When a restart did not help, each further one doubles the time to start, up to 5 minutes. A liveness probe that passes ends that

Restarts show in these places:
- Plans note a program that runs since such a restart, with its time and reason
- [Metrics](observability.md#03-collector) count them per program as `liveness.restarts`
- `container.restarts` and `daemon.restarts` include them, and more than 2 in five periods raise `restart-loop`
- Journals of the [supervisor](#051-supervisor) have each one with its reason

## [03]-[HANDOVER]

After release and seed tasks finish, the engine starts new copies. Each overlapping pair needs memory and database connections for both versions. Both can take jobs and must work with the same data and callers. A process can call a peer on its own machine by name, and that name can reach a ready replacement before public routes switch.

### [03.1]-[COPIES]

State records how many copies of an app process run on each machine, and every copy with its release, container, host ports and logins. A release, a drain, a machine that returns and a repair write down what should run. One operation then brings the copies to it, in rounds:
1. Record which copies start and which leave. After an interruption, the next run finds each by its name and finishes it
2. Open the host port of each new copy for its callers
3. Route visitors to the copies that serve, without those that leave
4. Start the new copies without automatic restart. Once ready, they get it, and visitors in the next round. Slow ones are asked again at the next look

Rounds end when the recorded number serves and nothing is left to replace. The `surge` of the app's `rollout` limits how many copies run beyond that number, as does the room on the machines.

- Copies leave only while the recorded number still serves without them
- Copies of a superseded release go first, then those on a drained machine, then workers without a job
- Of equal copies on a machine, the newest goes first, and of those that started together the one with the highest number
- When the count falls, the copy at the port of its app goes last, so `127.0.0.1:<port>` still answers
- New copies take the lowest numbers that no copy on their machine has
- Versions that start beside copies 1 and 2 get 3 and 4, and the next one 1 and 2 again
- Copies whose specification did not change stay. They keep their name and their `ZIRBANA_RELEASE`, and belong to the new release too
- Docker changes CPU or memory limits while a copy runs. Removing a limit replaces the container
- Machines that do not answer, or lack their runtime, the image or a volume, get no new copies. The release waits and says what is missing
- Copies on a machine that does not answer lose their visitors to copies elsewhere
- While no other copy serves, the routes stay as they are, as that machine may still answer visitors
- Copies on a drained machine stay and serve when no other machine has room for them
- When fewer copies have a place than the process asks for, the others serve, and a release waits for the missing ones
- On a machine that returns, copies start before it is in service again, and get visitors after that
- Copies that Docker started there by itself count once their readiness probe passes, or once they have run for 5 seconds without one
- Copies go back to it where some are missing, where each machine has one, or where their process [gains a place](machines.md#06-placement) by that
- All other copies stay where they are when a machine returns
- Copies that no record names end before that, such as those Docker starts again on a machine that was lost
- On a server that was replaced, the ports its callers use open again before it is in service, also for apps that run elsewhere
- Nobody waits for a copy that is still starting. A newer release takes over meanwhile and removes it
- New copies that end, or are not ready within `keep.startTimeout`, are removed and fail the release, which then goes back to the former version
- When a machine starts anew while a copy starts there, that copy starts again with its whole time
- Copies with the former place of a volume are replaced one after another within the `surge`, without a release
- So are copies with a port at an address their machine no longer has, or with the former address of a server they call
- Rollouts go on during these replacements
- When such a copy has to stop before its successor starts, for a fixed port, a volume or a GPU, the next release of its app replaces it
- `volume publish` and `volume select` replace the programs that read the volume at once
- When a successor does not start, the former copy serves on, and the next try comes after a pause of 30 seconds that grows up to an hour
- Processes that read a volume no version of which is published yet have no copies. They start with its first version
- While a shared filesystem is mounted anew on a machine or leaves it, the copies there that use it end without a successor
- Copies on other machines go on with that filesystem
- Former copies never decide over a release. One that ends loses its visitors, and is started again while a step still needs it

Versions that need the same fixed port, GPU or volume do not overlap on a machine. Former copies lose their routes, get up to `keep.stop.within` to finish open connections, and stop before new ones start there. Copies on a machine that the process leaves serve on until others do elsewhere, and a step starts the new version where the process moves to. Visitors get status 503 while no other copy serves.

Copies go down while the data they use is restored or their environment is stopped. They lose their routes, get `keep.stop.within` to end and are removed, without time for open connections. Visitors get status 503. A restore goes on once none is left:
- When a machine is lost, its copies count as ended only once it is proven off, as they could still write before that
- When a proxy does not answer, the copies end all the same
- After the restore, new copies start with the present address and login of their database, and get the volumes of their image back

### [03.2]-[LEAVING_COPIES]

Copies without routes get no new requests and keep their open connections, such as a WebSocket, for the time in `keep.drain`. The release, its return or the smaller number of copies is complete meanwhile. Only an `apply` that moves an app to another place, such as into a cluster and back, waits for the copies at its former places, also where nothing but the place changed. It does so for half a minute at most, and warns about one that stays longer, with the reason. `release status` names it until it has left.

- Copies end once nobody is connected, and at the end of `keep.drain` at the latest. Where nobody could count the connections, they stay until then
- Each count takes up to 2 seconds while somebody is connected, as a health check of the proxy keeps its connection open for a second
- Workers of a version that leaves take only jobs that no other version can run, and stay until those are done
- After that, copies get their stop signal and `keep.stop.within` to finish
- With the container go its host port and its firewall rules. Images stay for [rollback](releases.md#05-rollback)
- Copies that still run are taken back when their version returns or the number grows

Handle the stop signal in the container's main program so a worker can finish its current job. [Controllers](releases.md#041-controllers) end leaving copies in time. Without one, the next `apply` does. An `apply` that removes an app looks at its copies once more at the end, when the proxies have finished its connections.

### [03.3]-[LIVE_CLIENTS]

Clients with an open connection notice nothing while their copy drains. Connections they open meanwhile lead to the copies that serve. Once the drain time is over, the program ends what is still open:

```ts
import { createServer } from 'node:http';
import { WebSocketServer } from 'ws';

const server = createServer();
const sockets = new WebSocketServer({ server });

process.once('SIGTERM', () => {
    server.close();
    for (const socket of sockets.clients) socket.close(1012);
});
server.listen(8080);
```

| [INDEX] | [CONNECTION]       | [PROGRAM_AT_ITS_STOP_SIGNAL]            | [CLIENT]                                      |
| :-----: | :----------------- | :-------------------------------------- | :-------------------------------------------- |
|  [01]   | WebSocket          | Closes it with code 1012, for a restart | Connects again, after a short random delay    |
|  [02]   | Server-sent events | Ends the response                       | Browser connects again with its last event ID |
|  [03]   | Download, request  | Finishes it within `keep.stop.within`   | Gets the whole answer, or a broken connection |

- WebSockets that the program does not close break when it exits, which browsers report as code 1006
- Many frameworks wait for open responses before they exit. End event streams yourself, or Docker kills the program after `keep.stop.within`
- Crashes, lost machines and a replaced proxy break connections without a code. Let clients come back from those the same way

Coming back is a new request in every respect:
- Routes lead it to any copy that serves, during a rollout of either version. Both versions have to understand what the client sends
- Apps check who it is again, as for a first visit. A session that expired or a right that was withdrawn ends there
- Nothing the former copy held in memory is there. What a client has to find again belongs in a database, a stream or the client

Clients of a [stream](jobs-and-streams.md#07-streams) send the cursor of the last item they saw. Any copy goes on with the item after it, so nothing is lost or repeated. When records expired meanwhile, the client gets a gap in their place and loads its state anew. Without a cursor, it begins at the end of the stream and misses what was sent while it was away.

### [03.4]-[CONTAINERS]

Standalone containers and apps of a local session keep one container name and replace what holds it. When both can run together, the engine starts the replacement with automatic restart disabled. It waits for readiness and repeats the probe after attaching any deferred network names. It then enables automatic restart and confirms the replacement is still running. An earlier exit fails the update and leaves the predecessor in place.

1. Wait for readiness, then confirm that the proxy can connect to the replacement
2. Record the prior routing configuration, install the new routes and wait for Traefik to load them
3. Wait for proxy connections to the old container, then for connections on its listening ports
4. Send the old container its stop signal. Docker can force it to exit after the shutdown grace
5. Remove the old container

Each old container gets up to `keep.stop.within` for its connections and as much again to shut down. At the default of ten seconds each, a connection can see up to twenty seconds before the stop signal and ten more before forced exit. Waits end early when connections close. The same holds when an app, a preview or the environment is removed.

Containers that cannot run beside their replacement stop once it is created. If such a container has routes, the proxy stops sending requests to it first, and its connections get the drain intervals above. Plans estimate interruption from observed ports, devices and storage.

For a routed container, a replacement that needs the same writable volume interrupts service by default. The plan reports `interruption: service`. Set `keepRunning: true` on the container to refuse a replacement that cannot start beside the running copy. This applies while the route is declared or still published. The setting cannot prevent an outage of the proxy or machine.

On failure, the same run restores previous routes and containers, including those it stopped first. What it cannot restore, for example because Docker did not answer, the next `apply` or `state repair` restores before anything else changes there. Schema changes and completed tasks stay. Independent apps can finish their releases.

## [04]-[TASKS]

After applying the [schema](postgresql.md#03-declarative_schema), the engine runs release and seed tasks in the new image while earlier copies can still serve. Tasks of one app run one at a time in process name order. Design them to tolerate repetition.

`run: 'release'` runs once for new app contents. A changed image, schema, route, size of a copy, setting or app secret can trigger it. Another count, machine or cluster does not. It also repeats when an attached database, bucket or key-value store changes identity, and after a [restore](backup-and-movement.md#051-databases) of a database. Returning to the last successful contents after a failed release can reuse the earlier success. [Local sessions](development.md) retry failed tasks and track each release task's own inputs.

`run: { seed: 'db' }` runs when the engine creates or recreates that database. An existing database, including one under `existing` or `adopt`, gets no seed when you add the declaration. A failed seed holds later releases even after you correct its command. Repeat it explicitly or remove its declaration to load the rows yourself.

Task records name the attempt and the machine or cluster it runs in before startup. The engine kills a task that exceeds its `timeout` while waiting for it. Interrupting `apply` can leave it running. A later `apply` looks on the original machine even after a move and counts time since startup against the deadline.

| [INDEX] | [ATTEMPT]    | [NEXT_APPLY]                                                              |
| :-----: | :----------- | :------------------------------------------------------------------------ |
|  [01]   | Running      | Wait for its exit before starting a newer release task                    |
|  [02]   | Succeeded    | Reuse the result for matching inputs                                      |
|  [03]   | Failed       | Report the failure again unless a newer release runs its own release task |
|  [04]   | Nothing left | Stop because earlier effects are unknown                                  |

Success removes the task container. Failure leaves it for inspection until a newer release runs its own task. `zirbana repeat app:api/process:reindex production` shows the machine, attempt and up to 100 output lines when available. Add `--apply` to run the task from the beginning with the current definition and release the app. Earlier effects remain. `--out` saves the repetition for `apply --plan` without the output. A later attempt or release of that task invalidates the plan. Only failed or lost attempts qualify.

Restore access to an unreachable machine before repeating a task with an unknown outcome. If the machine is gone, recover it or take it out of the definition, then [settle the request of the task](../../cli/README.md#043-order_without_answer) with `--absent`. Settle an outstanding failure before turning the task into a continuous process.

### [04.1]-[SCHEDULED_AND_REQUESTED_RUNS]

Use `run.schedule` on an app process or `schedule` on a daemon. Calendars take five cron fields and default to UTC. The [example](#01-declarations) schedules `settle` for 02:00 in Vienna. The engine considers times after registration and remembers the last time it processed. Changing the cron expression starts a new calendar.

1. `missed` defaults to `newest`. It selects the latest due time. Use `all` for every due time or `skip` for the current minute alone
2. `overlap` defaults to `skip` when a run is queued or active. `queue` waits in time order and `allow` permits concurrent runs

With `missed: 'all'`, the scheduler processes up to 128 due times per pass, oldest first. Later passes continue where it stopped. To run every missed time in order, combine `missed: 'all'` and `overlap: 'queue'`.

During catch-up, `overlap: 'skip'` also skips times that fell within a previous run on the same calendar. Changing the overlap policy keeps these intervals. Changing the cron expression clears them. Each interval starts at the scheduled time or the time of an extra request and excludes the recorded exit time.

Each invocation gets a fresh container or service unit with its recorded configuration. Containers use pinned images. Host-supplied programs can change at their installed paths.

When a scheduled daemon uses an uploaded binary, the engine records its path and digest as it queues the work. Each invocation gets a hard link where possible or a copy. While the run is queued, the engine copies a missing or changed file from the original path again. It compares the invocation's file with the recorded digest before it records the start. If the original is missing as well or its digest differs, the run never starts and its receipt shows `unknown`.

Set `run: 'manual'` on an app process or standalone container to register a command without starting it. Omit the port, readiness probe and any expiry policy. An app registration becomes active with its release. Use these commands to start the example export and read its history.

```sh
zirbana workload run app:api/process:export production --id <uuid>
zirbana workload runs app:api/process:export production --limit 20
```

`workload run` also accepts a scheduled app process for an extra run under its overlap policy. The engine records the request before dispatch. With an enrolled controller or an active local workload service, the caller tries to dispatch the work and returns the latest receipt. Otherwise it waits for the outcome when possible. Losing contact can leave the caller with an earlier receipt.

Choose a UUID once for each intended invocation. After an error or lost reply, repeat the command with the same `--id`, workload and environment to follow the request or retrieve its outcome. Omitting `--id` generates a new UUID and can repeat earlier effects. If you lost the ID, inspect `workload runs` first.

[Controllers](releases.md#041-controllers) advance named workloads in the background after a whole-environment release. Locally, `up` advances app schedules during its session. A user service handles scheduled daemons and requested standalone containers. Without an active caller or background service, queued work, result collection and cleanup can stall.

While a command runs, the engine only reads its state on the machine. It claims the app when there is something to record, so a long job leaves the app free for an `apply`. A workload that is slow to start, or whose machine does not answer, holds up no other schedule.

Machines can stay in the environment without taking new work, for example while a drain or a replacement is under way. Commands that run there go on, and the engine records how they end. Queued runs and due times wait. Once such a machine takes work again, `missed` decides which of the due times that passed still run.

### [04.2]-[INVOCATION_RESULTS]

Receipts give the workload, UUID, request time and status. Scheduled runs include the due time and named environments include where the command runs, such as `machine:web`. Pending runs show `queued`, `starting` while awaiting confirmation, `running`, or `stopping` with the reason: the time limit, a removal or data recovery.

For manual, extra and scheduled container runs, the engine records the container ID before launching a worker on the host. The worker [runs that container once](../../crates/containers/docker/README.md#051-commands). One worker at a time holds the lock for that attempt. It attaches to stdout and stderr and records its decision to start before sending Docker the request. It can kill an overdue container and save the result on the host even after the caller disconnects.

After an interruption, the engine first looks for a saved result of that attempt. Otherwise a replacement worker can start a prepared command, follow a running container or read its exit status and retained logs. It never repeats a recorded start. If Docker still shows an unstarted container without a start error after that decision, the worker tries to remove it without force. For a container that is gone, it reads the end from Docker's recent events. Without evidence of the outcome, the receipt shows `unknown`.

Workers count runtime from Docker's recorded start time across worker restarts. When Docker reports both timestamps, a command that finished before `timeout` counts as on time even if the exit notification arrived late. If Docker confirms a forced stop at the deadline, the worker records a timeout. A command that ended with status 0 all the same has finished, and its receipt shows no cause.

For scheduled daemons, systemd enforces the runtime limit. On macOS, launchd starts a supervisor that sends `SIGKILL` to the child at expiry and exits by `SIGALRM`. The engine treats that signal as a timeout. It also asks an overdue daemon to stop when it observes one. When a removal or recovery stops a daemon, the receipt keeps its `exit`. If the machine kept none, it shows `exited` without one and says so in `reason`.

`exited` receipts report the end time and, as for a task, the `exit`: its `status`, where a signal adds 128 to its number, and a `cause` such as the time limit or the memory limit. Docker can report why it refused to start a container without giving an exit status. Capture keeps up to 32 KiB at each end of the combined output and marks omitted bytes. For daemons it reads the last 1,000 log lines.

Once the worker knows the container exited, it waits up to 60 seconds for remaining output. Reading retained logs after an interruption or failed capture gets a separate 60 seconds, including the response body. If output remains unavailable, the receipt keeps the exit result and explains the read failure in `reason`. Time spent collecting output does not count toward `timeout`.

[Data recovery](backup-and-movement.md#05-recovery) can stop active writers, skip queued work and refuse new requests while their data is unavailable. Recovery and removal can withdraw a prepared container command before the worker records its decision to start. `skipped` receipts distinguish missed times, overlaps, recovery and removed registrations. When a machine leaves the environment, its queued runs are `skipped`, and the runs already sent to it are `unknown`. A lost exit status can also leave the outcome `unknown`.

Both record `stopping` with their reason before they stop the first command, so the next run finishes an interrupted stop. They stop all started commands at once and name each one they wait for. The wait lasts as long as the slowest command takes to end, at most its stop timeout.

Before removing finished containers, units and temporary files, the engine records the outcome in the journal. Later passes retry pending cleanup. Repeating a request with its `--id` can retry cleanup without running the command again.

`workload runs` reads history without dispatching work, updating the journal or retrying cleanup. For a pending container it can show the host's saved result before the journal records it. If the host is unreachable, it shows the journal entry. Canceling the request or reaching its deadline interrupts the history read.

Each workload keeps all active runs and the 128 newest finished receipts by scheduled or request time, including skips. It also keeps the last 128 `exited` or `unknown` outcomes the journal recorded. Later skips cannot displace those results. Higher UUIDs take precedence for equal times or outcomes in the same journal write.

History remains available after workload removal. It lists each retained run once, newest first by scheduled or request time, then UUID. Increase `--limit` from its default of ten to see recent results for older runs. The limit must be positive.

Scheduled receipts outside both groups expire. Older manual and extra requests leave the list, but repeating their `--id` still returns the outcome without output.

## [05]-[HOST_SUPERVISORS]

`daemon` runs one `command` on one host. Name an installed program or give `binary` a project file to upload under the command's name. Runs of a named environment take that file along even when Git ignores it. Where it is missing, only a run that installs this daemon fails. Named Linux environments default to system scope and `root` unless `user` selects another login. On your computer a daemon defaults to your user and starts at login. User scope on Linux depends on a systemd user session. Without a reachable user manager locally, the engine can install files and report that it could not start them.

- `notify: 'ready'` waits for the `READY=1` of the daemon in place of a probe in `keep.ready`, up to `keep.startTimeout`
- `launchd` refuses `notify`, `watchdog`, finite `attempts`, other daemons in `after` and stop signals other than `TERM`
- `launchd` refuses `limits.memory` and `limits.cpus` in either scope and `limits.files` in system scope
- `launchd` refuses `files` and `cwd` below `~/Desktop`, `~/Documents` and `~/Downloads`
- `systemd` uses the journal and refuses `logs`

Updates stop the previous daemon first, unless all that changed are files whose `change` is `reload` or `none`. If startup fails, the engine restores its previous unit, program and files. A previous version that does not start again either is reported, and the next run applies what is then declared. If the run itself is cut off, the next one keeps a new version that runs and is ready, and undoes every other change. A change it cannot undo holds back that daemon and those that name it in `after`, and no others. Daemons the cut run had not reached keep their process, and so does a scheduled command that is running under systemd. During apply, a failure can block daemons that name it in `after`. At boot, systemd gets `After` and `Wants` for those units. Apps do not wait for daemon readiness. HTTP readiness uses `localhost` with an explicit port, as in `:7000/health`.

Plans name files that override, mask or link the engine's units, and leave those daemons to their owners. Use `daemon restart` after updating a host-supplied program. Removing a daemon removes its unit, its uploaded program and its declared [files](#012-files), and keeps files it wrote.

`workloads` is reserved locally and in named environments. Named environments also reserve `backup`, `backup-prune`, `backup-sanitized`, `base-backup`, `outbox-relay`, `supervisor` and `monitor` for host duties.

### [05.1]-[SUPERVISOR]

Each machine has one supervisor for what has to happen there without a controller. It is a system service, which systemd restarts when it hangs itself.

- It [probes](#021-liveness) containers and daemons and restarts those that hang
- It starts containers with automatic restart that Docker could not start, as their disk or network came late. A fence of their machine ends that too

Machines get it for a declared liveness probe, a routed copy, the ingress or a volume on a disk or shared filesystem. Containers carry their probe, so a rollback brings back the one of its release. Docker tells the supervisor which containers start and end. After losing contact with Docker, it lists them again. What it knows of a program survives its own restart in `programs.json`, beside its settings.

## [06]-[RESTARTS_AND_REBOOTS]

Docker restarts continuous processes and containers after exits under `unless-stopped`. It starts them after a reboot if they were running. Tasks stay ended. Apps must retry service connections or exit because Docker can start them before their dependencies.

Continuous daemons restart after failure by default. From version 254, systemd backs off from one second to 32 seconds, and older ones wait one second each time. launchd throttles starts to one every ten seconds. `restart: 'always'` includes successful exits. A finite `attempts` limits starts under systemd without a reset interval. System daemons normally start at boot and user daemons at login. Set `start: 'manual'` for manual start. Scheduled daemons omit readiness and run once per invocation.

## [07]-[NOT_BUILT]

- Hosted compute without machines can take the same declarations only where each setting has a corresponding capability
- Isolate untrusted code in a fresh sandbox without host credentials or Docker access, so one request cannot affect another
