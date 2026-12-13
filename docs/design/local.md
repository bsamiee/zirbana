# [LOCAL]

On this computer, `up` and `exec` run an app's parts as development parts, a person runs each app through `exec`, sandboxes run outside every environment, and one detached session process per user removes what a session or a test run leaves.

## [01]-[UP]

`zirbana up` starts the parts the apps need, makes their shares, writes each app's file, and runs no app process. A person runs each app through `exec` with that app's own command, since no other command runs an app outside its image:
- `up` and `exec` plan `local`'s declared containers beside the parts, so the plan deletes none of them as no row's
- `up` installs the engine's own copy and the housekeeping timer as `apply` of `local` does, before it starts any part
- `up` runs in the foreground until `INT` or `TERM`, holding one connection to the session process under the label `<backend>.local`
- Its development parts end 10 seconds after the last `up` or `exec` of that label closes, their volumes kept
- `exec` shares an `up`'s parts, and no act removes parts a background `up` leaves, so `up` stays in the foreground
- Session process that closes the connection ends `up` with an error
- Each process of `local` holding a `port` receives `PORT`, its declared port, or a free one `docker` draws where an earlier process by name declares the same
- Drawn port is kept in the backend's `local` record while it is free, as a part's loopback port is, and other apps reach it through the process's `URL`
- `exec` of a process checks its port at its start as a part's kept port is checked
- Port another holder has is drawn again, and the record keeps the new one, which `exec` names
- Port of a process another `exec` runs is read from the record unchecked, so a process's own listener never moves its port
- Process whose port moved after another process read its `URL` reaches the moved port at that process's next start

Each `up` and `exec` retires a development share its unit's record holds and no app asks, when its instance next runs:
- Removed request leaves its share's access open until a command retires it, and its data stays
- Record keeps every share it held, as it keeps instances, so a share asked again logs in with its held password once re-enabled
- `up` starts no server for an instance no app wants

`up` prints, once its parts run:

| [INDEX] | [LINE]                                                                                   | [FOR]                  |
| :-----: | :--------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | `part <instance>: 127.0.0.1:<loopback> for port <port>`, each port joined by `, `        | Part publishing a port |
|  [02]   | `port <port> of part <instance> moved from <was>, which another process holds, to <now>` | Replaced port          |
|  [03]   | `process <app>.<process>: port <now> for port <port>, which <other> declares`            | Drawn process port     |
|  [04]   | `file <path>`                                                                            | App file it wrote      |

People reach a part by its port, and a saved client fails on a replaced port until it is changed.

## [02]-[EXEC]

`zirbana exec <app> -- <command>` runs a command on this computer with that app's values and settings set, `<app>` naming an app or one of its processes as `<app>.<process>`:
- App holding more than one process with a `port`, named alone, is refused, listing each `<app>.<process>`
- It starts each development part its app needs that is not running and holds it for the life of its command
- It shares the parts an `up` of its backend runs, and where no `up` runs its parts end with the command
- `zirbana exec portfolio -- pnpm test` works alone, paying part start-up once per command where no `up` runs
- Secret its environment lacks is refused by its variable before any part starts
- It runs its command in the engine's process group, so a terminal's `INT` reaches both, and it passes `TERM` on to the command
- `INT` a terminal did not send reaches the command through `exec`, as `TERM` does
- It waits on the command before it releases its hold
- It exits with its command's status, 128 and the signal's number for a command a signal ends, and the engine's own where no command started
- It ends when its command ends, as `ssh` and a shell do, whatever a background descendant of the command still holds
- Engine sets `PORT` for the process `<app>` names, else its app's one process holding a port, as Heroku, Cloud Run, and Aspire set it
- That `PORT` is the process's declared port or the one drawn for it
- App with no process holding a port takes no `PORT`
- On a machine `exec` waits on its `ssh` session, and on an instance or a container on the act that runs the command there

`exec` holds its process's output:
- Standard output and error each go to a raw pseudo-terminal of their own, output processing off
- Window size is copied at start and `SIGWINCH` forwarded, and input stays on the terminal
- Each line is written unchanged to `exec`'s own output or error, the program's colors kept
- Each line is exported with ANSI escapes removed as one OTLP log record, with that process's resource attributes and its stream
- Records are `opentelemetry-proto` log messages posted as OTLP/HTTP protobuf through `reqwest` to the Collector `local` publishes on `127.0.0.1`
- Process under `exec` writes to a terminal no Collector reads, so `exec` is the one reader that can export its lines
- One pseudo-terminal for all streams merges them and echoes typed input, where one each keeps them apart
- Both relays end when the command ends, so a background descendant holding a pseudo-terminal keeps no `exec` open
- Each relay reads its pseudo-terminal without blocking, and at the command's end reads what is still queued, so no output the command wrote is lost
- Linux hands a terminal's output to its reader in steps, so a short read leaves output queued:
  - At the command's end each relay stops its terminal's output with `tcflow`, which holds a background writer, and reads until nothing is queued
- macOS reads the queue itself, so a short read empties it
- Relays of a caller that stops reading keep reading and drop the output, so the command never blocks and `exec` keeps its status
- Output a caller cannot take for a reason other than a closed reader is reported after the command ends, and `exec` keeps the command's status

## [03]-[DEVELOPMENT_PARTS]

Each development part is a container ephemeral to its session over a kept volume, which is Aspire's default:
- Container and volume are `zirbana.<backend>.local.<instance>`, on the network `zirbana.<backend>.local`
- Its container starts `'manual'`, restarts `'never'`, and carries `zirbana.session=<backend>.local`, `zirbana.engine=<version>`, and `zirbana.folder`
- Its volume carries no session label, so a removal by session keeps it
- Part whose container another engine version's live session holds is refused by `up` and `exec`, naming that version and its `up`
- That refusal keeps a replacement under one version from ending a part a session of another version still serves

Vendor events reach the session's relay, itself a development part:
- Each vendor forwarder a `<vendor>.events` request names (`stripe listen`) runs as a development part under the person's sandbox key
- Forwarders reach the session's relay at its network alias, as any container of `local` reaches a part
- Session's relay publishes its port on loopback as a part does, since a container in the Mac's guest holds no address of the Mac
- Vendors with no forwarder deliver through Tailscale Funnel at this computer's node, which proxies each request to that loopback port

Reaching a part:
- Host process reaches a part at `127.0.0.1` and its kept loopback port, and reads its `HOST` as `127.0.0.1`, never `localhost`
- Node resolves `localhost` to `::1` first, and the guest of a Mac forwards IPv4 alone
- Container of `local` reaches a part at its network alias and container port
- Port is published on `127.0.0.1` alone, since a port published on every interface opens on the Mac's LAN and a Mac reaches no container address
- Object storage publishes no port: `up` and `exec` start the reverse proxy member's container beside it, publishing the loopback port `ENDPOINT` names
- Public bucket's `PUBLIC_URL` is `<ENDPOINT>/<bucket>`, which its member answers to an anonymous read, so `local` needs no zone

Each part's loopback port is drawn the first time it is published and kept for as long as it is free:
- `docker` draws it on this computer before the part's first create, by binding `127.0.0.1:0` and releasing it
- Drawn port must also bind at `[::1]` and be one no other instance or process of the backend's record keeps or declares, or it is drawn again
- Backend's record in its `local` unit keeps it beside the part's password before that create, and `docker` reads it from there alone
- Volume's label never holds it, since a local volume's labels cannot change after its creation
- Every create passes it as `HostPort`, so each create sends one body under one config hash
- Part created with an empty `HostPort` would hash apart from each later create, so a second command beside a running `up` would replace it
- Container port the record keeps no port for refuses the part
- Ports drawn in one pass stay bound until the pass ends, and a container port asked twice in one pass is the pass's own
- Fixed port collides across backends, and a port drawn at each start breaks a saved client and a shell with no `.env`
- Docker draws in order from 32768 inside the guest, and draws a port a Mac process holds with no error

Before a create `docker` checks each kept port no container of the project publishes:
- It binds `127.0.0.1:<port>` with `std`'s bind, and `[::1]:<port>` with `IPV6_V6ONLY` and no `SO_REUSEADDR` through `rustix`
- Computer with no IPv6 loopback holds nothing at `[::1]`
- Replacement takes its part's kept port unchecked, since stop first deletes the old container, freeing that port, before the new one starts
- Where either bind fails, `docker` draws a new port, the record keeps it, and `up` names the replaced port
- Start Docker refuses with status 500 and `Bind for <address>:<port> failed: port is already allocated` names that loopback port
- Engine removes the container that refused start left created, and where every failure of a start is such a port the record keeps, draws again
- Each port so refused is never drawn again in that start, even where its bind then passes, so the draws end
- `up` names each replaced port once, from the port its part held before that start to the one it holds now
- Docker in the guest accepts a published port another process of the Mac holds, and the Mac's own listener then answers it
- `std`'s bind on `127.0.0.1` misses a `[::1]` holder that `localhost` reaches first
- Guest's forwarder leaves one warning in `ha.stderr.log` as the only trace of a held port, and retries no forward

Reaching this computer from a container:
- Engine adds `host.docker.internal` at the default bridge's IPv4 gateway to every container of `local` on Linux
- Docker's `host-gateway` also names the bridge's IPv6 gateway where the bridge has one, and a client trying it first fails against an app bound on IPv4
- On a Mac the guest's file maps `host.docker.internal` to `host.lima.internal` through `hostResolver.hosts`, as Lima's `docker-rootful` template does
- Docker's `host-gateway` inside a Lima guest names the guest itself, so on a Mac the name comes from Lima's resolver
- App run by `exec` that a container reaches binds `0.0.0.0` on Linux, where a loopback bind is reached from no container
- On a Mac a container reaches a listener on `127.0.0.1` as one on `0.0.0.0`

## [04]-[SANDBOXES]

- Sandbox is an application container with a lifetime and no environment, made from one part or one image
- `zirbana sandbox <part or image>` and the declaring package's `sandbox(part, { lifetime, on })` make one, each answering its connection values
- Its lifetime is `expiring('1d', { renew: 'activity' })` unless its maker states another, so a forgotten trial ends within a day and one in use renews
- `end: 'pause'` of its lifetime pauses it at its deadline and keeps it for a wake, E2B's pause as an end
- `pool` rows of `local` and of an environment keep paused sandboxes ready, which an act takes in place of a create
- It runs on this computer unless `on` names a machine
- Sandbox has no environment, so no `scheduling` reaches it: on a cluster's machine it runs in Docker, which that node's baseline holds beside K3s
- That Docker's containerd is its own, so no Pod or kubelet of the node meets a sandbox, and Docker's install there changes no K3s setting
- Sandbox with `on` reaches its machine by the address and host keys its backend's state holds, read as an act by name reads them
- Sandbox on this computer reads no definition and no state, and no sandbox writes state of its own
- Sandbox with `on` returns connection values that `zirbana connect` reaches through an SSH forward it holds while it runs
- `connect` finds a sandbox by its name on this computer's Docker and on each machine of the definition
- Machine's loopback is closed to a caller on another computer, and no part is exposed on a public address

Every sandbox runs under gVisor's `runsc`, a kernel in user space between its program and the host's, since a sandbox runs what no row vouches for (a trial image, code a model wrote):
- `runsc` is Docker's runtime `runsc`, so Docker stays the one engine and a sandbox keeps its ports, networks, labels, lifetime, and pause
- It runs with no `/dev/kvm`, where a microVM monitor (Firecracker, Kata, libkrun) needs one
- Apple's Virtualization framework gives a guest nested virtualization on M3 and later alone, and rented machines with none expose no `/dev/kvm`
- Sandboxes so take gVisor, which holds on every computer the engine serves, where a microVM holds on some alone
- Release archive of gVisor is pinned by release and published SHA-512, holding `runsc`, `containerd-shim-runsc-v1`, and `gvisor-bin/`
- Daemons the engine installed name runtime `runsc` at `/usr/local/bin/runsc` in their `daemon.json`, the guest's, a machine's, and a Linux computer's alike
- Daemon the engine found in place whose `/info` lists no runtime `runsc` refuses a sandbox at planning, naming that daemon and the runtime entry it lacks
- Runtime by the shim's name, `io.containerd.runsc.v1` with no `daemon.json` entry, starts a long-running server and loses a short program's output and its `exec`
- Runtime `runsc` runs the runc shim over `runsc`, which keeps output, exit codes, `exec`, and PostgreSQL's start alike
- Fixtures and development parts run under `runc`, since they run the declared parts production runs

## [05]-[SESSION_PROCESS]

One detached engine process per user owns the cleanup of every fixture and ephemeral thing, outside its caller's process tree, since a cleanup owner inside the tree dies with it. Docker's `AutoRemove` and housekeeping stand behind it.

Socket and protocol:
- Process listens on `session/<engine version>.sock` of the user's engine folder, keyed by `CARGO_PKG_VERSION`
- Each release speaks its own protocol, so each version has its own process
- It speaks JSON-RPC 2.0 one message per line, typed by `jsonrpsee-types` and framed by `tokio-util`'s `LinesCodec` with a limit of 1 MiB
- Line codec is the form rmcp and the engine's stdio adapter already speak
- Its one method is `hold`, with `{ "label": <text> }`, answered with that label once held; an empty label is refused as invalid params
- `hold` and its answer are types of `document` in the interface description, so the generated attach records share them
- It checks no peer credential: its socket sits in the user's own folder, and no handshake gate enters code
- Session label and the counts per label sit in `session`, which the binary's `serve` and `attach` call

Only the engine connects to the process:
- Declaring package starts `zirbana session attach` as a child and speaks the same JSON lines over its standard input and output
- That child holds the socket connection for the test process, and a killed test process group takes the child with it, closing the connection
- Socket path, the start of the process, and its key are written once, in the engine

Start:
- `attach` starts the process by running its own binary again as `zirbana session serve`, with null standard input and its output a pipe
- `serve` calls `rustix::process::setsid` before anything else, a safe function that needs no `unsafe` code and no unstable feature
- `serve` then raises its soft limit of open files to its hard limit, since it inherits its starter's, 256 on a Mac, and a refused accept ends it
- `serve` appends its report to `logs/session.log` of the engine folder, since a process with null streams reports to a file alone
- Null streams keep a caller's pipe from waiting on the process
- `serve` takes an exclusive lock on `session/<engine version>.lock` through std's `File::try_lock`, which takes `flock` with no crate
- It then reaches Docker at the engine's endpoint, removes a stale socket file, binds, and writes one JSON-RPC line to its pipe
- Ryuk pings Docker before it listens, so a socket that binds always serves
- That line is `listening` once it binds, or the error that stopped it, a lock another `serve` holds among them
- `attach` holds `session/<engine version>.sock.lock` shared through std's `File::lock_shared` from its connect until its hold's answer
- Socket absent or refusing, `attach` takes that lock exclusive, connects again, and else starts `serve`, reading its one line
- Connection closed before its answer fails `attach`, `up`, and `exec`, since no `serve` exits while a caller holds the socket's lock
- Idle, `serve` waits on that lock exclusive through `File::lock`, and exits once it holds it while still idle
- So no `serve` exits while a caller is between its connect and its answer, and a refused wait asks no second try
- Connection the kernel queued and `serve` never accepted would close unanswered at an exit, and macOS shuts down no listening socket
- `serve` removes its socket file before it exits idle, since a killed process leaves its file and dropping a listener unlinks nothing
- Test processes of one run start at once, the socket's lock lets one of them start `serve`, and the process lock keeps one `serve` per version

Session labels:
- Fixture's label is the SHA-256 in hex of `<pid>:<start>:<pgid>` in decimal
- `<pid>` is the test runner's process id, the runner being the parent of the process that starts `attach`, read with `sysinfo`
- `<start>` is the runner's start time in seconds since the epoch, which keeps a reused process id from joining an old session
- `<pgid>` is the process group of `attach`, read by `rustix::process::getpgrp`
- On Linux the hash also takes the inode of `/proc/self/ns/pid`, so runs in separate PID namespaces never share a label
- Parent joins the test processes of one run, and separates each run of a runner with workers
- Group separates each run a shell under job control starts
- `up` and `exec` hold `<backend>.local`, so an `exec` joins the parts an `up` of its backend holds
- No `exec` can derive a hash of `up`'s own process, and a hash per process would end an `exec`'s parts with the `up` beside it

Waits:
- Process removes a label's objects 10 seconds after that label's last connection closes
- It exits 60 seconds after it holds no label and runs no removal, counted from its start where it never held one, once it holds its socket's lock
- Both waits are Ryuk's, and a test runner that restarts a worker between files keeps its server
- `serve` takes them as its hidden `--due` and `--idle`, `10s` and `1m` by default, which a test of the process sets to `0s`
- `attach` reads its input under a 1 MiB line limit, answering a longer line `-32007` and a line that is no UTF-8 `-32700`
- Label falls due once: `serve` starts a removal for each label `Counts::due` lists, and the label stays listed as removing until it ends
- `due` lists a label again only after a later close, as Ryuk prunes once, and a removal can run past one wait of `serve`
- Hold of a label whose removal runs raises its count at once and is answered only when that removal ends
- Connection sends its close only after each of its holds was answered, so no close passes its own hold
- `attach` creates objects only after its answer, so no object made under the new hold is listed by the old removal
- Ryuk instead closes a connection reaching it once its prune starts with no `ACK`, and leaves the next try to its client
- Ryuk's prune filters objects by creation time, where `serve` answers a hold during a removal once it ends
- `serve` and `attach` share one folder, so a lock orders an exit after every connect where Ryuk, reached over TCP, needs its client's retry
- Waits run on the monotonic clock: `Counts` takes `std::time::Instant`, and `serve` sleeps until `tokio::time::Instant::from_std` of it
- That clock is `CLOCK_UPTIME_RAW` on a Mac and `CLOCK_MONOTONIC` on Linux, and both stop while the computer sleeps, so neither wait counts time asleep
- Wall clock that steps would end or stretch the waits, and jiff's `Timestamp::now` reads `SystemTime`, which is not monotonic
- `Counts::next` gives the earliest instant a label falls due or the process falls idle, or none while every label is held or removing
- `serve` waits on the listener, each connection, each removal's end, and a sleep until that instant, reading it again after every event
- One instant derived from the counts replaces a poll and a timer per label, as Ryuk resets its one ticker at each change of its count

Removal:
- Process creates nothing and removes by its session label, its engine's version label, and its own folder's `zirbana.folder`
- Containers go by force with their anonymous volumes, then networks, then volumes, each object tried whatever another answered
- Each object is removed once, a container Docker already removes is awaited and removed again, and housekeeping takes what is left
- Network or volume a container still held is free once that container's removal ends, so no removal is tried again
- `attach`, `up`, and `exec` create each object with `zirbana.session`, `zirbana.engine`, and `zirbana.folder`, after they hold their connection
- Caller that holds its connection before it creates leaves no object outside a count
- Version label keeps one engine's session process from removing what another engine's holds under one session label
- Folder label keeps a session process of one engine folder, another user's or the system's, from removing another folder's objects on one Docker
