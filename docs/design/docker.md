# [DOCKER]

Docker is the one container engine on a developer computer and on a machine, and the Mac's Linux guest is this product's own work: endpoints, the API, installs, the guest, objects and their labels, the config hash, observation, and apply.

## [01]-[ENDPOINTS]

Engine's Docker is derived from the computer alone, and no consumer names a socket:

| [INDEX] | [COMPUTER] | [DAEMON]                             | [ENDPOINT]                                                                  |
| :-----: | :--------- | :----------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Linux      | System's rootful daemon              | `/var/run/docker.sock`                                                      |
|  [02]   | Mac        | Rootful daemon in the engine's guest | `lima/zirbana/sock/docker.sock` of the engine's folder, which Lima forwards |
|  [03]   | Machine    | Rootful daemon on that machine       | `docker system dial-stdio` on an exec channel of its SSH connection         |

- No `DOCKER_HOST` and no Docker context is read, so a daemon never moves between commands and no container is made twice
- Docker Desktop, a rootless daemon, another guest, and a user's own Lima, Colima, and contexts stay as they are and are never used
- Docker is rootful everywhere, since rootless Docker needs host settings for ports under 1024, limits, and client addresses
- Developer computers are Macs and Linux computers and every machine is Linux, so no endpoint is a setting of a backend
- Each machine row yields one endpoint, and this computer is the one implied machine of `local`

Differences between endpoints divide by owner, and no Docker profile exists for a consumer to select:

| [INDEX] | [DIFFERENCE]                                    | [OWNER]                                                       |
| :-----: | :---------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | Endpoint of a daemon                            | Derived from this computer or a machine row                   |
|  [02]   | Size of the Mac's guest, and when Docker starts | `docker` of `local`, with defaults                            |
|  [03]   | Daemon settings                                 | Engine where it installed the daemon, else the daemon's owner |
|  [04]   | Logging, restart, health, stop, and limits      | Container defaults of this product, changed through `keep`    |
|  [05]   | Image, values, and departures from a default    | Consumer                                                      |

- Container defaults hold only features every endpoint supports, so one container declaration runs unchanged on Linux, in the guest, and on a machine
- Each default that a guest system or a Linux computer's rootful daemon lacks is refused at planning, naming that system
- Daemons the engine installed (the guest's, a machine's, a Linux computer's it installed) take the `daemon.json` the engine writes
- Daemons the engine found in place keep their owner's settings, and the engine writes nothing into their `daemon.json`

## [02]-[API]

`docker` reaches every daemon through `bollard`'s custom transport. Its closure opens a Unix stream to the socket, or to a machine an exec channel running `docker system dial-stdio`, speaks HTTP/1 through `hyper`, writes each request's path as `/v1.53<path>` from `bollard::API_DEFAULT_VERSION`, and sets `Host: api.moby.localhost`. `bollard` 0.21.1 hands a custom transport `unix://<addr><path>` with no `Host`, which Docker refuses, and Moby's own client sends that `Host` to a local socket, so one modifier serves every transport until a `bollard` release sends the prefix itself.

- Each request opens its own connection and keeps none idle, as `bollard`'s own `connect_with_unix` sets `pool_max_idle_per_host(0)`
- Every request names Docker API 1.53, the newest version the `bollard-stubs` models hold, and the number rises as those models rise
- No older daemon is served: 1.53 refuses Docker 29.1 and older, and Docker's first release serving 1.53 also serves BuildKit's gRPC on its socket
- Later versions add nothing the engine sends but the per-device blkio update of 1.55
- `bollard` 0.21.1 creates, lists, and deletes checkpoints, and its `StartContainerOptions` holds no `checkpoint`, which Docker's swagger omits as experimental
- Start from a checkpoint is `bollard`'s typed `start_container` on a clone whose request modifier, over the engine's own, adds `checkpoint=<name>` to its query
- `with_request_modifier` sets one modifier per client, so that clone's modifier writes the version prefix and `Host` too
- Older daemon's refusal, status 400 with text calling the client version too new, is reported with the command that installs the pinned release
- No field is dropped in silence, and the engine writes no version check of its own
- On a Mac a guest at another Docker release is a planned restart that raises it to the pin, so that refusal never arises there

Each call waits for the head of its answer, and `bollard` bounds the transport's future, which ends at that head:

| [INDEX] | [CALL]                          | [WAITS]                                                 |
| :-----: | :------------------------------ | :------------------------------------------------------ |
|  [01]   | Any call                        | 120 seconds, `bollard`'s default                        |
|  [02]   | Wait on an exit, event, or exec | Its `within` alone, since Docker sends the head at once |
|  [03]   | Stop                            | 120 seconds and the container's `StopTimeout`           |
|  [04]   | Image build                     | 30 minutes with no status of its solve                  |

- One limit serves every call until one needs its own, and a socket that never answers ends at it
- Docker answers a stop once the container stopped, its `StopTimeout` after the signal at most
- Builds from nothing outlast 120 seconds under emulation, and the head of a build's answer arrives when it ends
- BuildKit's `Control.Status` streams each step's progress beside the solve, so a build still working never meets that limit

## [03]-[LINUX]

On a Linux computer with no Docker the engine installs it, as Kamal, Coolify, Dokploy, and Uncloud install it:
- Docker's install script is fetched at commit `8ad27bd` of `docker/docker-install` with its SHA-256 checked
- Before it runs, the engine writes `/etc/systemd/system/docker.socket.d/zirbana.conf` holding `[Socket]` and `SocketUser=<user>`
- It also writes `/etc/docker/daemon.json` holding runtime `runsc` and `experimental` alone, and gVisor's programs from their pinned archive into `/usr/local/bin`
- Docker's packages start the daemon at install, and a reload changes runtimes but never `experimental`, so both files precede its first start
- It then runs `sudo sh install.sh --version 29.10.1`, the pinned Engine release, so the socket Docker's packages start is the user's at once
- Daemon the engine installed whose `daemon.json` differs from the engine's render takes it by a planned `systemctl restart docker`
- `plan` names that restart with each running container of the daemon, as it names a guest's
- Writes and the script share one sudo timestamp, so the install asks for sudo once
- Root logins write no drop-in and run the script with no `sudo`
- Pin of the script alone installs whatever release the script names, so the script runs with `--version`
- Docker's package repository stays, so a later system upgrade raises Docker, since a hold keeps an old release
- With no terminal each step runs `sudo -n`, and its refusal names the command to run, since a CI run has no one to answer a prompt
- Distributions Docker's script does not support are refused with the command to run
- `plan` observes the system socket. `apply` can install Docker when a container needs it
- Machine's baseline takes the same install, so the machine's user reaches Docker on its open SSH connection

Socket ownership is the one form of access, as the Mac's guest states it and Lima's `docker-rootful` template does:
- Process keeps the groups its login gave it, and a `docker` group joined by `usermod` reaches no process started before
- `sg` and `newgrp`, which join a group in a running login, are absent from Ubuntu 26.04 and 26.10 and from Debian 14 unless `util-linux-extra` is installed
- Drop-in leaves `SocketGroup=docker` and mode 0660, so members of `docker` keep their access

Reading the unit:
- Docker's script runs only where no unit is installed
- Unit is read where `/run/systemd/system` exists, by `systemctl show docker.socket --property=LoadState`, `not-found` reading as no unit
- `systemctl cat` reads no unit off systemd: 257 refuses every unit on a host booted without systemd, and 262 reads unit files from disk
- Computer booted without systemd and holding no socket is refused, naming that Docker's packages start under systemd
- Socket present with its daemon stopped, absent where its unit loads, or still absent after the script, is refused
- That refusal names `sudo systemctl enable --now docker.socket`, since that daemon belongs to the computer's owner
- On a Mac a guest's socket that answers no daemon is refused naming `zirbana up`, which starts the engine's guest
- Process whose user id names no user of `/etc/passwd`, or a name the user name rule refuses, is refused

Socket refused with `EACCES` belongs to a Docker the engine found in place:
- User that daemon's socket refuses is refused, naming `sudo usermod -aG docker <user>` and a new login, since a running process gains no group
- User `/etc/group` lists in `docker` whose process predates that line is refused, naming a new login

## [04]-[MAC_GUEST]

Lima alone runs the Mac's guest `zirbana`, with no `docker` client on the Mac and no Docker context written:
- `limactl` 2.3.0 is pinned by version and published SHA-256 in the engine, one archive per Mac architecture
- Its archive is unpacked whole into the engine's folder beside `bin`, since `limactl` reads its sibling folders
- Docker's install script is fetched to `lib/install.sh` of the engine's folder at the commit and SHA-256 Linux uses
- Release archive of gVisor is fetched to `lib/gvisor/` of the engine's folder at its pinned release and published SHA-512
- Each pinned download goes through `reqwest` under its redirect policy and holds its bytes until their digest equals the pin
- Download fails after 30 seconds with no answer or no body frame
- Downloads are written by atomic replace, then `<program>.sha256` holding the pin's bytes, so a held receipt beside its program skips the fetch
- `limactl` runs with `LIMA_HOME` at `lima/` of the engine's folder, created before the first call, and with the engine's `bin/` first on `PATH`
- Each `limactl` step reads no terminal, takes an empty standard input but for a new guest's file, and writes to the engine's stderr
- Lima reads `LIMA_HOME` for every guest, so a user's own guests and `~/.docker` stay as they are
- Docker is reached at `lima/zirbana/sock/docker.sock` of the engine's folder

Engine's guest file states:

| [INDEX] | [FIELD]         | [VALUE]                                                                                                               |
| :-----: | :-------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `vmType`        | `vz`                                                                                                                  |
|  [02]   | `base`          | Lima's own `template:_images/debian-13`                                                                               |
|  [03]   | `cpus`          | `cpus` of `docker`, else Lima's default                                                                               |
|  [04]   | `memory`        | `memory` of `docker` in bytes rounded down to a whole MiB, 1 MiB at least, else Lima's default                        |
|  [05]   | Disk            | Lima's 100 GiB                                                                                                        |
|  [06]   | Mounts          | None                                                                                                                  |
|  [07]   | `containerd`    | Off for system and user                                                                                               |
|  [08]   | `param.release` | `29.10.1`, the pinned Docker Engine release                                                                           |
|  [09]   | `provision`     | Install script as `data` at `/usr/local/lib/zirbana/install.sh`, gVisor's programs as `data`, a `system` script       |
|  [10]   | `docker.socket` | `SocketUser` of the guest's user, by a `yq` provision                                                                 |
|  [11]   | `portForwards`  | `/var/run/docker.sock` to `{{.Dir}}/sock/docker.sock` of the guest's folder                                           |
|  [12]   | `hostResolver`  | `host.docker.internal` as `host.lima.internal`                                                                        |
|  [13]   | Rosetta         | Off, with no handler for an amd64 program                                                                             |
|  [14]   | `daemon.json`   | `log-driver` `local`, `builder.gc` reserved 2 GB, at most 10 GB used, 8 GB kept free, runtime `runsc`, `experimental` |

- Lima's `template:_images/debian-13` is Debian 13 `genericcloud` for both architectures at its digests, and its SSH-delay provision
- `system` script runs on each boot, runs the install script where `dpkg-query` reports no `docker-ce`, and exits where it reports `5:<release>-*`
- Docker at another release is moved by `apt-get install` of `docker-ce` and `docker-ce-cli` at `5:<release>-*` from the repository the script added
- Docker states its install script is not made to upgrade an installation, whose dependencies it can leave behind
- That move keeps Docker's volumes and images, and its pin is a release serving API 1.53, Docker 29.2 or later
- Docker's repository keeps each release it published for a distribution, Debian 13's from 28.1.0 on, so an older pin still installs
- `daemon.json` is the guest's alone, a `data` provision written before Docker's install, since the guest is the engine's own system
- Lima writes `data` provisions again at each boot from cloud-init's per-boot scripts, which can run after Docker starts
- `system` script so restarts Docker where `daemon.json` differs from the copy it kept at Docker's last start, then keeps the new copy
- `system` script also installs `xfsprogs` and mounts the store filesystem at `/var/lib/zirbana/store` with `prjquota`, as an owned machine holds it
- That filesystem is a file allocated whole on the guest's disk, on a loop device with direct I/O
- Default log driver serves containers that state none, and each container of the engine states its own
- Build cache limits bound the guest's disk on the Mac, where BuildKit's own policy lets its cache take four fifths of a 100 GiB disk
- Lima 2.3.0 forwards the Docker socket and every port over its gRPC tunnel, apart from SSH master forwards, unless `LIMA_SSH_PORT_FORWARDER` asks for SSH
- Engine sets no `LIMA_SSH_PORT_FORWARDER`, so Lima's own default holds
- Apple's Virtualization framework refuses memory not divisible by 1 MiB, and Lima passes the file's bytes as stated
- A new guest leaves each omitted size to Lima. An existing guest keeps each size until the definition supplies a different value
- The engine rounds memory down to whole MiB with a minimum of 1 MiB. It imposes no upper bound on either size
- Each guest Apple refuses fails its command with Lima's error and stays stopped
- Guest of 2 CPUs and 2 GiB links no Rust or .NET build, and no row of the model mounts a host folder
- Debian 13's image is the smallest that ran the pinned release under `vz` with ports on loopback alone
- Lima registers Rosetta's handler only where `vmOpts.vz.rosetta` enables it, and the file installs no emulator
- Each amd64 program in the guest so exits 255 with `exec format error`

With no `start` in `docker` of `local`, the first command of each boot that needs Docker starts the guest: `limactl start --name zirbana --tty=false -` with the engine's file on standard input where no guest was made, and `limactl start --tty=false zirbana` where it is stopped or Lima lists it `Broken`. `limactl start` returns once the guest is ready, leaves its host agent running, and first recovers from the stale host agent and orphaned driver an unclean end leaves. Lima lists a guest `Broken` whenever `ha.pid` names a live process other than its host agent, and `limactl start` recovers it only where `ha.sock` refuses a connection: with no `ha.sock` beside a reused PID it exits 1, and the command fails with Lima's error. Command that needs no Docker leaves a guest that does not run as it finds it, an edit of its file included. Nothing stops the guest but a restart of the Mac or a stated act, since a guest stopped after each command stops every stable container with it.

- Command that acts on the guest holds an exclusive lock on `lima/start.lock` of the engine's folder through `File::lock` on a blocking task
- Second command waits on that lock and wakes at its release, since `limactl start` run twice at once on one guest fails one start and stalls the other

`start: 'login'` writes the launchd agent `zirbana.lima` in `gui/<uid>`:
- It runs `/usr/bin/lockf -k <folder>/lima/start.lock <folder>/bin/limactl start --tty=false zirbana` with no `--foreground`, and a run that finds the guest running exits 0
- `lockf` takes the BSD `flock` that `File::lock` takes, so the agent and a command wait on each other's start
- `-k` keeps the file, whose removal would let a later holder lock a new file beside one still held
- Lima's host agent holds the guest in a process group of its own, so a kill of the job or a `bootout` leaves the guest running
- It sets `RunAtLoad`, `KeepAlive` as `{ SuccessfulExit: false }`, `LIMA_HOME`, and `PATH` of `<folder>/bin:/usr/bin:/bin:/usr/sbin:/sbin`
- Failed start runs again after launchd's 10 seconds, and a start that succeeds ends the job until the next login, as Lima's autostart does
- `KeepAlive` true would run `lockf` and `limactl` every 10 seconds while the guest runs: 0.07 s of CPU and 108 MB resident each, 10 minutes of CPU a day
- Host agent that dies after a start leaves the guest stopped until the next command that needs Docker or the next login, either of which starts it
- It writes no `ProcessType`, since `Background` throttles a guest that builds
- Its output goes to `logs/zirbana.lima.log`, a job log housekeeping rotates and keeps
- With no `start`, a held agent is a `Delete` with cause `Unwanted` that `plan` names and `apply` runs

Planned restart of the guest:
- Stated `cpus` or `memory` of `docker`, the pinned release, or the `daemon.json` provision, that differs from `limactl list --json zirbana`'s listing is a planned restart
- Lima lists a stopped guest's sizes and file as it lists a running one's, and memory compares in bytes
- `plan` names the restart, then each running container of every project this computer's Docker holds, before the engine's own rows
- `apply` runs `limactl stop zirbana`, which waits for the guest's own shutdown, where the guest runs
- It then runs `limactl edit --tty=false` with a `--set` of each changed `.cpus`, `.memory`, `.param.release`, or `.provision`
- Last it runs `limactl start --tty=false zirbana`
- `limactl edit` refuses a running guest, and `limactl start` ignores a running guest's file
- Under `start: 'login'` the agent is booted out before any step of the guest, and the daemons' plan loads it again
- `bootout` of an agent of plain starts stops nothing, so that order leaves no agent restarting the guest midway

This repository's own tests and gate reach Docker on a Mac through this guest, and no Colima profile, Docker Desktop, or second guest serves them:
- Docker cases start the guest through the engine's own file, steps, and start lock, so many test processes start one guest
- Cases read Docker at the engine's endpoint, and a `docker` client a case runs as an independent reader takes `DOCKER_HOST` at that socket
- Colima's guest differs from the one consumers receive: Docker at its image's release, ports on `0.0.0.0`, QEMU for amd64, a writable `$HOME` mount
- Each difference lets a case pass where a consumer's guest fails
- First boot's 40 to 273 seconds fall once per boot of the Mac, since nothing stops the guest
- Lima alone, with no Colima and no `docker` client, ran Docker at the pinned release and answered the engine's API at the forwarded socket
- It published ports on `127.0.0.1`, and kept volumes and images through a resize and a release raise

## [05]-[MACHINES]

Docker on a machine is reached through `docker system dial-stdio` on an exec channel of the machine's one `russh` connection, one channel per request, the one stream form to a machine's Docker. Tailscale SSH refuses a forwarded stream to `/var/run/docker.sock` as `AdministrativelyProhibited`, forwarding sockets under the user's home, `/tmp`, or `/run/user/<uid>` alone by a fixed path check no setting changes. `dial-stdio` is how Docker's CLI reaches a daemon over SSH, and it holds under OpenSSH's `AllowStreamLocalForwarding no`.

- Connection reaches port 22 of the machine's tailnet address once its join passes, and of its public address or `host` before
- Its TCP connect ends where the operating system bounds it, and holds no timeout of the engine's, so a Tailscale `check` banner waits for its sign-in
- It sets `TCP_NODELAY` and offers the algorithms of the host keys recorded for its transport alone
- Its socket holds `SO_KEEPALIVE` at the operating system's timings, OpenSSH's default `TCPKeepAlive`, so a dead machine ends it with no interval of the engine's
- It logs in as `root` where `ssh` states no `user`, by the machine's access key to OpenSSH and by the tailnet policy's rule to Tailscale SSH
- Tailscale SSH takes `none` authentication, and under a `check` rule sends its approval URL as a banner, which the login prints and waits on
- It compares the presented host key's data with the keys recorded for its transport, refusing another by both SHA-256 fingerprints
- Tailscale SSH presents the system's keys it reads and generates its own for the rest, so its keys are recorded apart from OpenSSH's
- They are the `Self.sshHostKeys` of `tailscale status --json`, read over the verified OpenSSH connection once the join passes
- Remote forward binds port 0 on the machine's `127.0.0.1`, the one bind Tailscale SSH allows
- `git daemon`'s forward alone keeps its repository's port
- Stated forward port is the port bound, and one another connection holds is refused at once, naming the port
- Connection's forwards end once its last handle drops, an open forwarded connection included, so a later connection binds the port at once
- Forward's refusal is named when it is attempted, never at planning, since no setting can be named there
- Failed `dial-stdio` ends its stream, naming its stderr, and the request reading it fails with that failure
- Machine's baseline, where it installs Docker, writes `daemon.json` and gVisor's programs before the install, as a Linux computer's does

## [06]-[OBJECTS]

Docker objects are resources of `docker`, labelled as Docker Compose labels its own, and each unit's last-applied record holds each one's ID, config hash, and dependencies. Labels sit under `zirbana.`, the identity prefix, and are each object's ownership mark:

| [INDEX] | [LABEL]               | [ON]                       | [VALUE]                                                                 |
| :-----: | :-------------------- | :------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `zirbana.project`     | Container, volume, network | `<backend>.<environment>`, `fixture.<label>`, or a word of the engine's |
|  [02]   | `zirbana.name`        | Container, volume          | Identity, `<kind>:<name>`                                               |
|  [03]   | `zirbana.config-hash` | Container                  | Config hash                                                             |
|  [04]   | `zirbana.image`       | Container                  | Image digest as pulled                                                  |
|  [05]   | `zirbana.lifetime`    | Container                  | `ephemeral`, `expiring`, or `stable`                                    |
|  [06]   | `zirbana.renew`       | Expiring, renewed          | `activity`                                                              |
|  [07]   | `zirbana.time`        | Expiring                   | Its time in jiff's friendly form                                        |
|  [08]   | `zirbana.deadline`    | Expiring                   | First deadline, an RFC 3339 instant in UTC                              |
|  [09]   | `zirbana.end`         | Expiring that pauses       | `pause`                                                                 |
|  [10]   | `zirbana.pool`        | Warm pool member           | SHA-256 in lowercase hex of its pool's owner and template               |
|  [11]   | `zirbana.values`      | Warm pool member           | RFC 8785 object of its connection values but its published port         |
|  [12]   | `zirbana.session`     | Session-held               | Session label                                                           |
|  [13]   | `zirbana.engine`      | Session-held               | Engine version                                                          |
|  [14]   | `zirbana.folder`      | Session-held, expiring     | First 12 hex digits of the SHA-256 of its engine folder's path          |
|  [15]   | `zirbana.uploads`     | Part taking files          | SHA-256 in lowercase hex of its uploads                                 |

- `zirbana.time` marks every expiring container, since a wake sets a deadline again from it, and `zirbana.renew` one that states `renew`
- Both mark a development part's session-held containers too
- Words of the engine are `sandbox`, `session`, `helper`, and `registry`, which hold no dot, so none equals a backend's project
- Housekeeping reads no definition, so a renewal takes its time from `zirbana.time`
- `zirbana.lifetime` marks every container, a stable one among them, so a stable container differs from one an older engine made by one value
- `zirbana.uploads` hashes the RFC 8785 array of each uploaded file's path, uid, gid, and bytes in hex
- Volume holds `zirbana.project` and `zirbana.name`, a network `zirbana.project`, and neither holds a config hash
- Fixture's network also holds `zirbana.session`, `zirbana.engine`, and `zirbana.folder`, since every container joining it is its session's, and ends with that session
- Backend's network holds neither, since Docker fixes a network's labels and a declared container may join it after an `up`
- Backend's network that no container joins once its session ends is deleted by the next `plan` and `apply` of its backend
- Absent labels differ from every wanted value

Names:
- Row's container is `zirbana.<backend>.<environment>.<name>`, since one daemon holds one container per name
- Separate backends can each declare one name
- It joins the bridge network `zirbana.<backend>.<environment>` under its row name as alias, both in its body as `NetworkMode` and `EndpointsConfig`
- Project holds one network, wanted while one wanted container joins it, so an empty backend leaves nothing in Docker
- Telemetry's instance holds a network of its own beside its project's
- Object storage's instance holds a network of its own, `zirbana.<backend>.<environment>.<instance>`, and publishes no port
- Reverse proxy joins its project's network and each such network, under its row name as alias on each
- Network of an instance takes the session and engine labels every container joining it holds, so it ends with its session
- Part's volume takes its container's name, and a container's `volume` takes its container's name the same way, mounted at the path it states
- Derived instance whose container name equals a declared container's, its PgBouncer's `<instance>-pgbouncer` among them, is refused at planning
- That refusal is `Duplicate` of that name, naming the container and the instance, as a declared `main` or `cache` takes a derived name
- Part's volume is a `local` volume binding its project's folder, so its data outlives the volume and leaves with the folder at `zirbana delete`
- Engine never recreates a volume, and a network's configuration is its name and driver, which the engine fixes

Development part's volume is a resource of its own in the plan, created before its container, labelled `zirbana.project` and `zirbana.name` and never `zirbana.session`. Volume Docker makes for a mount holds no label, and the session's removal deletes every volume holding `zirbana.session`, where a development part's volume outlives its session.

Container's create body:
- `command` is Docker's `Cmd`, and its image's `Entrypoint` stays, as Compose and Testcontainers pass a command
- Official image's entrypoint steps down from root before it runs that command
- `StopSignal` is `SIG<name>` only where `keep` states a signal, and a container that states none keeps its image's signal
- `postgres:19` states `SIGINT`, which a written `SIGTERM` turns into a shutdown that waits on every client, and Docker stores a signal as sent
- `StopTimeout` is `keep.stop.within` in whole seconds rounded up
- Restart policy is `unless-stopped` for `start: 'boot'` with `restart: 'always'`, and `no` for every other `keep`, which `'manual'` with `'never'` or its systemd unit holds
- Docker's own policy and a systemd unit never both hold one container, as Docker states of a restart policy beside a process manager
- Ephemeral container takes `AutoRemove`
- Sandbox takes `Runtime` `runsc`
- Body that states `Memory` states `MemorySwap` equal to it
- Docker sets a swap limit of twice the memory where none is stated, and refuses a memory update past it unless swap rises with it
- Docker reports a stated swap as sent
- Field no writer states and no default of this product fills is absent, an empty variable map among them
- Docker reads an absent `Env` and `"Env":[]` alike, and a bare container's hash then holds no key its body does not send
- On Linux `ExtraHosts` holds `host.docker.internal` at the default bridge's IPv4 gateway, one address family
- Create's warnings go to the engine's stderr and fail nothing

Each container sets its own log driver, `json-file` with `max-size` and `max-file` from its log limits, `tag` `{{.Name}}`, and `labels` `zirbana.project,zirbana.name`, alike in the guest, on a Linux computer's daemon, and on a machine, since one setting per container reads alike on every endpoint.

File a part reads at its first start, as Valkey's ACL file and PgBouncer's `pgbouncer.ini` and auth file, is uploaded into its created, unstarted container by `upload_to_container` at `/`. One tar holds an entry per file at its path, each at mode 0600 and owned by the image's user, between the create and the start, a replacement's new container among them. Created container's `/data` is its volume, an upload needs no helper container, and `pgbouncer` as root exits with an error. `zirbana.uploads` makes a file a newer catalog writes replace its container, which a hash of the create body alone misses.

## [07]-[CONFIG_HASH]

Config hash is SHA-256 over the RFC 8785 bytes, written by `serde_jcs`, of the `ContainerCreateBody` `docker` sends, and `hex::encode` writes it as 64 lowercase hex digits. It covers exactly what Docker receives, in Docker's own field names, which Docker's API freezes. Its byte form is frozen and tested, since any change to it replaces every container of every consumer.

Fields cleared before hashing, the ones Docker changes in place:
- `Labels` and `HostConfig.RestartPolicy`
- Each resource Moby's update applies at API 1.53: `CpuShares`, `Memory`, `BlkioWeight`, `CpuPeriod`, `CpuQuota`, `CpuRealtimePeriod`
- And `CpuRealtimeRuntime`, `CpusetCpus`, `CpusetMems`, `MemoryReservation`, `MemorySwap`, `NanoCpus`, and `PidsLimit`

Fields Docker fixes at create stay in the hash:
- Five per-device blkio lists, until the engine names 1.55, since below it Moby's update sets them to nothing
- `CgroupParent`, `Devices`, `DeviceCgroupRules`, `DeviceRequests`, `MemorySwappiness`, `OomKillDisable`, `Init`, and `Ulimits`
- `CpuCount`, `CpuPercent`, `IOMaximumIOps`, `IOMaximumBandwidth`, and `Runtime`

Images in the hash:
- Row's image is hashed as its normalized reference, `busybox:1.37.0` as `docker.io/library/busybox:1.37.0`
- Member image is hashed as the `sha256:<digest>` text it is created from, naming no repository
- App image is hashed as the `sha256:<digest>` its store names it by, naming no registry or port
- One image pulled from either repository or built here so hashes alike, where a repository in the text gives it a separate hash per repository

## [08]-[OBSERVATION]

`plan`, housekeeping, and the session process read Docker by listing and watch no event stream, since the engine is no resident watcher and each reader runs at a moment of its own:
- `plan` lists and inspects every container labelled with its project's `zirbana.project`
- It lists every container named under `zirbana.<backend>.<environment>.` with no label filter, the volumes under that prefix, and every network
- Docker reads a `name` filter as a regular expression, so that prefix reaches it anchored and escaped
- Container's `image` and an app's `image(reference)` decode through `oci-spec`'s `Reference`, so each reader takes its registry, repository, tag, and digest
- Reference with neither tag nor digest takes tag `latest` at decode, and each image's text is its normalized reference

Wanted digests come from registry reads of `image`, on the engine's `reqwest` client:
- Wanted digest is a reference's own digest, or for a reference by tag the `Docker-Content-Digest` its registry read answers at `plan`
- Catalog pin needs no registry call, and a tag moves with its name unchanged
- Each container's reference takes one registry read at `plan`
- Plan of a named environment reads each placed container's reference and each placed app's `image(reference)` the same way
- Read opens with an anonymous `HEAD /v2/<name>/manifests/<reference>`, accepting the OCI and Docker index and manifest types
- `image` judges each answer of a read where it enters, the token request's included, and names the next request or the pull
- Each request of a read fails after 30 seconds with no answer or no body frame
- Answer 200 ends it, as Quay and MCR answer a public image
- Answer 401 under a `Bearer` challenge sends a `GET` of its `realm` with its own `service` and `scope`
- That token request answers a `token` or `access_token`, and the `HEAD` is sent again with it
- Token answer holding neither fails `plan` as JSON the engine cannot read, naming the reference
- Docker Hub, GHCR, and ECR Public so answer a public image in 3 requests, and Docker Hub counts no `HEAD`
- Answer 401 or 403 to that token request or to the `HEAD`, or 401 under a `Basic` challenge, makes the read signed by its host
- Signed read follows a refused anonymous one alone, so a public image of a held host reads anonymously
- Signed read finds its credential by the reference's registry, Docker Hub's as `docker.io`
- Signed read sends the host's credential as Basic to the token request, or to the `HEAD` itself under a `Basic` challenge
- Its 200 plans the pull signed by that host, and the plan line names the host
- Signed pull with no credential of its host held is `Unresolved`, naming the reference, the host, and `DOCKER_AUTH_CONFIG`
- Every such pull of one plan is refused together, in the order of its reference's text
- Held `DOCKER_AUTH_CONFIG` that does not decode reads every image anonymously
- Signed read still refused, or an answer no credential changes, fails `plan` with the registry's status and body, naming the reference
- Answer 200 to a reference by tag with no `Docker-Content-Digest` text fails `plan` naming that header
- Answer 401 with no challenge the read can parse fails `plan` naming `WWW-Authenticate`, and logs each challenge that failed to parse
- `http-auth` parses each challenge, and the read keeps no token past the plan
- Tag whose registry `plan` cannot reach fails `plan` with `image`'s error naming the reference, and with no `Refusal`
- `Refusal` belongs to a relation a document breaks, and an unreachable registry breaks none

Container holding the engine's labels is observed by its labels and ID, reading from `inspect_container` its restart policy, resources, state, and network attachments:
- Wanted config hash or image digest that differs from last applied is `Changed`, and any other wanted label that differs is `Changed` at that label
- Started container Docker lists created and never started is `Changed` at its state, as an interrupted create or upload leaves it
- Each such change is a replacement, since Docker fixes labels and the create body at create
- Observed label, restart policy, or resource that differs from last applied is `Drifted` at that path
- Drifted restart policy, or a resource its row states that Docker holds otherwise, is an `Update` in place
- Resource Docker holds that its row leaves unset is a replacement, since no update clears one
- Unset wanted resource or retry count reads as Docker's reported zero, empty text, or `false`
- Update holds the wanted restart policy and each differing resource, with `MemorySwap` beside any `Memory`
- Container of `start: 'boot'` and `restart: 'always'` found stopped with no restart under way is `Drifted` at its state, an `Update` that starts it
- Network or alias it joins against its body's `EndpointsConfig` is `Drifted` at that network, an `Update` that disconnects and connects it
- Container whose ID differs from last applied, as one recreated by hand under copied labels, is `Drifted` at its ID and replaced
- Compose compares its hash label and never an inspect, since a hash recomputed from an inspect differs on every run by image and host defaults

Wanted container name, the project's network name where a wanted container joins it, or a part's volume name, held by an object without its project's `zirbana.project`, fails `plan` with no `Refusal`. Each such failure names the holder's kind, a container's or network's id in 12 characters where Docker gives one, and that a container or network must be removed or renamed, and a volume removed, for the engine to take its name. Engine removes and renames nothing it did not label. Docker refuses a create of a held name with status 409, and from API 1.44 a second network of one name; a listing by label never sees an object made by hand, so `apply` would fail after its other changes, where a plan that fails whole fails before any. Docker renames no volume.

Operations the diff yields beside each container's:
- `Delete`, cause `Unwanted`, of each container of its project that no row wants, except one holding `zirbana.session`
- Each development part an `up` holds is so no orphan
- Merge that deletes a row is the stated act that ends a stable container, and delivery is one merge
- `Create` of each network a wanted container joins, and `Delete` of a network of its project that no wanted or session-held container joins
- Image is a resource of `docker`, its `Create` a pull: one per image a create or a replacement needs, the probe helper's at its pin's digest for an `{ http }` or `{ tcp }` gate
- Pull of a reference by tag names its tag, `latest` where its text named none, since Docker pulls every tag of a repository whose reference names neither

## [09]-[APPLY]

`apply` walks the plan's operations of each Docker endpoint under that endpoint's bound, by these order edges:
- Pull before each create its image serves
- Volume and network before each container that mounts or joins it
- Delete of a container that frees a name before the create that takes it
- Each part's container after the one it waits on passes its gate, as a pooler after its server
- Delete of a network after the delete of its last container

- Pull is skipped where the local image's id or `RepoDigests` holds the wanted digest
- Id or `RepoDigests` entry that reads as no digest fails the pull, naming the image and that text
- Else each route is tried in order, each registry of the image, then for a member image a local build
- Signed route sends its host's credential as `X-Registry-Auth` in base64url with padding, since Docker reads unpadded text as no credential
- Docker's API takes registry authentication from its client on each call, so no credential is written on a machine
- Catalog pulls and the base pulls before a solve send no credential, so a revoked credential fails no catalog pull
- Anonymous pulls count against each daemon's own address, so a machine added shares no account's limit
- Image a route brings without the wanted digest fails as moved, since a create from a tag runs whatever image that tag names
- That check finds a tag moved between `plan` and `apply`, and a member build reaching another digest than its pin fails as unreproduced
- `Create` sends the wanted body under its name and uploads its files, then starts it where `start` is `'boot'` and `Gate` holds it to its start gate
- Container a systemd unit holds is never started by `docker`, its unit starting and stopping it
- Container replacement is stop first: `Delete` of the old identity, then `Create` of the new body under its name with its uploads, its start, and `Gate`
- `Delete` of a container a route reaches, a replacement's among them, first drops it from every proxy's routes and waits its `stop.drain`
- That drain is a release's `Cutover` drain, so open requests and streams end before its signal
- Stop sends no `t`, so Docker waits the container's own `StopTimeout`, which Moby's stop reads where a request sends none
- `Delete` stops a container within its own `StopTimeout`, then removes it by force with its anonymous volumes
- `Delete` of an ephemeral or expiring container then removes its volume and the folder that volume binds
- Every forced removal Docker answers 409, a removal another holder already runs, waits until Docker removed it and then removes once more
- Failed operation blocks its dependents alone, every independent operation runs, and every failure is reported together
