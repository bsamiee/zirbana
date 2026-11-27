# [REACHABILITY]

Facts on what each consumer of this product must reach, from where, in each place it runs, read on 2026-11-24 so that readiness by `{ http }` and `{ tcp }` is weighed beside every other need to reach a container. It holds the spec lines that bind reaching, trials run under Colima and inside its Linux guest, how Colima, Lima, and Docker route a connection, how seven peers give a host process and a container each an address for one part, seven consumers worked as cases, and six candidate arrangements set against each case with what breaks under each. Mechanisms of probing themselves belong to `research/ready-probes.md`. Files read: `CLAUDE.md`, `BRIEF.md`, `SHAPE.md`, and `STANDARD.md` whole, `DESIGN.md` sections 05, 06.3 to 06.6, 07, 08.2, 09.2, 09.3, 11, 12, and 16, `research/parts.md` whole, `research/this-computer.md` sections 05, 11, and 12, `research/environment.md` sections 03.5, 03.6, and 04, and `crates/types/src/keep.rs` at `HEAD`. Nothing of `parts.md` sections 08 to 10 is repeated: this file confirms and extends them.

Citations take these forms:
- `FILE:line` cites a spec, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`
- `run` is a trial on 2026-11-24 on a Mac under Colima 0.10.3 (`vz`, 4 CPUs, 6 GiB, `portForwarder: ssh`, `network.address: false`) with Docker Engine 29.5.2 at API 1.54, using `traefik/whoami:v1.11` (an image with no shell), `curlimages/curl:8.17.0`, and `valkey/valkey:9.2.0`
- `run-guest` is the same trial inside Colima's guest, Ubuntu 24.04.4 on kernel 6.8.0, a Linux host that runs `dockerd` as a Linux developer computer and a machine do
- `colima` is `abiosoft/colima@v0.10.3`, `lima` is `lima-vm/lima@v2.3.0`, `moby` is `moby/moby@docker-v29.10.0`, `compose` is `docker/compose@v5.8.0`
- `A` is `microsoft/aspire@v17.0.0:src/` and `D` is `microsoft/dcp@v0.27.5:`, the newest of each; DCP's cited files equal 0.27.3 but for its tunnel controller
- `tc-go` is `testcontainers/testcontainers-go@v0.45.0`, `tc-node` is `testcontainers-node@v12.2.2`, `tc-rs` is `testcontainers-rs@0.28.0`
- `sb` is `supabase/cli@v4.0.0-next.49:apps/cli/src/`, a prerelease of 2026-11-24, whose cited lines equal the newest stable `v3.3.0` of 2026-11-23 but for `start.handler.ts`, one to three lines lower there
- `enc` is `encoredev/encore@v1.58.10`, `ddev` is `ddev/ddev@v1.25.6`, `kamal` is `basecamp/kamal@v2.12.0`, `kp` is `basecamp/kamal-proxy` at tag `v0.10.3` (2026-11-16, no GitHub release)
- `traefik` is `traefik/traefik@v3.8.0` (2026-11-23), `k8s` is `kubernetes/kubernetes@v1.38.0-beta.0`, whose cited lines equal `v1.37.2`, `russh` is `russh@0.65.4`, and `docs` is `docker/docs@81ece3a0a0`

This file records facts and decides nothing: no row picks an arrangement, closes a gap, or proposes a type.

## [01]-[PROMISES]

Spec lines a way of reaching a part or a container must keep:

| [INDEX] | [PROMISE]                                                                                                                                                   | [SOURCE]                  |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------ |
|  [01]   | One declaration runs unchanged on a Mac and on Linux, with no configuration per computer                                                                    | BRIEF:53, 180             |
|  [02]   | Nothing an agent does needs knowledge of keys, addresses, or paths; acts take a name                                                                        | BRIEF:27, SHAPE:364       |
|  [03]   | A consuming repository holds no per-computer setting and no `.env` file                                                                                     | SHAPE:742, 381            |
|  [04]   | Connection values reach a process as `ZIRBANA_<KEY>_<PROPERTY>`, `HOST` and `PORT` among a `postgres` request's                                             | SHAPE:405, 409            |
|  [05]   | Any language reads those variables with no library                                                                                                          | SHAPE:410                 |
|  [06]   | `up` starts parts in Docker and runs apps through `exec` on this computer with no image                                                                     | SHAPE:382, 713-717        |
|  [07]   | `exec <app>` runs a command on this computer with that app's connection values set                                                                          | SHAPE:381                 |
|  [08]   | A fixture is the declared part, from the same image, for one scope; a killed test leaves nothing                                                            | SHAPE:540, 547            |
|  [09]   | Containers on one machine reach an instance over TCP with SCRAM on a Docker network                                                                         | DESIGN 06.6 [04]          |
|  [10]   | Containers on two machines reach each other at the private network address, which the baseline binds                                                        | DESIGN 07.2               |
|  [11]   | Parts are not exposed on a public address, so cross-machine placement without a private network is refused                                                  | DESIGN 07.2, 16 [44]      |
|  [12]   | The engine derives each endpoint, and a feature one guest system lacks fails planning with that system named                                                | DESIGN 07.1               |
|  [13]   | One container declaration runs unchanged on Linux, under Colima, and on a deployed machine                                                                  | DESIGN 07.1               |
|  [14]   | One SSH connection per machine carries everything the engine does there                                                                                     | DESIGN 07.2               |
|  [15]   | `ready` is a start gate at apply, and `{ http }` and `{ tcp }` are probed by a helper container the engine runs in the probed container's network namespace | DESIGN 08.2 [04], 16 [47] |
|  [16]   | No continuous liveness probe: the engine is no resident watcher                                                                                             | DESIGN 08.2               |
|  [17]   | A release starts beside the old with no published port, gates on health, switches the route, drains, stops                                                  | DESIGN 09.3               |
|  [18]   | Stop-first applies to a process that holds a host port                                                                                                      | DESIGN 09.3               |
|  [19]   | A sandbox takes a part or an image, returns connection values, runs here unless `on` names a machine                                                        | DESIGN 11                 |
|  [20]   | Readiness is a `ready` value a member states, one start gate for a part and a container                                                                     | DESIGN 16 [107]           |
|  [21]   | `{ tcp }` is "Ready once a port accepts a connection", and `{ http }` holds a path with an optional port                                                    | `keep.rs:140`, `:165-173` |

## [02]-[TRIALS]

Each trial on one container with no published port unless a row says otherwise:

| [INDEX] | [FROM]                      | [TO]                                                                   | [RESULT]                                                         | [SOURCE]  |
| :-----: | :-------------------------- | :--------------------------------------------------------------------- | :--------------------------------------------------------------- | :-------- |
|  [01]   | Mac                         | Container address `172.18.0.2:80`                                      | Timeout                                                          | run       |
|  [02]   | Linux host                  | Container address, same network                                        | 200                                                              | run-guest |
|  [03]   | Helper on the network       | `http://<name>/health` by Docker DNS                                   | 200, 0.25 s for `docker run --rm`                                | run       |
|  [04]   | Helper in the namespace     | `--network container:<id>`, `http://127.0.0.1:80`                      | 200, 0.15 s, with a shell-less target                            | run       |
|  [05]   | Mac through SSH             | `ssh -F <colima ssh_config> -W 172.18.0.2:80 colima`                   | `HTTP/1.0 200 OK`, 0.01 s over Lima's control socket             | run       |
|  [06]   | Mac, `-p 127.0.0.1::80`     | `127.0.0.1:<port>`                                                     | 200; the Mac listener is `ssh` on `127.0.0.1` alone              | run       |
|  [07]   | Mac, `-p 80`                | Mac's LAN address `:<port>`                                            | 200: Lima binds `*:<port>` on the Mac, open to the LAN           | run       |
|  [08]   | Mac, published loopback     | Same port from the LAN address                                         | No answer                                                        | run       |
|  [09]   | Mac, after `docker run`     | Published port, polled every 50 ms                                     | First answer after 0.40, 0.49, and 0.57 s                        | run       |
|  [10]   | Second container            | Same fixed `127.0.0.1:18080`                                           | `Bind for 127.0.0.1:18080 failed: port is already allocated`     | run       |
|  [11]   | Mac process holds `:18090`  | Container published on `127.0.0.1:18090`                               | Container runs; the Mac's own server answers that port           | run       |
|  [12]   | Same, Mac process stopped   | `127.0.0.1:18090`                                                      | Nothing answers; no forward is retried                           | run       |
|  [13]   | Mac, nothing listens        | TCP connect to a published port                                        | Connect succeeds, then an empty read                             | run       |
|  [14]   | Linux host, nothing listens | TCP connect to the published loopback port                             | Connect succeeds through `docker-proxy`, then an empty read      | run-guest |
|  [15]   | Linux host, nothing listens | Container address                                                      | `Connection refused`                                             | run-guest |
|  [16]   | Helper in namespace, idle   | `nc -z 127.0.0.1 8080`                                                 | Exit 1                                                           | run       |
|  [17]   | SSH channel, idle port      | `-W <address>:8080`                                                    | `Session open refused by peer`                                   | run       |
|  [18]   | Mac, HTTP, idle port        | `curl` to the published port                                           | Exit 52, empty reply                                             | run       |
|  [19]   | Valkey `--bind 127.0.0.1`   | Published port, network alias, namespace helper                        | No reply, no reply, `+PONG`                                      | run       |
|  [20]   | Mac                         | `[::1]:<port>` of a port published on `127.0.0.1` or `[::]`            | Refused; Node 26 resolves `localhost` to `::1` first, falls back | run       |
|  [21]   | Two networks                | Alias `postgres` on each, read from a helper on each                   | Each helper reaches its own network's container                  | run       |
|  [22]   | Second container            | Same container name                                                    | `Conflict. The container name ... is already in use`             | run       |
|  [23]   | Container                   | Mac process on `127.0.0.1` and on `0.0.0.0`, by `host.docker.internal` | 200 for both, with no `--add-host`                               | run       |
|  [24]   | Container                   | Linux host process on `127.0.0.1`, by bridge gateway                   | Timeout; on `0.0.0.0`, 200                                       | run-guest |
|  [25]   | Published port              | `docker network disconnect bridge <c>`                                 | Port stops answering; reconnecting restores it                   | run       |
|  [26]   | Container, IPv6 network     | Linux host process on `0.0.0.0`, by `host-gateway`                     | Both families in `/etc/hosts`; a first-address client fails      | run-guest |

- A TCP connect through a published port proves the forwarder alone, on a Mac and on Linux alike (rows [13], [14]); the container's own address and its namespace refuse a port nothing holds (rows [15] to [17])
- A process that binds loopback inside its container answers a namespace helper alone (row [19])

## [03]-[ROUTING]

How Colima, Lima, and Docker carry a connection, read from source:

| [INDEX] | [SUBJECT]         | [FACT]                                                                                                                                        | [SOURCE]                                                                   |
| :-----: | :---------------- | :-------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | Forward rules     | A guest listener on `0.0.0.0` is forwarded to the Mac's `0.0.0.0`, and one on `127.0.0.1` to the Mac's `127.0.0.1`, TCP and UDP               | `colima environment/vm/lima/yaml.go:278-322`                               |
|  [02]   | No IPv6 rule      | Every rule names an IPv4 address                                                                                                              | `colima environment/vm/lima/yaml.go:278-322`                               |
|  [03]   | Forwarder choice  | `--port-forwarder` takes `ssh` (default), `grpc`, or `none`                                                                                   | `colima cmd/start.go:200`                                                  |
|  [04]   | Reachable address | `--network-address` is off by default "due to root privilege and slower startup time", and macOS alone                                        | `colima cmd/start.go:213`, `docs/FAQ.md:409-419`                           |
|  [05]   | Host alias        | `host.docker.internal` is a host-resolver entry for `host.lima.internal`, `192.168.5.2`                                                       | `colima environment/vm/lima/yaml.go:86-87`                                 |
|  [06]   | Host gateway      | Colima starts `dockerd --host-gateway-ip=<guest's gateway>`, so `host-gateway` names the Mac                                                  | `colima environment/container/docker/daemon.go:106-136`                    |
|  [07]   | Gateway address   | `--gateway-address` defaults to `192.168.5.2`                                                                                                 | `colima cmd/start.go:235`                                                  |
|  [08]   | Folder            | `~/.colima` when it exists, else `$XDG_CONFIG_HOME/colima` when that is set                                                                   | `colima config/files.go:69-83`                                             |
|  [09]   | Forward failure   | A failed `ssh -O forward` logs "failed to set up forwarding tcp port %d (negligible if already forwarded)" and goes on                        | `lima pkg/hostagent/port.go:162-164`                                       |
|  [10]   | Port discovery    | The guest agent polls listeners every 3 s, joined with an eBPF ticker on bind events where one loads                                          | `lima cmd/lima-guestagent/daemon_linux.go:57, 98-106`                      |
|  [11]   | Unpublished ports | A bridge network drops forwarded traffic to a port no rule accepts, against "remote hosts that can route directly to the container's address" | `moby .../internal/iptabler/network.go:263-273`                            |
|  [12]   | Gateway modes     | `nat`, `nat-unprotected`, and `routed` per network                                                                                            | `moby daemon/libnetwork/drivers/bridge/bridge_linux.go:190-191`            |
|  [13]   | Loopback publish  | A port published on `127.0.0.1` gets a rule that drops remote connections to it                                                               | `moby .../internal/iptabler/port.go:187-220`                               |
|  [14]   | Rootless          | A container's address "is not reachable from the host without `nsenter`-ing into the network namespace"                                       | `docs content/manuals/engine/security/rootless/troubleshoot.md:81`         |
|  [15]   | Firewalls         | Published ports are diverted before ufw's `INPUT` and `OUTPUT` chains                                                                         | `docs content/manuals/engine/network/packet-filtering-firewalls.md:90-100` |
|  [16]   | SSH channels      | `russh` opens `direct-tcpip` and `direct-streamlocal` channels and asks for a remote forward                                                  | `russh src/client/mod.rs:888, 913, 935`                                    |
|  [17]   | Guest sshd        | `allowtcpforwarding yes`, `allowstreamlocalforwarding yes`                                                                                    | run-guest, `sshd -T`                                                       |
|  [18]   | Random host ports | Taken from `32768-60999`, the guest's `ip_local_port_range`                                                                                   | run-guest                                                                  |

## [04]-[PEERS]

How each peer gives a host process and a container an address for one part, and from where it decides readiness.

### [04.1]-[ADDRESSES]

| [INDEX] | [PEER]         | [PUBLISHED_ON]                                                 | [HOST_PROCESS_GETS]                                                 | [CONTAINER_GETS]                                                   | [SOURCE]                                                                                             |
| :-----: | :------------- | :------------------------------------------------------------- | :------------------------------------------------------------------ | :----------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Aspire         | `127.0.0.1`, random port, behind a DCP proxy unless persistent | `localhost:<proxy or host port>`                                    | `<name>.dev.internal:<container port>`                             | `D internal/docker/cli_orchestrator.go:588-594`, `A Aspire.Hosting/Dcp/DcpModelUtilities.cs:209-247` |
|  [02]   | Testcontainers | All interfaces, `HostPort: "0"`                                | `localhost`, or the gateway inside a container, and the mapped port | A network alias it states                                          | `tc-go lifecycle.go:635`, `docker.go:1621-1663`, `tc-rs testcontainers/src/core/client.rs:703-738`   |
|  [03]   | Compose        | As written: no address means all interfaces                    | What `docker compose port` prints                                   | `<project>-<service>-<n>` and the service name                     | `compose pkg/compose/create.go:548-552, 1015-1036`                                                   |
|  [04]   | Supabase CLI   | All interfaces, fixed `54322` from `[db] port`                 | `postgresql://…@127.0.0.1:54322/postgres`                           | `supabase_db_<project>:5432`, aliases `db`, `db.supabase.internal` | `sb command-internal/local-config-values.ts:597`, `db-bootstrap/internal-db-connection.ts:41-43`     |
|  [05]   | Encore         | Random port, read back and pinned to `127.0.0.1`               | `localhost:9500`, a daemon proxy that picks a cluster by password   | No container consumer: the app runs on the host                    | `enc cli/daemon/sqldb/docker/docker.go:132-143, 252-263`, `cli/daemon/run/infra/infra.go:338-359`    |
|  [06]   | DDEV           | `127.0.0.1`, `host_db_port` or random                          | `ddev describe`: `<dockerIP>:<published>`                           | `db:5432`, as `PGHOST=db`                                          | `ddev pkg/ddevapp/app_compose_template.yaml:41-42, 253-256`, `cmd/ddev/cmd/describe.go:155-171`      |
|  [07]   | Kamal          | `port` as written, docs show `127.0.0.1:3306:3306`             | None: no process runs off a container                               | `<service>-<accessory>` on network `kamal`                         | `kamal lib/kamal/configuration/accessory.rb:38-42`, `docs/accessory.yml:69-72`, `commands/app.rb:21` |

- Aspire picks the address by consumer: a container's default network is `aspire-container-network` and every other resource's is `localhost` (`A Aspire.Hosting/ApplicationModel/ResourceExtensions.cs:576-579`)
- Aspire's Postgres gives `Host`, `Port`, `Username`, `Password`, `Uri`, and a JDBC string, with one name per property and a value per consumer (`microsoft/aspire@v17.0.0:src/Aspire.Hosting.PostgreSQL/PostgresServerResource.cs:172-180`)
- A container reaching a host project gets `aspire.dev.internal:<tunnel port>`, a TCP tunnel on by default; without it Aspire's comment says host endpoints "really only work for Docker Desktop" (`A Aspire.Hosting/Dcp/DcpModelUtilities.cs:259-260, 325`)
- Encore's deployed app reads `ENCORE_INFRA_CONFIG_PATH`, so the same code reads another address per environment (`enc cli/daemon/export/export.go:208-209`)
- Encore and Supabase rewrite `localhost` to `host.docker.internal` for a tool container on a Mac (`enc cli/cmd/encore/db.go:150-162`, `sb command-internal/postgres-client.run.ts:23-31`)
- DDEV sets `host.docker.internal` to `192.168.5.2` under Colima, to `host-gateway` on Linux, and to RootlessKit's address under rootless Docker (`ddev pkg/dockerutil/host_docker_internal.go:65-69, 132-143`)
- Testcontainers exposes host ports to a container through an `sshd` sidecar at `host.testcontainers.internal` (`tc-go port_forwarding.go:23-28`, `tc-rs testcontainers/src/core/containers/host.rs:29`)

### [04.2]-[CONCURRENCY]

| [INDEX] | [PEER]         | [TWO_AT_ONCE]                                                                                                         | [SOURCE]                                                                                                         |
| :-----: | :------------- | :-------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Aspire         | Network `aspire-session-network-<random>-<app>`, a random name suffix, ports reserved process-wide                    | `A Aspire.Hosting/Dcp/ContainerNetworkEndpointProvisioner.cs:112-128`, `ProxylessEndpointPortAllocator.cs:31-37` |
|  [02]   | Aspire         | A persistent container's port is saved in user secrets and reused                                                     | `A Aspire.Hosting/Dcp/DcpExecutor.cs:862-873, 892-922`                                                           |
|  [03]   | Supabase CLI   | A fixed port fails on Docker's `port is already allocated`, and the CLI suggests `supabase stop` on the other project | `sb db-bootstrap/container-lifecycle.ts:176-194`                                                                 |
|  [04]   | Encore         | One daemon per user holds port 9500; each cluster has its own random port                                             | `enc cli/cmd/encore/daemon/daemon.go:618-644`, `docker.go:333-360`                                               |
|  [05]   | DDEV           | A stated `host_db_port` is reserved across projects, and a busy router port takes a recorded substitute               | `ddev pkg/globalconfig/global_config.go:1019-1024`, `pkg/ddevapp/router.go:905-960`                              |
|  [06]   | Testcontainers | Random ports and one reaper per session                                                                               | `tc-go lifecycle.go:635`                                                                                         |

### [04.3]-[READINESS]

| [INDEX] | [PEER]         | [PROBE_FROM]                                                                                                             | [THROUGH]                                              | [SOURCE]                                                                                                |
| :-----: | :------------- | :----------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | Aspire         | The AppHost process: `WithHttpHealthCheck`, Npgsql and Redis checks                                                      | The host address, every 1 s while unhealthy            | `A Aspire.Hosting/ResourceBuilderExtensions.cs:3227-3236`, `Health/ResourceHealthCheckService.cs:19-20` |
|  [02]   | Testcontainers | The test process dials, then an `exec` of `/bin/sh` reads `/proc/net/tcp`                                                | Mapped port, and inside; with no shell, the dial alone | `tc-go wait/host_port.go:231-243, 256-280, 327-331`                                                     |
|  [03]   | Testcontainers | HTTP strategy                                                                                                            | `target.Host` and the mapped port                      | `tc-go wait/http.go:184, 235-246`                                                                       |
|  [04]   | Compose        | Docker `HEALTHCHECK` state, read by `ContainerInspect`                                                                   | Inside the image                                       | `compose pkg/compose/dependency_wait.go:280-311`                                                        |
|  [05]   | Supabase CLI   | A PostgreSQL connect from the CLI, since `HEALTHCHECK` "needs `docker exec`, which nested or sandboxed Docker cannot do" | Published port, every 500 ms                           | `sb db-bootstrap/start-database.ts:211-224`, `health-check.ts:539-623`                                  |
|  [06]   | Encore         | `pgx.Connect` from the daemon every 250 ms for 30 s, after the port appears                                              | Published port                                         | `enc cli/daemon/sqldb/docker/docker.go:59-115`                                                          |
|  [07]   | DDEV           | `/healthcheck.sh` running `pg_isready` inside, polled every 500 ms                                                       | Inside the image                                       | `ddev pkg/ddevapp/healthcheck/db/postgres/healthcheck.sh:14-27`, `pkg/dockerutil/containers.go:449-506` |
|  [08]   | Kamal          | `kamal-proxy` inside its container, on network `kamal`, to `<container>:<app_port><path>`                                | Container address on a shared network                  | `kamal lib/kamal/configuration/proxy.rb:97-98`, `kp internal/server/target.go:218-231, 485-490`         |
|  [09]   | Kamal          | A role with no proxy waits on `{{.State.Health.Status}}`, else `running`                                                 | Inside the image                                       | `kamal lib/kamal/cli/app/boot.rb:54-59`, `lib/kamal/commands/base.rb:5`                                 |
|  [10]   | Traefik        | Each server starts healthy, and a ticker then checks it                                                                  | Traefik's container to the server URL                  | `traefik pkg/healthcheck/healthcheck.go:109-115, 133-136`                                               |
|  [11]   | Kubernetes     | The kubelet sends `httpGet`, `tcpSocket`, and `grpc` probes to the pod address                                           | The node's network into the pod                        | `k8s pkg/kubelet/prober/prober.go:161-162, 182-196`                                                     |

- Supabase and Encore probe through a published port with a protocol handshake, where a bare connect passes through the forwarder (section 02 [13], [14])
- Traefik records a server's state in `serverStatus` of its runtime service, keyed by server URL (`traefik pkg/config/runtime/runtime_http.go:176-185`)

## [05]-[CASES]

Seven consumers, each with the definition it writes and what must reach what.

### [05.1]-[DEVELOPER_SESSION]

A developer runs `zirbana up`, then `zirbana exec portfolio -- node dist/server.js`, with the app of SHAPE:171-181: `db: postgres(...)`, `files: bucket()`, `cache: cache()`, `events: stream()`, `jobs: queue()`, and `web` on `port: 3000`.

| [INDEX] | [FROM]                          | [TO]                                                                              | [ON_A_MAC]                                                    | [ON_LINUX]                                          |
| :-----: | :------------------------------ | :-------------------------------------------------------------------------------- | :------------------------------------------------------------ | :-------------------------------------------------- |
|  [01]   | App process on this computer    | PostgreSQL direct and pooled, Valkey twice, SeaweedFS S3, the queue on PostgreSQL | Published loopback ports alone (02 [01], [06])                | Container address or a published port (02 [02])     |
|  [02]   | Engine, at `up`                 | Each part's readiness, and each share's procedure                                 | Published port, SSH channel, or helper                        | Any of the four                                     |
|  [03]   | A browser on this computer      | `web` on port 3000                                                                | The app's own listener, no Docker                             | The same                                            |
|  [04]   | A declared container of `local` | An app process run by `exec`                                                      | `host.docker.internal` reaches even a loopback bind (02 [23]) | Needs `host-gateway` and a `0.0.0.0` bind (02 [24]) |
|  [05]   | A declared container of `local` | A part, through its `env` (SHAPE:277)                                             | Network alias                                                 | Network alias                                       |

- Values reaching the app: `ZIRBANA_DB_HOST`, `ZIRBANA_DB_PORT`, `ZIRBANA_DB_URL`, `ZIRBANA_DB_POOL_URL`, `ZIRBANA_CACHE_*`, `ZIRBANA_FILES_BUCKET`, and `ZIRBANA_EVENTS_URL` and `ZIRBANA_JOBS_URL` with `STORE` and `NAME` (SHAPE:405-409, 465)
- A container of `local` reading the same part takes another `HOST` and `PORT` than the app process (parts.md 10 [01], Aspire 04.1 [01])
- Two apps with `port: 3000` under one `up`, or two sessions of one backend, bind one host port twice; no spec line states how an app process learns its port (SHAPE:178, 405-409)

### [05.2]-[TEST_FIXTURES]

A test calls `await using db = await fixture(postgres())` and `await fixture(fixtures.db, { instance: 'own' })` (SHAPE:527, 536-537).

| [INDEX] | [PLACE]                         | [TEST_PROCESS_REACHES]                      | [FACT]                                                                                       |
| :-----: | :------------------------------ | :------------------------------------------ | :------------------------------------------------------------------------------------------- |
|  [01]   | Mac laptop                      | Fixture server, from the test's own process | Published loopback port alone (02 [01])                                                      |
|  [02]   | Linux laptop, CI runner         | The same                                    | Container address and published port both answer (02 [02])                                   |
|  [03]   | Test process inside a container | The same                                    | Testcontainers swaps `localhost` for the network gateway there (`tc-go docker.go:1644-1656`) |
|  [04]   | Rootless Docker on Linux        | The same                                    | Container address unreachable from the host (03 [14])                                        |
|  [05]   | Any, `instance: 'own'`          | A container the test stops or cuts off      | Disconnecting a network removes its published port (02 [25])                                 |

- A run spread over test processes holds one server per run, so every process reaches one address (SHAPE:544, parts.md 09 [10])
- The session process starts and removes fixtures (DESIGN 12), and a fixture's readiness is decided before `fixture` returns
- Two test runs at once, from two repositories or two terminals, each start a server (DESIGN 12 [03])

### [05.3]-[CONTAINER_WITHOUT_SHELL]

`container('search', { image: '<image>', keep: { restart: 'always', ready: { http: '/health' } } })` in `local` (SHAPE:256-257), where the image holds no shell and no HTTP client, as `traefik/whoami` holds none (02 [04]).

- An exec probe cannot run: `exec: "/bin/sh": stat /bin/sh: no such file or directory` (run)
- The probe states no port, and a container row holds none (`environment.md` 03.6); the image's `EXPOSE 80` is the one port the image names (run)
- A namespace helper reaches it at `127.0.0.1:<port>`, even a loopback bind (02 [04], [19])
- A published port needs a port to publish and a `0.0.0.0` bind inside the image (02 [19])
- Nothing else reaches a container with no published port on a Mac, and nothing on any computer reaches a loopback bind but its namespace

### [05.4]-[DAEMON_PROBE]

`daemon('exporter', { command: ['exporter'], binary: file('./bin/exporter'), keep: { restart: 'always', ready: { http: ':9100/metrics', within: '30s' } } })` (SHAPE:254-255).

- A daemon runs under launchd or systemd on the host, outside Docker (SHAPE:268), so the probe goes to `127.0.0.1:9100` of that host
- In `local` the engine runs on that host; on a machine the probe crosses the one SSH connection as a `direct-tcpip` channel to `127.0.0.1:9100` there (03 [16], [17], DESIGN 07.2)
- A daemon probe states its port in the value (`keep.rs:165-173`); `{ http: '/health' }` on a daemon names no port, and a daemon has no port field (SHAPE:270-271)
- Colima plays no part, since a daemon of `local` on a Mac runs on macOS

### [05.5]-[RELEASE_ON_A_MACHINE]

An app release on machine `web` behind Traefik, gated on health, with `instance(postgres, 'main', { on: box })` on a second machine over `tailscale.tailnet()` (SHAPE:291-294).

| [INDEX] | [FROM]                   | [TO]                                      | [FACT]                                                                                        |
| :-----: | :----------------------- | :---------------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | Engine on a laptop or CI | New release, before the switch            | Through the SSH connection: a channel to the container address, a helper, or a published port |
|  [02]   | Traefik on `web`         | Each release                              | Container address on a shared network, as `kamal-proxy` reaches its target (04.3 [08])        |
|  [03]   | App container on `web`   | PostgreSQL on `box`                       | `box`'s private network address and a port published there (DESIGN 07.2)                      |
|  [04]   | Containers on `box`      | PostgreSQL on `box`                       | Network alias                                                                                 |
|  [05]   | Engine                   | PostgreSQL on `box`, for share procedures | Through `box`'s SSH connection                                                                |

- The new release starts beside the old with no published port (DESIGN 09.3), and a release holding a host port stops first (DESIGN 09.3), so a probe through a fixed published port turns every gated release into stop-first
- Traefik starts a new server healthy and checks it on a ticker (04.3 [10]), so Traefik's own check gates no switch; `kamal-proxy` holds traffic off a target until its check passes, and DESIGN 09.3 names `kamal-proxy`'s order
- A port published on `0.0.0.0` on `box` bypasses ufw (03 [15]), and one bound to the tailnet address exists only while that address does (section 09)

### [05.6]-[SANDBOX]

`zirbana sandbox postgres` and `await sandbox(postgres(), { lifetime: expiring('2d') })`, on this computer and with `on` naming a machine (SHAPE:376, 386-390).

- The caller reads returned connection values from this computer (DESIGN 11), so on this computer they need a host-reachable address: a published loopback port on a Mac (02 [01])
- With `on: box` the caller sits on another computer than the container: `box`'s loopback is closed to it, a private network address needs the caller on that network, and a public address is what DESIGN 16 [44] refuses for parts
- A sandbox needs no definition (SHAPE:379), so no `account.network` names a private network for it, and a machine is named only through a backend's state
- An SSH forward that reaches `box`'s loopback lasts as long as a process holds it, and the engine is no resident watcher (DESIGN 08.2)
- An expiring sandbox renews on `connect`, `exec`, and `logs` (DESIGN 11), each an act through the engine

### [05.7]-[CLUSTER]

The rows above under `scheduling: 'cluster'` (SHAPE:300-306):
- An app process and a container are workloads, and readiness is a startup and a readiness probe the kubelet sends from its node to the pod address (04.3 [11], DESIGN 08.2 [04]), with no published port and no shell in the image
- In-cluster consumers reach a part by its Service name, as Aspire's Kubernetes publisher renders `<name>-service` (`microsoft/aspire@v17.0.0:src/Aspire.Hosting.Kubernetes/Extensions/HelmExtensions.cs:73-74`)
- A daemon stays a systemd unit on its node (DESIGN 07.4), so case [05.4] holds unchanged
- `ephemeral` and `expiring` are refused (DESIGN 07.4), so a sandbox lands on no cluster node; `up` and fixtures run on this computer alone
- The engine reaches the cluster through the Kubernetes API (ARCH:118), and waits on a rollout's progress (DESIGN 08.2)

## [06]-[CANDIDATES]

Six ways to meet a need to reach a container, each against every case. A row names what a consumer writes, which values reach a process, what differs between a Mac, Linux, and a machine, what two backends or sessions at once do, what a consumer could observe that the specs promise it will not, and what breaks for whom.

### [06.1]-[PUBLISHED_LOOPBACK_PORT]

The engine publishes each part port on `127.0.0.1` at a random port, and host processes and the engine reach it there.

| [INDEX] | [CASE]    | [FACT]                                                                                                                                               |
| :-----: | :-------- | :--------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Writes    | Nothing: the port is no field                                                                                                                        |
|  [02]   | Values    | `ZIRBANA_DB_HOST=127.0.0.1`, `ZIRBANA_DB_PORT=<random>` for host processes; containers take the alias and container port                             |
|  [03]   | Computers | One mechanism on a Mac and Linux (02 [06], [02]); `localhost` in place of `127.0.0.1` reaches the Mac through client fallback alone (02 [20])        |
|  [04]   | At once   | Random ports never collide (02 [18]); a fixed port fails on Docker (02 [10]) and, on a Mac, hides behind a Mac process in silence (02 [11], 03 [09]) |
|  [05]   | Observed  | A port that differs per run and per computer, which no spec line forbids for a value                                                                 |
|  [06]   | 05.1      | Serves the app process; random ports change at each `up`, since a development part is a new container over a kept volume (DESIGN 11 [06])            |
|  [07]   | 05.2      | Serves the test process, as every peer of 04.1 does                                                                                                  |
|  [08]   | 05.3      | Needs a port the container row lacks and a `0.0.0.0` bind inside; `{ tcp }` passes with nothing listening (02 [13], [14])                            |
|  [09]   | 05.5      | Turns a gated release into stop-first under a fixed port (DESIGN 09.3); a random port publishes on the machine's loopback, reached through SSH       |
|  [10]   | 05.6      | Serves a sandbox on this computer; on a machine its loopback is closed to the caller                                                                 |
|  [11]   | 05.7      | No port is published in a cluster                                                                                                                    |

- Breaks: `{ tcp }` as a start gate on every computer, since the forwarder accepts first; an HTTP probe in the 0.4 to 0.6 s before Lima's forward exists on a Mac (02 [09]); a probe of a container that holds no port

### [06.2]-[HELPER_ON_THE_NETWORK]

A short-lived container on the part's network probes or connects by Docker DNS name.

- Writes nothing; values reach no process, since a helper reaches the network and the host does not
- Behaves the same on a Mac, Linux, and a machine, through Docker's API alone (02 [03])
- Two backends need one network each, and one alias on two networks resolves per network (02 [21]); container names collide unless prefixed (02 [22])
- Costs a container start per attempt, 0.25 s in run, and an image the catalog pins and a computer pulls once
- Serves 05.3 only where the image binds `0.0.0.0` (02 [19]), and serves no host process of 05.1, 05.2, or 05.6
- Breaks: an app process run by `exec`, a test process, and a sandbox caller, which each need a host address anyway

### [06.3]-[HELPER_IN_THE_NAMESPACE]

A short-lived container started with `--network container:<id>` probes `127.0.0.1:<port>` of the probed container.

- Writes nothing; values reach no process
- Behaves the same on a Mac, Linux, and a machine (02 [04]); under rootless Docker it shares the container's namespace as well
- Two at once collide on nothing, since the helper takes no name, port, or network of its own
- Reaches a loopback bind and a shell-less image (02 [19], [04]), and an idle port refuses (02 [16])
- Costs a container start per attempt, 0.15 s in run, and a pinned image
- Breaks: host processes of 05.1, 05.2, and 05.6, which still need a host address; a cluster, where the kubelet probes

### [06.4]-[HEALTH_CHECK_IN_THE_IMAGE]

A Docker `HEALTHCHECK` or `--health-cmd` runs a client inside the image, as Compose, DDEV, and Supabase's other services wait on (04.3 [04], [07]).

- Writes `{ exec }` today (`keep.rs:151-161`); `{ http }` and `{ tcp }` need a client in the image
- Behaves the same everywhere Docker runs; DESIGN 08.2 [04] already maps `{ exec }` to a Docker health check
- Breaks: 05.3 by construction, since the image holds no client, which DESIGN 16 [47] meets with a helper that needs nothing of the image; Supabase gave it up for PostgreSQL because `docker exec` fails in nested or sandboxed Docker (04.3 [05])

### [06.5]-[ROUTE_INTO_THE_GUEST]

The Mac reaches container addresses as Linux does: by `--network-address` and a host route, or by an SSH channel through Lima's sshd.

- A route needs `--network-address`, which takes root and slows the start (03 [04]), and a bridge in `nat` mode drops routed traffic to an unpublished port (03 [11])
- An SSH channel needs no root and no publish: `ssh -W <container address>:<port>` reached a container and refused an idle port (02 [05], [17])
- The SSH channel is the mechanism the engine already holds for a machine (03 [16], DESIGN 07.2), with Lima's key and port in place of a machine's
- Values: a channel serves the engine alone; a host process takes no SSH channel, so 05.1, 05.2, and 05.6 still need a published port or a forward the engine holds open
- On Linux the host reaches container addresses with neither (02 [02]), except under rootless Docker (03 [14])
- Breaks: host processes on a Mac unless the engine holds a forward for a whole session; a value that is a container address differs between a Mac and Linux

### [06.6]-[PROBE_BY_THE_REVERSE_PROXY]

The proxy member checks each target, and the engine reads its result.

- Writes a health path on a route, which `keep.ready` holds already (`environment.md` 03.6)
- Applies where a proxy runs: machines and a cluster, not `local`, and not a part, a daemon, or a container with no route
- Traefik marks a new server healthy before its first check (04.3 [10]); `kamal-proxy` gates a switch on its check (04.3 [08])
- Breaks: 05.1 to 05.4 and 05.6, none of which runs a proxy; a release gate under Traefik, the default member (BRIEF:221)

## [07]-[GAPS]

What the specs leave unstated. Gaps [04], [05], and [13] of `research/parts.md` section 09 and gap [16] of `research/this-computer.md` section 11 stay open and are not repeated:

| [INDEX] | [GAP]                                                                                                                   | [TOUCHED_AT]                           |
| :-----: | :---------------------------------------------------------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | Which port `{ http: '/health' }` and `{ tcp }` reach on a container whose row holds no port                             | SHAPE:257, `keep.rs:165-173`           |
|  [02]   | Which port `{ http: '/health' }` reaches on a daemon, which has no port field                                           | SHAPE:255, 270                         |
|  [03]   | How an app process learns its own `port`, and what two apps with one port do under one `up`                             | SHAPE:178, 382, 405-409                |
|  [04]   | Whether `HOST` is `127.0.0.1` or `localhost` for a host process                                                         | SHAPE:405, section 02 [20]             |
|  [05]   | How a declared container of `local` reaches an app run by `exec`, where Linux needs `host-gateway` and a `0.0.0.0` bind | SHAPE:277, 382, section 02 [23], [24]  |
|  [06]   | Where a sandbox on a machine is reached from, with no definition and no private network                                 | SHAPE:379, 390, DESIGN 11, 16 [44]     |
|  [07]   | Whether a host port of a development part stays one value across `up` runs, as Aspire keeps a persistent container's    | DESIGN 11 [06], section 04.2 [02]      |
|  [08]   | Whether `{ tcp }` means a forwarder accepted or the container's own socket did                                          | DESIGN 08.2 [04], section 02 [13]-[15] |
|  [09]   | What gates a release under Traefik, which starts a server healthy                                                       | DESIGN 09.3, section 04.3 [10]         |
|  [10]   | Which address a part on `box` is published on for `web`: the tailnet address or `0.0.0.0`                               | DESIGN 07.2, section 03 [15]           |
|  [11]   | Whether the engine on a Mac opens SSH channels through Lima, whose key and port Colima holds                            | DESIGN 07.1, section 02 [05]           |
|  [12]   | Whether rootless Docker on a Linux developer computer is supported, where container addresses are closed to the host    | STANDARD:189, section 03 [14]          |

## [08]-[CONTRADICTIONS]

Each row quotes both sides.

| [INDEX] | [SUBJECT]           | [SPEC_SAYS]                                                                                  | [SOURCE_SHOWS]                                                                                                                                                                     | [SPEC_LINE]                                                                                                   |
| :-----: | :------------------ | :------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | Probe from outside  | "`{ http }` and `{ tcp }` are probed by the engine from outside a container"                 | From a Mac, outside is a published port, where a connect succeeds with nothing listening (02 [13]); a namespace helper reaches a shell-less image from outside the image (02 [04]) | DESIGN 08.2, 16 [47] as first worded; [47] now probes by a helper in the probed container's network namespace |
|  [02]   | Release order       | The release sequence "is kamal-proxy's": gate on health, then switch                         | Traefik, the default member, starts every server healthy and checks it on a ticker (04.3 [10])                                                                                     | DESIGN 09.3, 06.3                                                                                             |
|  [03]   | Colima forwards     | "Colima forwards published ports alone"                                                      | True of host processes; an SSH channel through Lima's sshd reaches a container address, and a container reaches the Mac's loopback by `host.docker.internal` (02 [05], [23])       | STANDARD:190                                                                                                  |
|  [04]   | Unchanged on Colima | "One container declaration runs unchanged on Linux, under Colima, and on a deployed machine" | A port published on all interfaces opens on the Mac's LAN under Colima (02 [07]), and a fixed port held by a Mac process loses in silence (02 [11])                                | DESIGN 07.1                                                                                                   |
|  [05]   | Colima's folder     | `$COLIMA_HOME` where it exists, else `~/.colima`                                             | `~/.colima` where it exists, else `$XDG_CONFIG_HOME/colima` when set (03 [08])                                                                                                     | `this-computer.md` 05 [09]                                                                                    |

## [09]-[UNVERIFIED]

- Unverified: whether a route from the Mac under `--network-address` reaches an unpublished container port, given moby's drop rule; settled by `colima start --network-address`, `sudo route -n add 172.17.0.0/16 <vm address>`, and `curl` to an unpublished container
- Unverified: whether Docker starts a container published on a tailnet address before `tailscaled` holds it at boot; settled by `docker run -p <tailnet address>:5432:5432 --restart always`, a reboot, and `docker ps -a`
- Unverified: whether Colima's `grpc` forwarder behaves as `ssh` does in rows [07], [09], [11], and [13] of section 02; settled by `colima start --port-forwarder grpc` and those trials again
- Unverified: whether Docker Engine 29.10.0 matches 29.5.2 in the trials of section 02, since Colima's guest runs 29.5.2; settled by those trials under 29.10.0
- Unverified: whether two Aspire hosts that fix one `port:` both start; settled by two hosts with one `port:` and DCP's log line `could not start the proxy`
- Unverified: whether a Linux developer computer under rootless Docker reaches a published loopback port as rootful Docker does; settled by `dockerd-rootless-setuptool.sh install` and section 02 [06] there
- Unverified: whether Docker Desktop binds a port published with no address on the Mac's `127.0.0.1` or `0.0.0.0`, which matters to a person who runs it beside Colima; settled by `docker run -d -p 54399:5432 postgres` and `lsof -nP -iTCP:54399 -sTCP:LISTEN`
