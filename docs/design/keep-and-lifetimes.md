# [KEEP_AND_LIFETIMES]

`keep` states how a continuously running thing is kept, readiness gates its start, and a lifetime states when a container stops existing.

## [01]-[KEEP]

`keep` is a field of a daemon and of a container, and an app process holds its `ready` and `stop` alone. Instances hold none, each member's container taking the catalog's own values. Fields and their defaults:

| [INDEX] | [FIELD]    | [VALUES]                                                          | [DEFAULT]                                              |
| :-----: | :--------- | :---------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | `start`    | `'boot'`, `'login'`, `'manual'`                                   | Per kept thing                                         |
|  [02]   | `restart`  | `'never'`, `'on-failure'`, `'always'`                             | Per kept thing                                         |
|  [03]   | `attempts` | Count, or `'unlimited'`                                           | `'unlimited'`                                          |
|  [04]   | `ready`    | `{ http }`, `{ tcp }`, or `{ exec }` with `within`, or `'notify'` | Ready once started; `within` 60 seconds                |
|  [05]   | `stop`     | `{ signal, within }`                                              | Supervisor's signal, `TERM` or the image's; 10 seconds |

Defaults per kept thing:

| [INDEX] | [KEPT_THING]                 | [START]                                         | [RESTART]  | [CONSUMER_PASSES]                 |
| :-----: | :--------------------------- | :---------------------------------------------- | :--------- | :-------------------------------- |
|  [01]   | Declared daemon              | Login under user scope, boot under system scope | On failure | Its `command`                     |
|  [02]   | Docker on a Mac              | By the engine on first use, or at login         | Always     | Size of the guest, start at login |
|  [03]   | Docker Engine on Linux       | Boot                                            | Always     | Nothing                           |
|  [04]   | Stable or expiring container | Boot                                            | Always     | Its image                         |
|  [05]   | Part instance in a container | Boot                                            | Always     | Nothing                           |
|  [06]   | App process                  | Boot                                            | Always     | Nothing                           |
|  [07]   | Worker process               | Boot                                            | Always     | Stop time for work in progress    |
|  [08]   | Ephemeral container          | Manual                                          | Never      | Lifetime                          |

- `stop.within` reaches Docker, launchd, and systemd in whole seconds rounded up, a day counting 24 hours, since each counts seconds
- `apply` creates a `'manual'` container, an ephemeral one among them, and leaves it stopped
- `apply` writes a `'manual'` daemon's files without loading them, its property list on a Mac in the engine's `daemons` folder
- `'manual'` daemon whose job a person started is reloaded under its new bytes from that folder, with no `enable`
- Job left running on bytes no file holds would read as unchanged
- Any change converges by restart, and update behavior is no field
- Backoff is no field: a flat 10 seconds under launchd, `RestartSteps=` and `RestartMaxDelaySec=` under systemd
- Docker's backoff doubles from 100 ms to a minute
- Continuous liveness is not offered: launchd has none, and Docker restarts no unhealthy container
- `systemd`'s `WatchdogSec=` reaches only a program that sends `WATCHDOG=1`
- Daemon takes no schedule either, since a schedule inside a program is the worker's cron
- Sockets handed over by a supervisor are not offered, since launchd and systemd pass them by protocols a program must implement

## [02]-[SUPERVISORS]

What each field becomes under each supervisor on a host:

| [INDEX] | [FIELD]    | [SUPERVISOR] | [WRITTEN_AS]                                                                                         |
| :-----: | :--------- | :----------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `launchd`    | Domain and folder for boot against login, `RunAtLoad` always; `'manual'` keeps its list in `daemons` |
|  [02]   | `start`    | `systemd`    | `reenable` under `WantedBy=`, and no `[Install]` section for `'manual'`, which stays unlinked        |
|  [03]   | `start`    | Docker       | `'boot'` with `'always'` is `unless-stopped`, `'manual'` with `'never'` is `no`, a container stopped |
|  [04]   | `restart`  | `launchd`    | `KeepAlive` absent, `{ SuccessfulExit: false }`, or `true`                                           |
|  [05]   | `restart`  | `systemd`    | `Restart=` with `RestartSec=100ms`, `RestartSteps=10`, and `RestartMaxDelaySec=1min`                 |
|  [06]   | `restart`  | Docker       | Its restart policy, with `start` in one setting                                                      |
|  [07]   | `attempts` | `launchd`    | None, its 10 second `ThrottleInterval` alone                                                         |
|  [08]   | `attempts` | `systemd`    | `StartLimitIntervalSec=0`, or `StartLimitBurst=` with `StartLimitIntervalSec=infinity` for a count   |
|  [09]   | `ready`    | `launchd`    | Probed by the engine                                                                                 |
|  [10]   | `ready`    | `systemd`    | `Type=notify` with `TimeoutStartSec=60` for `'notify'`, else `Type=exec`, probed by the engine       |
|  [11]   | `ready`    | Docker       | `{ exec }` a health check, `{ http }` and `{ tcp }` probed by a helper container                     |
|  [12]   | `stop`     | `launchd`    | `ExitTimeOut`, `TERM` then `KILL` alone                                                              |
|  [13]   | `stop`     | `systemd`    | `KillSignal=` and `TimeoutStopSec=`                                                                  |
|  [14]   | `stop`     | Docker       | `StopSignal` and `StopTimeout`                                                                       |

- `launchd`'s `KeepAlive` implies `RunAtLoad`, so a `'manual'` list sits outside the folders launchd loads, and a start is `bootstrap` of its path
- `systemd`'s own start limit is 5 starts in 10 seconds, so `'unlimited'` writes `StartLimitIntervalSec=0`, and a count includes manual starts
- Docker has one setting for start and restart: at its daemon's start it starts again each container its policy restarts and a start ran before
- Docker 29.10.1 starts an `unless-stopped` container again at its daemon's start, and leaves a `no` container stopped
- It starts an `on-failure` container again where its daemon's shutdown ended it with a code other than 0, a stop past `StopTimeout` among them
- It leaves stopped an `on-failure` container that exited 0 at that shutdown, and counts no attempt of `MaximumRetryCount` for that start
- Container created and never started stays created under every policy
- `on-failure` so honors neither `start`: a program that exits 0 on `TERM` misses the boot, and one a stop kills returns after a manual start

## [03]-[REFUSALS]

Values a supervisor cannot honor are refused at planning as `Unhonored`, naming its thing, its field, and that supervisor:

| [INDEX] | [FIELD]    | [REFUSED]                                                                                                     |
| :-----: | :--------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | `start`    | `'boot'` under user scope, `'login'` under system scope, `'login'` on a container                             |
|  [02]   | `start`    | `'boot'` on a container whose `restart` is not `'always'`, `'manual'` on one whose `restart` is not `'never'` |
|  [03]   | `restart`  | `'on-failure'` on a container, and anything but `'never'` on an ephemeral one                                 |
|  [04]   | `attempts` | Count on a Mac, and a count on a container                                                                    |
|  [05]   | `ready`    | `'notify'` off systemd                                                                                        |
|  [06]   | `ready`    | `{ http }` naming no port on a row that states none, a daemon among them                                      |
|  [07]   | `within`   | `{ exec }` `within` on a container under 1 ms or past 2^53 − 1 nanoseconds                                    |
|  [08]   | `signal`   | Signal other than `TERM` on a Mac                                                                             |

- `AutoRemove` and a restart policy exclude each other, so an ephemeral container restarts `'never'`
- Daemon row holds no port, and an image's exposed port is known only after a pull, past planning
- Docker refuses a health check duration between 0 and 1 ms at create
- Health check counts nanoseconds, and `serde_jcs` refuses an integer past 2^53

## [04]-[READINESS]

`ready` is a start gate at `apply`, the `Gate` of each `Create` and `Update`: each container `apply` creates or replaces and starts, and each daemon it loads or reloads, is waited on until its probe passes or `within` ends. Container whose `ready` is `{ http }`, `{ tcp }`, or absent states no `Healthcheck`, so its image's own check runs as its author wrote it, since only `{ exec }`'s gate reads a health status and Docker restarts no unhealthy container.

`{ exec }` of a container is a Docker `CMD` health check, since `CMD` runs in an image with no shell:
- `start_period` is `within`, `start_interval` 1 second, `interval` 30 seconds, `timeout` 5 seconds, and `retries` 3
- Start interval decides how soon a start is seen
- `apply` waits on `healthy` until `within` ends, and fails at once as exited where the container stops with no restart under way
- Its wait reads the container's `start`, `die`, and `health_status` events from its `StartedAt` and inspects it at each, polling nothing

`{ http }` and `{ tcp }` of a container are probed by one helper container the engine runs in the probed container's network namespace, `NetworkMode` `container:<name>`. Probes through a published port pass with nothing listening, since Docker's port proxy accepts a connection before it reaches the container. Helper needs nothing of the image, changes nothing of the probed container, reaches an image with no shell and a server bound to loopback, and reads a closed port as closed.

- Helper's image is `quay.io/curl/curl` 8.23.0, pinned by digest in `docker`, the digest Docker Hub also holds
- Helper is labelled `zirbana.project=helper`, as every short-lived helper container of the engine is, and logs as every container does
- Helper states its own end as `zirbana.time` of its gate's `within`, so housekeeping removes it only once that end has passed, whatever `within` states
- `plan` names a pull of its image at that digest for each container `apply` creates and starts
- `{ http }` runs `curl --globoff --fail --silent --output /dev/null --max-time 1 http://127.0.0.1:<port><path>`
- `curl` reads `[`, `]`, `{`, and `}` of a path as a glob unless `--globoff` is passed
- `{ tcp }` runs BusyBox's `nc -z -w 1 127.0.0.1 <port>` of the pinned image
- `{ http }` passes on an answer below 400 with no redirect followed, and `{ tcp }` on a connection the probed container's own socket accepts
- `{ http }` probes over HTTP alone, since its value holds a port and a path and no scheme
- `{ http }` naming no port uses the `port` of its container or app process
- Resolved `ready` holds that port in its `{ http }`, so no probe after resolution lacks one

Every helper runs `sh -c 'end=$(($(date +%s)+$0)); until "$@"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done' <seconds> <probe>...`, `<seconds>` being what is left of its gate's `within` in whole seconds rounded up, and passes on exit 0. Engine writes each helper as it starts one, so a helper made again late in a gate loops no longer than the gate. It exits with its probe's last code, 22 on an answer of 400 or more, 7 on a refused port, and 1 where `nc` finds nothing listening. Neither curl's own retries nor BusyBox's `timeout` serve: curl counts the timeout by which `telnet://` passes as transient, curl exits 0 on a 503 whose `Retry-After` outlasts `--retry-max-time`, and `timeout` cannot end a loop it runs as PID 1.

Engine starts the helper, waits on it with `condition=not-running`, reads its exit alone, and removes it by one call on every path out of its start, a failed start and a probed container that exits first among them:
- It watches the probed container through `wait_container` beside the helper
- Wait after a start Docker answered finds the helper running or exited and answers its code, so no order of helper and probed container holds
- `not-running` answers 0 at once only for a container never started
- Helper with `AutoRemove` is gone once it exits, so a wait reaching Docker after it finds no container, and the engine removes it itself
- Helper keeps retrying in the namespace of a removed container, so the probed container's exit ends the gate
- Helper start Docker refuses with 409 finds the probed container exited
- Probed container its restart policy brings back during its gate is still starting
- Its helper is then made again in the namespace of its new run for what remains of `within`, so the gate ends at `within`

Daemon runs on its host, outside Docker, and the engine probes it itself on that host's loopback:
- It tries `127.0.0.1` then `[::1]`, on a machine through a channel of the machine's connection
- `{ tcp }` is a TCP connect, and `{ http }` an HTTP/1 `GET` through the engine's `reqwest` client, redirects off, under the rule of a container's `{ http }`
- `{ exec }` runs under the daemon's scope along its default `PATH`, ready on exit 0
- Tries start each second, or at once after a try that outlasted one, until one succeeds or `within` ends
- Each try is bounded by what remains of `within`, and by at least a second
- Daemon that closes once it answered still reads as answered
- `apply` waits so on each daemon it loads or reloads under launchd, as the `Gate` of the operation that loads it
- Under systemd a probed daemon's unit runs `ExecStartPost=+:<copy> probe [--system] <name> "<ready JSON>"` with `TimeoutStartSec=infinity`
- That probe is the engine's hidden command, bounded by `within`, so every start systemd makes, a restart by its policy included, waits on it
- Failed probe fails the start and systemd's restart policy runs, and `apply` adds no wait of its own on systemd
- `+` runs a system daemon's probe as root, so an `{ exec }` probe naming a `user` runs as `apply`'s `sudo` ran it
- Engine upgrades rewrite every probed unit, since its line names the copy of its version, so each such daemon reloads once
- Daemons launchd restarts are not probed again, since launchd runs nothing after a start
- `'notify'` takes no wait of the engine, since systemd waits on it

Start gate that fails leaves its thing as it is and fails its operation, blocking its dependents, since Docker restarts no unhealthy container and a removed container leaves no logs to read:
- Container's failure names it and `keep.ready`, with its probe's exit code, its exit before the probe passed, or no `healthy` within its `within`
- Daemon's failure names it as unavailable, with its port, its time, and its last try's answer or failure

## [05]-[LIFETIMES]

Lifetimes state when a container stops existing:
- Ephemeral: removed when it stops or when its session's last connection closes
- Expiring: removed after a stated time, which `renew: 'activity'` can renew
- Stable: removed by a stated act of a person alone

Lifetime belongs to an instance, never to a category, so one catalog member serves deploy, sandbox, session, and test:

| [INDEX] | [KIND]                                 | [LIFETIME]                       | [ENDS_WHEN]                          |
| :-----: | :------------------------------------- | :------------------------------- | :----------------------------------- |
|  [01]   | Account resource                       | Stable                           | Never, its removal is refused        |
|  [02]   | Machine                                | Stable                           | Its row removed and retired          |
|  [03]   | Part instance                          | Stable                           | Its row marked retired               |
|  [04]   | App release                            | Stable                           | Next release replaces it             |
|  [05]   | Sandbox                                | Expiring, or stable              | Its time, or by hand                 |
|  [06]   | Development part, telemetry of `local` | Ephemeral container, kept volume | Session end                          |
|  [07]   | Fixture                                | Ephemeral                        | Block end, or last connection closed |

- `instance` takes no `lifetime`, and an instance's lifetime is the one the act that creates it gives
- Part instance is stable, and removing a stateful row never deletes data
- State units follow lifetimes, since a plan for one unit cannot destroy things of another
- Rows [05] to [07] never enter a backend's state unit, so a failed test or a closed editor changes none
- Declared container is stable unless it states a lifetime
- Ephemeral container starts by a stated act alone and never restarts, since removal at its stop excludes a restart and a start at boot
- `apply` creates an ephemeral container of `local` stopped with Docker's `AutoRemove`, so its stop removes it with no housekeeping run
- Stated act starts an ephemeral container, and the session that act opens holds it
- Lifetimes apply to containers, and a declared daemon has none: it ends when its row is removed

## [06]-[EXPIRY]

Expiry sits in labels and one file per container, which housekeeping reads on each host and turns into a `Delete` with cause `Expired`:
- Policy and first deadline are labels, which Docker fixes for a container's life
- Those labels are `zirbana.lifetime`, `zirbana.renew`, `zirbana.time`, and `zirbana.deadline`
- Renewed deadline is the file `deadlines/<container ID>` of the engine's folder on its host, `{ "deadline": <RFC 3339>, "received": <bytes> }`
- That file holds the deadline and the bytes received when a run last wrote it, and is written by rename
- Deadline file outranks its label, and a lost file falls back to the label, so a loss fails toward removal
- Housekeeping removes each expiring container past its deadline, a container with no readable deadline label and no file counting as past

Create's deadline is now plus its time, and `docker`'s deadline decision takes the instant as a value, reading no clock itself: its caller passes the instant it adds the time to. Replacement sets the deadline then in force as its new label, so a replacement for a changed configuration never extends a lifetime. Replacement whose held `zirbana.deadline` is absent or no RFC 3339 instant takes a create's deadline, since an absent label marks a container made expiring from stable and an unreadable one another writer.

What renews an expiring container under `renew: 'activity'`, both read with no agent inside the container:
- Act through the engine: `connect`, `exec`, or `logs`
- Traffic: the bytes it received over its networks, summed from a one-shot `stats`, exceeding its record's by more than 16 KiB between 2 runs
- Renewal moves a deadline to the later of itself and now plus the stated time, Coder's rule as Coder's source states it
- Renewal is written only when it moves the deadline by more than 5% of that time, which keeps writes few

Traffic is counted so:
- First run with no deadline file records the label's deadline and those bytes, and renews nothing
- Count below the record is recorded as a new baseline under the record's deadline, since a restart starts its counters again
- Container with no `zirbana.time` label, no network in its `stats`, or a sample lacking a network's received bytes renews by no traffic
- Such a container records nothing, since a partial sample would set a false baseline
- Received bytes alone count, since a container that polls out would renew itself on sent bytes
- Idle container on a bridge takes tens of bytes every few minutes and about a kilobyte as its interface comes up
- Bytes that merely differ would so renew it at nearly every run
