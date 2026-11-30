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
|  [05]   | `stop`     | `{ signal, drain, within }`                                       | Supervisor's signal, `TERM` or the image's; 10 seconds |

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
|  [09]   | Sandbox that pauses          | Manual                                          | Never      | Lifetime                          |

- `stop.within` reaches Docker, launchd, and systemd in whole seconds rounded up, a day counting 24 hours, since each counts seconds
- `stop.drain` is the wait between every proxy dropping a routed instance and its `signal`, derived from its routes where unstated, as the release's drain states
- `apply` creates a `'manual'` container, an ephemeral one among them, and leaves it stopped
- `apply` writes a `'manual'` daemon's files without loading them, its property list on a Mac in the engine's `daemons` folder
- `'manual'` daemon whose job a person started is reloaded under its new bytes from that folder, with no `enable`
- Job left running on bytes no file holds would read as unchanged
- Any change converges by restart, and update behavior is no field
- Backoff is no field: each supervisor's own, launchd's `ThrottleInterval` and systemd's `RestartSec=`
- Docker's backoff doubles from 100 ms to a minute
- Continuous liveness is not offered: launchd has none, and Docker restarts no unhealthy container
- `systemd`'s `WatchdogSec=` reaches only a program that sends `WATCHDOG=1`
- Daemon takes no schedule either, since a schedule inside a program is the worker's cron
- Sockets handed over by a supervisor are not offered, since launchd and systemd pass them by protocols a program must implement

## [02]-[SUPERVISORS]

What each field becomes under each supervisor on a host:

| [INDEX] | [FIELD]    | [SUPERVISOR] | [WRITTEN_AS]                                                                                          |
| :-----: | :--------- | :----------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `launchd`    | Domain and folder for boot against login, `RunAtLoad` always; `'manual'` keeps its list in `daemons`  |
|  [02]   | `start`    | `systemd`    | `reenable` under `WantedBy=`, and no `[Install]` section for `'manual'`, which stays unlinked         |
|  [03]   | `start`    | Docker       | `'boot'` with `'always'` is `unless-stopped`, `'manual'` with `'never'` is `no`, any other a unit     |
|  [04]   | `restart`  | `launchd`    | `KeepAlive` absent, `{ SuccessfulExit: false }`, or `true`                                            |
|  [05]   | `restart`  | `systemd`    | `Restart=`, at systemd's own delay between restarts                                                   |
|  [06]   | `restart`  | Docker       | Its restart policy, with `start` in one setting, or its unit's `Restart=`                             |
|  [07]   | `attempts` | `launchd`    | Counted by the engine's `supervise`, which exits 0 past the count                                     |
|  [08]   | `attempts` | `systemd`    | `StartLimitIntervalSec=0`, or a count and one as `StartLimitBurst=`, `StartLimitIntervalSec=infinity` |
|  [09]   | `attempts` | Docker       | Its unit's `StartLimitBurst=`, as under `systemd`                                                     |
|  [10]   | `ready`    | `launchd`    | Probed by the engine, `'notify'` read by `supervise` from sd_notify's socket                          |
|  [11]   | `ready`    | `systemd`    | `Type=notify` with `TimeoutStartSec=60` for `'notify'`, else `Type=exec`, probed by the engine        |
|  [12]   | `ready`    | Docker       | Probed by the engine at start, `{ http }` and `{ tcp }` in a helper container                         |
|  [13]   | `stop`     | `launchd`    | `ExitTimeOut`, and the stated signal `supervise` sends at launchd's `TERM`                            |
|  [14]   | `stop`     | `systemd`    | `KillSignal=` and `TimeoutStopSec=`                                                                   |
|  [15]   | `stop`     | Docker       | `StopSignal` and `StopTimeout`                                                                        |

- `launchd`'s `KeepAlive` implies `RunAtLoad`, so a `'manual'` list sits outside the folders launchd loads, and a start is `bootstrap` of its path
- `systemd`'s own start limit is 5 starts in 10 seconds, so `'unlimited'` writes `StartLimitIntervalSec=0`, and a count includes manual starts
- `attempts` counts restarts after a start, as Docker's `MaximumRetryCount` and a Job's `backoffLimit` do, so `StartLimitBurst=` adds the start itself
- Docker has one setting for start and restart: at its daemon's start it starts again each container its policy restarts and a start ran before
- Docker 29.10.1 starts an `unless-stopped` container again at its daemon's start, and leaves a `no` container stopped
- It starts an `on-failure` container again where its daemon's shutdown ended it with a code other than 0, a stop past `StopTimeout` among them
- It leaves stopped an `on-failure` container that exited 0 at that shutdown, and counts no attempt of `MaximumRetryCount` for that start
- Container created and never started stays created under every policy
- `on-failure` so honors neither `start`: a program that exits 0 on `TERM` misses the boot, and one a stop kills returns after a manual start

Container whose `keep` no Docker policy states, `'on-failure'`, an `attempts` count, `'boot'` with `'never'`, or `'manual'` with a restart, is held by its host's systemd, as Docker's guide hands start and restart to a process manager and Podman's `generate systemd` writes a unit per container:
- Its restart policy is `no`, so its daemon starts nothing of it, and its unit is `container-<container name>.service`, Podman's form
- Unit sits in `/etc/systemd/system` of its machine, of a Linux computer, or of the Mac's guest, whose systemd the engine owns
- `ExecStart=` runs `docker start --attach <container>`, which forwards each signal and exits with the container's code
- `ExecStop=` runs `docker stop <container>`, which sends its `StopSignal` and kills it past its `StopTimeout`
- `TimeoutStopSec=` is that `StopTimeout` and the 120 seconds of Docker's stop call
- `StandardOutput=null`, which `StandardError=`'s default `inherit` follows, since the log driver keeps its output
- `Requires=`, `After=`, and `PartOf=docker.service` start it after Docker and stop and restart it with Docker
- `start`, `restart`, and `attempts` are written as a system daemon's: `WantedBy=multi-user.target` for `'boot'`, no `[Install]` for `'manual'`
- `docker` is found along the unit's `PATH` as a daemon's unqualified program is, and a host holding none refuses the container at planning
- Unit is a `supervisor` resource named by its container, compared by bytes as a daemon's files, after the container's `Create` and before its `Delete`
- `supervisor` lists such units by the prefix `container-zirbana.<backend>.<environment>.`, as it lists daemons by theirs
- Unit is the one starter of its container: `docker` creates it with its uploads and never starts it, and drift of its state is the unit's
- `apply` starts the unit by `systemctl start` where `start` is `'boot'`, then gates the container as any other, and restarts the unit makes take no gate
- Replacement stops the unit, deletes the old container, creates the new one with its uploads, runs `reset-failed` and starts the unit, then gates it
- In the Mac's guest `supervisor` writes it over an `ssh` connection to the port and key Lima's `ssh.config` of the guest names, as it reaches a machine
- Each such write runs as root by the guest user's passwordless `sudo`
- On a Linux computer it is written as a system daemon's files are, through `sudo`
- Under `'cluster'` the same values are a Job or a Pod, so every `keep` value of a container holds under both values of `scheduling`

## [03]-[REFUSALS]

Values a supervisor cannot honor are refused at planning as `Unhonored`, naming its thing, its field, and that supervisor:

| [INDEX] | [FIELD]   | [REFUSED]                                                                         |
| :-----: | :-------- | :-------------------------------------------------------------------------------- |
|  [01]   | `start`   | `'boot'` under user scope, `'login'` under system scope, `'login'` on a container |
|  [02]   | `restart` | Anything but `'never'` on an ephemeral container                                  |
|  [03]   | `ready`   | `'notify'` on a container, whose image runs no sd_notify listener                 |
|  [04]   | `ready`   | `{ http }` naming no port on a row that states none, a daemon among them          |

- `AutoRemove` and a restart policy exclude each other, so an ephemeral container restarts `'never'`
- Daemon row holds no port, and an image's exposed port is known only after a pull, past planning

## [04]-[READINESS]

`ready` is a start gate at `apply`, the `Gate` of each `Create` and `Update`: each container `apply` creates or replaces and starts, and each daemon it loads or reloads, is waited on until its probe passes or `within` ends. Engine runs a container's probe itself, and only while its gate runs, since nothing reads health once a gate passes. Every container's create body states Docker's health check as `Test: ["NONE"]`, an image's own `HEALTHCHECK` among them, so Docker runs no check after the gate, and a container with no `ready` is ready once started.

Each try of a container's probe is an exec through Docker's exec API, which runs it under the container's `User`, `WorkingDir`, and environment as Docker's own check would:
- `{ exec }` runs its command in the probed container, as a word list with no shell
- `{ http }` and `{ tcp }` run in a helper container, as the next paragraph states
- Try passes on exit 0, and a gate that fails names its last try's command, exit code, and output
- First try runs once the container runs, and each try after a failed one waits as long as the gate has run so far, as a daemon's probe does
- Each try's bound is what remains of `within`, and the last starts the length of the try before it ahead of that end
- Gate reads the container's `start` and `die` events from its `StartedAt`, inspects it at each, and tries at once while it runs, polling nothing
- Gate fails at once as exited where the container stops with no restart under way, and a container its restart policy brings back is still starting
- Docker's exec API holds no kill, so a try that hangs in the probed container runs until it exits or the container stops, and its gate still ends at `within`
- Gate that ends with no try finished names that no try ended

`{ http }` and `{ tcp }` of a container are probed by one helper container the engine runs in the probed container's network namespace, `NetworkMode` `container:<name>`. Probes through a published port pass with nothing listening, since Docker's port proxy accepts a connection before it reaches the container. Helper needs nothing of the image, changes nothing of the probed container, reaches an image with no shell and a server bound to loopback, and reads a closed port as closed.

- Helper's image is `quay.io/curl/curl` 8.23.0, pinned by digest in `docker`, the digest Docker Hub also holds
- Helper is labelled `zirbana.project=helper`, as every short-lived helper container of the engine is, and logs as every container does
- Helper runs `sleep <seconds>`, `<seconds>` being what is left of its gate's `within` in whole seconds rounded up, so it ends with its gate
- Housekeeping removes a helper made before its previous run once the helper no longer runs, so none outlives its gate
- `plan` names a pull of its image at that digest for each container `apply` creates and starts whose `ready` is `{ http }` or `{ tcp }`
- `{ http }` tries `curl --globoff --fail --silent --output /dev/null --max-time <seconds> http://127.0.0.1:<port><path>`
- `curl` reads `[`, `]`, `{`, and `}` of a path as a glob unless `--globoff` is passed
- `{ tcp }` tries BusyBox's `nc -z -w <seconds> 127.0.0.1 <port>` of the pinned image
- `<seconds>` is what remains of `within` in whole seconds rounded up, so a server that accepts and never answers ends its try
- `{ http }` passes on an answer below 400 with no redirect followed, and `{ tcp }` on a connection the probed container's own socket accepts
- `{ http }` probes over HTTP alone, since its value holds a port and a path and no scheme
- `{ http }` naming no port uses the `port` of its container or app process
- Resolved `ready` holds that port in its `{ http }`, so no probe after resolution lacks one

Helper's try exits 22 on an answer of 400 or more, 7 on a refused port, 56 on a connection closed with no answer, and 1 where `nc` finds nothing listening, and that code names the gate's failure. Engine makes the helper at the probed container's first running inspection, tries in it, and removes it by one call on every path out of the gate:
- Helper keeps a stopped container's namespace, so each run of the probed container takes its own helper for what remains of `within`
- Helper start Docker refuses with 409 finds the probed container stopped, and the gate waits on its next event

On a Mac, Lima forwards each port a container publishes on the guest's loopback to the Mac's loopback a moment after the container listens, so a gate passing inside the guest can precede a connection a Mac program makes:
- Gate of a container in the engine's Lima guest then waits until each port it publishes accepts a connection on the Mac's loopback
- It connects at once, then again at each event `limactl watch --json` prints of the guest, Lima's own signal of a forward made or ended
- Ports still refused when `within` ends fail the gate as unforwarded
- Docker on Linux and on a machine binds a published port at start, so no wait follows there

Daemon runs on its host, outside Docker, and the engine probes it itself on that host's loopback:
- It tries `127.0.0.1` then `[::1]`, on a machine through a channel of the machine's connection
- `{ tcp }` is a TCP connect, and `{ http }` an HTTP/1 `GET` through `hyper` on that connection, under the rule of a container's `{ http }`
- `{ exec }` runs under the daemon's scope along its default `PATH`, ready on exit 0
- Each try after a failed one waits as long as the probe has run so far, until one succeeds or `within` ends
- Each try is bounded by what remains of `within`, and the last starts the length of the try before it ahead of that end
- Daemon that closes once it answered still reads as answered
- `apply` waits so on each daemon it loads or reloads under launchd, as the `Gate` of the operation that loads it
- Under systemd a probed daemon's unit runs `ExecStartPost=+:<copy> probe [--system] <name> "<ready JSON>"` with `TimeoutStartSec=infinity`
- That probe is the engine's hidden command, bounded by `within`, so every start systemd makes, a restart by its policy included, waits on it
- Failed probe fails the start and systemd's restart policy runs, and `apply` adds no wait of its own on systemd
- `+` runs a system daemon's probe as root, so an `{ exec }` probe naming a `user` runs as `apply`'s `sudo` ran it
- Engine upgrades rewrite every probed unit, since its line names the copy of its version, so each such daemon reloads once
- Daemons launchd restarts are probed again by `supervise`, which runs at each start, and `after` waiters read its `.ready` file
- `'notify'` takes no wait of the engine under systemd, which waits on it, and under launchd `supervise` reads it

Start gate that fails leaves its thing as it is and fails its operation, blocking its dependents, since Docker restarts no unhealthy container and a removed container leaves no logs to read:
- Container's failure names it and `keep.ready`, with its probe's last exit code and output, its early exit, no try ended, or a port Lima left unforwarded
- Daemon's failure names it as unavailable, with its port, its time, and its last try's answer or failure

## [05]-[LIFETIMES]

Lifetimes state when a container stops existing:
- Ephemeral: removed when it stops or when its session's last connection closes
- Expiring: removed after a stated time, which `renew: 'activity'` can renew, or paused there under `end: 'pause'`
- Stable: removed by a stated act of a person alone

Lifetime belongs to an instance, never to a category, so one catalog member serves deploy, sandbox, session, and test:

| [INDEX] | [KIND]                                 | [LIFETIME]                            | [ENDS_WHEN]                          |
| :-----: | :------------------------------------- | :------------------------------------ | :----------------------------------- |
|  [01]   | Account resource                       | Stable                                | Never, its removal is refused        |
|  [02]   | Machine                                | Stable                                | Its row removed and retired          |
|  [03]   | Part instance                          | Stable                                | Its row marked retired               |
|  [04]   | App release                            | Stable                                | Next release replaces it             |
|  [05]   | Sandbox                                | Expiring, a day by default, or stable | Its time, or by hand                 |
|  [06]   | Development part, telemetry of `local` | Ephemeral container, kept volume      | Session end                          |
|  [07]   | Fixture                                | Ephemeral                             | Block end, or last connection closed |

- `instance` takes no `lifetime`, and an instance's lifetime is the one the act that creates it gives
- Part instance is stable, and removing a stateful row never deletes data
- State units follow lifetimes, since a plan for one unit cannot destroy things of another
- Sandboxes, development parts, and fixtures never enter a backend's state unit, so a failed test or a closed editor changes none
- Declared container is stable unless it states a lifetime
- Ephemeral container starts by a stated act alone and never restarts, since removal at its stop excludes a restart and a start at boot
- `apply` creates an ephemeral container of `local` stopped with Docker's `AutoRemove`, so its stop removes it with no housekeeping run
- Stated act starts an ephemeral container, and the session that act opens holds it
- Lifetimes apply to containers, and a declared daemon has none: it ends when its row is removed
- Volume of an ephemeral or expiring container carries its `zirbana.lifetime`, and goes after its container with the folder it binds
- Docker's removal takes anonymous volumes alone, so `Delete` and housekeeping each remove that volume themselves
- Paused container keeps its volume, and a development part's kept volume carries no lifetime
- Route reaching an ephemeral or expiring container is refused at check, since housekeeping on its host ends it and edits no proxy of another machine
- Preview copy holds one deadline of the whole copy, renewed by requests Traefik serves on its `pr-<number>` routes, its `preview` reconcile, and acts
- Copy's routes so end with it, and that refusal holds for a lone container

Pause as an end is E2B's: `expiring(time, { end: 'pause' })` keeps memory and files at the deadline, and an act wakes the container:
- Pause is gVisor's checkpoint through `bollard`'s `create_checkpoint` with `exit` set, and wake is a start of that container from its checkpoint
- Each pause names a checkpoint of its own, `p<n>` counting up, since Moby refuses a checkpoint name its container holds
- Pause deletes the container's older checkpoints once its own is written, so no checkpoint a wake still restores from goes
- Label `zirbana.end` of `pause` marks such a container, and its end past its deadline is an `Update` with cause `Expired` that pauses it
- Wake runs at `connect` or `exec` through the engine, E2B's `connect`, and sets its deadline again from its `zirbana.time`
- Paused container is kept until a person removes it, as E2B keeps a paused sandbox, and frees its memory and processors
- Pausing sandbox starts `'manual'` and restarts `'never'`, since Moby's exit monitor reads a checkpoint's `exit` as an exit its restart policy restarts
- Restart of its daemon leaves it stopped, and its next wake starts it from its newest checkpoint where no wake consumed it, else cold
- Docker serves checkpoints with `experimental` on, which each `daemon.json` the engine writes states
- `docker` reads `ExperimentalBuild` and `Runtimes` of each daemon's `/info` at planning, the state its running daemon holds
- Daemon the engine found in place without them refuses a pausing sandbox at planning, naming that setting
- Daemon the engine installed without them takes a planned restart, which reads its `daemon.json` again
- `end: 'pause'` belongs to a sandbox, since gVisor checkpoints a container with no CRIU, and on another container it is refused at check
- `end` is `'remove'` where absent

Warm pools are E2B's and Daytona's: `pool(<part or image>, { warm, on })` of `local` or an environment keeps `warm` sandboxes made and ready, so a sandbox act takes one in a wake's time:
- Members are started, then paused by the same checkpoint, so a member holds disk alone and its wake restores a started program
- `warm` is 1 where absent, `on` places members on a machine, and `local`'s members run on this computer
- Member of a part holds each container of that part, its PgBouncer among them, paused and woken together
- Member's containers share a network of the member's name, which a taken member keeps, since Docker renames no network
- Containers of a member reach each other by alias, so no rename breaks a pooler's reach to its server
- Members are labelled `zirbana.project=sandbox` and `zirbana.pool`, and named `zirbana.sandbox.pool.<12 hex>.<n>`
- `zirbana.pool` is the SHA-256 of the pool's owner, `<backend>.<environment>`, and its template body with no name or host port
- Pools of 2 backends so never share a member, and no member's own port enters its pool's identity
- Each member's loopback port is drawn at its create as a part's is, and Docker draws it on a machine, so no member takes another's port
- `plan` and `apply` of their environment observe members by that label and the name prefix `zirbana.sandbox.pool.`, recording none in a unit
- They create or delete members to `warm`, and write `pools/<pool hash>` of the members' host, holding `warm` and the template
- Each member holds its connection values but its published port in label `zirbana.values`, since a sandbox act reads no definition
- Act naming a pool's part or image takes a member under its first container's lock file, reading its name again under it
- Moby's rename resolves the old name before it locks the container, so 2 renames of one member can both pass, and the lock admits one act
- Taken member's containers are renamed to its sandbox name, and its name leaves the prefix, so the pool counts it no longer
- Taken member wakes, writes its deadline file holding its act's lifetime from now, and reads its published port from the woken container
- Wake Docker refuses for a held port removes that member, and its act makes the sandbox as with no pool
- That act then starts one housekeeping run on that host, which makes and pauses members up to its `pools/` file's `warm`
- So the pool refills with no resident process, and a run missed refills at the next
- Act finding no member makes its sandbox as with no pool

## [06]-[EXPIRY]

Expiry sits in labels and one file per container, which housekeeping reads on each host and turns into a `Delete` with cause `Expired`, or the `Update` that pauses a pausing sandbox:
- Policy and first deadline are labels, which Docker fixes for a container's life
- Those labels are `zirbana.lifetime`, `zirbana.renew`, `zirbana.time`, `zirbana.deadline`, `zirbana.end`, and `zirbana.folder`
- `zirbana.folder` names the engine folder whose housekeeping alone judges it, so a user's run and the system's on one Docker never read each other's files
- Renewed deadline is the file `deadlines/<container ID>` of that engine folder, `{ "deadline": <RFC 3339>, "accepted": <count> }`, written by rename
- That file holds the deadline and the count of connections the container accepted when a run last wrote it
- Taken pool member's file also holds its act's `lifetime`, `renew`, `time`, and `end`, which outrank the labels it was made with
- Pausing sandbox's file also holds its newest `checkpoint` and whether a wake consumed it, `woken`
- Deadline file outranks its label, and a lost file falls back to the label, so a loss fails toward removal
- Taken pool member with no readable file counts as past, since its labels state its pool and no lifetime of its own
- Housekeeping removes each expiring container past its deadline, a container with no readable deadline label and no file counting as past

Each container's renewal, wake, take, pause, and removal run under its lock file `deadlines/<container ID>.lock`:
- Housekeeping reads the deadline again under that lock, so a renewal written after an earlier read stops its removal
- Act on this computer takes it by `File::lock`, and on a machine by `flock <path> cat` on an exec channel, released as it closes that channel's input

Expiry ends a container's generation, and its record keeps that end:
- Housekeeping removing an expired container of a backend's project writes its file as `{ "expired": <RFC 3339> }` and keeps it
- Apply of that backend records the end in the container's record and deletes that file
- Plan reads an expiring container its record holds and its endpoint lacks as expired where its host holds that file, else as `Drifted`
- Container a person removed so comes back, and one its deadline ended stays gone
- Expired container plans no `Create` while its wanted fields equal its record's, so an unchanged definition brings back no expired container
- Changed wanted field or an act plans an expired container's `Create` with a new deadline, as a Coder workspace stopped at its deadline waits for a person
- Under `'cluster'` housekeeping on each node reads, renews, and deletes the expiring Pods of that node through the Kubernetes API
- Renewed deadline of such a Pod is its node's `deadlines/` file under the Pod's UID, as a Docker host keeps one under a container's ID

Create's deadline is now plus its time, and `docker`'s deadline decision takes the instant as a value, reading no clock itself: its caller passes the instant it adds the time to. Replacement sets the deadline then in force as its new label, so a replacement for a changed configuration never extends a lifetime. Replacement whose held `zirbana.deadline` is absent or no RFC 3339 instant takes a create's deadline, since an absent label marks a container made expiring from stable and an unreadable one another writer.

What renews an expiring container under `renew: 'activity'`, both read with no agent inside the container:
- Act through the engine on it: `connect`, `exec`, `logs`, or a sandbox's take or wake, at its start
- Connection: a TCP connection the container accepted from its host or beyond, across its port publication or to its address from the host
- Connection held open renews nothing after its opening, idle or carrying keepalives or heartbeats, as Neon's monitor reads an idle backend
- `connect`'s held forward so renews nothing by staying open, and each new connection across it counts as any other
- Renewal moves a deadline to the later of itself and now plus the stated time, Coder's rule as Coder's source states it
- Renewal is written whenever it moves the deadline later

Connections are counted so:
- Each run starts one helper in `NetworkMode` `container:<id>` with `NET_ADMIN`, over Docker's API on every endpoint
- Helper applies one nftables transaction and lists its counter as JSON
- Transaction adds table `netdev zirbana`, its counter `accepted`, and an `egress` chain on every link but `lo`, then flushes the chain
- Chain's rules count each packet holding SYN and ACK, a listener's answer to a new connection, sent to a gateway of the container's networks
- They count one sent to an address outside those networks' subnets too, each subnet and gateway read from Docker's inspect of the container
- Adds change nothing already there and a named counter outlives its chain's flush, so the chain follows each network connected since the last run
- Netdev egress hook sees the frames gVisor's netstack writes through its packet socket, so a sandbox under `runsc` counts as one under `runc`
- Docker deletes a container's namespace at each stop, and the table goes with it, so a run finding none installs it and reads zero
- Helper's image is `registry.k8s.io/kube-proxy` 1.38.0-beta.0, pinned by digest in `docker`, an image carrying `nft` and `sh`
- First run with no deadline file records the label's deadline and that count, and renews nothing
- Count below the record is recorded as a new baseline under the record's deadline
- Container with no `zirbana.time` label, or one Docker lists as not running, renews by no connection and records nothing
- Loopback, the container's probes and health checks, its outbound calls, and peers on its own networks open no counted connection
- Preview copy holds one deadline for all its containers, and its containers count no connection

Expiry is written into the vendor where its API holds one and the lifetime renews nothing, Neon's rule for its branches:
- Copy's resource at such a vendor takes its copy's deadline as its expiry, Neon's branch `expires_at` among them
- Copy that renews by activity writes no vendor expiry, since Neon deletes an expired branch and its endpoints for good
- Missed run would so let a vendor's deletion precede a renewal
- Its resources, and a copy's at a vendor with no expiry, are a `Delete` with cause `Expired` in the daily `maintain-<environment>` plan
- That `Delete` waits until every container of its copy has expired, as its hosts' expiry files show, so no vendor deletion precedes a renewal
