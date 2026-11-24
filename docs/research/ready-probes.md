# [READY_PROBES]

Inventory of every mechanism by which the engine can learn that a container serves, for `ready: { http }` and `ready: { tcp }` of a `keep` value, read on 2026-11-24. It covers Docker's health check, a probe container on the container's network or in its network namespace, a probe program copied or mounted into the container, a published loopback port, reaching the guest's network from a Mac, an SSH connection to a machine, the reverse proxy's own checks, and the kubelet, with what each peer does. Each mechanism is stated for a Mac under Colima, a Linux developer computer, a machine reached over SSH, and a cluster. It confirms or extends `research/this-computer.md` (row [16] of section 11, sections 03 to 05) and `research/parts.md` section 08, and repeats neither. The consumer's side of the question, what a developer, a test, and a release each reach, belongs to `research/reachability.md`. Spec lines are `FILE:line`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`. Projects were read in shallow clones at the tags below, crates in their published source, and each fact is cited `<source> path:line`. Trials marked `run` ran on 2026-11-24 on this computer: Colima 0.10.3 (`vz`, 4 CPUs, 6 GiB, port forwarder `ssh`), Lima 2.3.0, Docker Engine 29.5.2 at API 1.54 in the guest, client 29.10.0. This file records facts and decides nothing: no row picks a mechanism, closes a gap, or proposes a type.

## [01]-[RELEASES]

Short names of each source, at its newest release on 2026-11-24:

| [INDEX] | [NAME]    | [SOURCE]                                         | [DATE]     | [NOTE]                                            |
| :-----: | :-------- | :----------------------------------------------- | :--------- | :------------------------------------------------ |
|  [01]   | `moby`    | `moby/moby` at `docker-v29.10.0`                 | 2026-11-16 | API 1.57; the guest of the trials runs 29.5.2     |
|  [02]   | `cli`     | `docker/cli` at `v29.10.0`                       | 2026-11-16 | `docker run` flags                                |
|  [03]   | `bollard` | `bollard-0.21.1`, `stubs` 1.53.1-rc.29.3.1       | 2026-08-16 | Ledger row [14]                                   |
|  [04]   | `russh`   | `Eugeny/russh` at `v0.65.4`                      | 2026-11-21 | Ledger row [23]                                   |
|  [05]   | `colima`  | `abiosoft/colima` at `v0.10.3`, commit `00f6c29` | 2026-06-04 | No newer release                                  |
|  [06]   | `lima`    | `lima-vm/lima` at `v2.3.0`                       | 2026-11-06 | Guest agent and host agent                        |
|  [07]   | `compose` | `docker/compose` at `v5.8.0`                     | 2026-11-17 | On compose-go v2.17.0                             |
|  [08]   | `tc-java` | `testcontainers-java` at `2.0.5`                 | 2026-04-20 | Newest release                                    |
|  [09]   | `tc-go`   | `testcontainers-go` at `v0.45.0`                 | 2026-11-05 |                                                   |
|  [10]   | `tc-rs`   | `testcontainers-rs` at `0.28.0`                  | 2026-08-06 |                                                   |
|  [11]   | `aspire`  | `microsoft/aspire` at `v17.0.0`                  | 2026-11-18 |                                                   |
|  [12]   | `dcp`     | `microsoft/dcp` at `v0.27.5`                     | 2026-11-20 | Public repository                                 |
|  [13]   | `k8s`     | `kubernetes/kubernetes` at `v1.38.0-beta.0`      | 2026-11-06 | Newest stable v1.37.2 of 2026-10-28               |
|  [14]   | `k3s`     | `k3s-io/k3s` at `v1.37.2+k3s1`                   | 2026-11-03 | Kubernetes v1.37.2 (`go.mod:66`, `:172`)          |
|  [15]   | `kamal`   | `basecamp/kamal` at `v2.12.0`                    | 2026-06-18 |                                                   |
|  [16]   | `kproxy`  | `basecamp/kamal-proxy` at `v0.10.3`              | 2026-11-16 | Tag with no release object                        |
|  [17]   | `traefik` | `traefik/traefik` at `v3.8.0`                    | 2026-11-23 | After v3.8.0-rc.3                                 |
|  [18]   | `coolify` | `coollabsio/coolify` at `v4.7.6`                 | 2026-11-19 |                                                   |
|  [19]   | `dokploy` | `Dokploy/dokploy` at `v0.31.4`                   | 2026-11-17 |                                                   |
|  [20]   | `uncloud` | `psviderski/uncloud` at `v0.22.0`                | 2026-11-06 | A `nightly` prerelease of 2026-11-17 was not read |
|  [21]   | `dmnc`    | `chipmk/docker-mac-net-connect` at `v0.1.7`      | 2026-02-18 |                                                   |
|  [22]   | `docs`    | `docker/docs` at `81ece3a`                       | 2026-11-23 | Rootless pages                                    |

## [02]-[TRIALS]

What ran on this computer, with containers removed after:

| [INDEX] | [TRIAL]                                                                                                                      | [RESULT]                                                                                                                                                                                                             |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `nc -z` from the Mac to a `traefik/whoami` bridge address, port 80                                                           | Failed: the Mac reaches no container address                                                                                                                                                                         |
|  [02]   | `busybox sleep` published on `127.0.0.1::8080`, nothing listening                                                            | `nc -z` from the Mac succeeded, `curl` got "Empty reply from server" (exit 52)                                                                                                                                       |
|  [03]   | Same port from the guest's loopback, then the bridge address                                                                 | Loopback accepted, bridge address refused: `docker-proxy` holds the published port and accepts                                                                                                                       |
|  [04]   | Bridge address of `whoami` from the guest, as a Linux host reaches it                                                        | TCP open and HTTP 200                                                                                                                                                                                                |
|  [05]   | `whoami` published on `127.0.0.1::80`, polled from the Mac                                                                   | Host forward answered 183 to 353 ms after `docker run` returned, HTTP 200 70 to 85 ms later                                                                                                                          |
|  [06]   | `curlimages/curl` container on the default bridge, to the address                                                            | HTTP 200, 348 to 408 ms per probe with create, start, and removal                                                                                                                                                    |
|  [07]   | `curlimages/curl` with `--network container:<whoami>` to `127.0.0.1:80`                                                      | HTTP 200, 199 to 292 ms per probe; port 8080 of the silent container refused (exit 7)                                                                                                                                |
|  [08]   | `docker exec` of `sh` in `whoami`                                                                                            | "exec: \"sh\": executable file not found in $PATH"                                                                                                                                                                   |
|  [09]   | Static `busybox` (from `busybox:musl`) copied by `docker cp`, then exec                                                      | `wget` 146 to 391 ms and `nc -z` 127 ms per probe from the Mac; a closed port exits 1                                                                                                                                |
|  [10]   | `docker cp` into a container with a read-only root file system                                                               | "container rootfs is marked read-only"                                                                                                                                                                               |
|  [11]   | `--health-cmd` with an exec list on `whoami`                                                                                 | Stored as `CMD-SHELL`, every run "stat /bin/sh: no such file or directory"                                                                                                                                           |
|  [12]   | `busybox:musl` as an image mount at `/.zp`, health check `CMD` `wget`                                                        | Healthy at the first run, 0.5 s after start with `StartInterval` 0.5 s; the run took 52 ms                                                                                                                           |
|  [13]   | Same mount with `ReadonlyRootfs`, user 65534, health check `nc -z`                                                           | Healthy, a 38 ms run, and one `health_status: healthy` event; Docker 29.5.2 warned "experimental feature"                                                                                                            |
|  [14]   | `ssh -F <lima>/ssh.config -W 172.17.0.3:80 lima-colima`, HTTP over it                                                        | HTTP 200, 46 to 83 ms over Lima's open control connection, 305 to 510 ms with a new connection                                                                                                                       |
|  [15]   | Same to the silent container's port 8080                                                                                     | "Stdio forwarding request failed: Session open refused by peer"                                                                                                                                                      |
|  [16]   | `cat /proc/<pid>/net/tcp6` of `whoami` as the guest's user, uid 501                                                          | Readable (mode 0444, owner root); one row with state `0A` (listen) on port `0050`                                                                                                                                    |
|  [17]   | `sudo nsenter -t <pid> -n curl http://127.0.0.1:80/` in the guest                                                            | HTTP 200                                                                                                                                                                                                             |
|  [18]   | `curl --retry 6 --retry-connrefused --retry-max-time 6 telnet://127.0.0.1:80` in the namespace of `traefik/whoami`           | Exit 28 after 7.4 s with connect time `0.000140` and 3 retries, and the same with `--retry-all-errors`: curl counts the timeout by which `telnet://` passes as transient                                             |
|  [19]   | Same with `-T /dev/null`                                                                                                     | Exit 28 after 1.2 s: an open port still holds the transfer                                                                                                                                                           |
|  [20]   | `until nc -z -w 1 127.0.0.1 <port>` bounded by its own `date +%s`, in BusyBox `sh` of the pinned `curlimages/curl`           | Open port 0.1 s, a port that accepts and closes 0.1 s, one opened 3 s late 3.2 s, all exit 0; nothing listening exit 1 after 6.1 s; a reset port exit 0                                                              |
|  [21]   | BusyBox `timeout 6 sh -c '<loop>'` as a container's command                                                                  | Ran past 180 s until removed: `timeout` runs the loop as PID 1, which ignores `SIGTERM`                                                                                                                              |
|  [22]   | `curl telnet://` against a port that accepts and closes, and one that resets after accepting                                 | Exit 0 with connect time `0.000071`, and exit 56 `Recv failure: Connection reset by peer` with `0.000066`                                                                                                            |
|  [23]   | `curl --write-out '%{time_connect}' telnet://` to a server that greets, with no `--output`                                   | Greeting lands on standard output before the connect time, and `--output /dev/null` leaves the connect time alone                                                                                                    |
|  [24]   | `curl http://127.0.0.1:80<path>` to `whoami`, paths holding `[`, `]`, `{`, `}`                                               | Without `--globoff`, `/a{b,c}` and `/a[1-2]` sent a request per expansion and `/x[y]`, `/x[`, `/x{`, `/q?a[0]=1` exited 3; with it each path was one request, `{` and `}` percent-encoded and `[` and `]` as written |
|  [25]   | `--retry-max-time` of `0.5`, `2.5`, `0`, `0.0001`, and `0.001` against a refused port                                        | 1 retry in 1.1 s, 3 in 3.1 s, no limit, no limit past 236 s, and a stop after 1.1 s: curl reads decimals to the millisecond and less as none                                                                         |
|  [26]   | `--retry 2147483648` with `--retry-max-time 2`                                                                               | Accepted, and stopped after 2 retries: the count bounds nothing once the time is stated                                                                                                                              |
|  [27]   | `wait_container` with `not-running` on a helper in state `created`, never started                                            | Answered 0 in 0.5 ms                                                                                                                                                                                                 |
|  [28]   | A helper whose start failed on an entrypoint that does not exist, then `not-running`                                         | Start refused with 400, state `created` with exit code 127, and the wait answered 127 at once                                                                                                                        |
|  [29]   | 200 helpers of `false`, each waited on with `not-running` after a start Docker answered                                      | Each answered 1, none 0                                                                                                                                                                                              |
|  [30]   | 200 helpers each of `true` and `false`: `AutoRemove` with `next-exit` beside the start, and no `AutoRemove` with one removal | No miss and no wrong code in either form, 72 to 93 ms and 79 ms per probe                                                                                                                                            |
|  [31]   | A helper created in the namespace of a stopped container, and one naming a container that does not exist                     | Both creates succeeded, and the start refused 409: "cannot join network namespace of a non running container"                                                                                                        |

Contents of images that a catalog member or a consumer can run (`run`, `command -v` through `sh`):
- `postgres:19-trixie` and `valkey/valkey:9.2.0` hold `sh` and `bash`, and neither `curl`, `wget`, nor `nc`
- `chrislusf/seaweedfs:4.55` holds `sh`, `curl`, `wget`, and `nc`
- `curlimages/curl` at the pin of decision [223] is curl 8.23.0 on Alpine 3.24.3 with BusyBox 1.37.0, user `curl_user` (uid 100), entrypoint `/entrypoint.sh`, and holds `sh`, `nc` with `-z`, `date`, `sleep`, and `timeout`
- `traefik/whoami`, `gcr.io/distroless/static-debian13:nonroot`, and `mcr.microsoft.com/dotnet/aspnet:10.0-noble-chiseled` start no `sh`

## [03]-[DOCKER]

What Docker Engine gives every mechanism, read at `moby`:

| [INDEX] | [SUBJECT]           | [FACT]                                                                                                                                                                         | [SOURCE]                                                                    |
| :-----: | :------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Probe kinds         | `CMD` execs its list, `CMD-SHELL` prepends the container's shell, `NONE` or an empty test means no probe; no HTTP or TCP kind                                                  | `moby daemon/health.go:74-76`, `:338-353`                                   |
|  [02]   | Where it runs       | An exec inside the container, as the container's user and in its working folder                                                                                                | `moby daemon/health.go:77-86`                                               |
|  [03]   | Healthy             | Exit code 0 sets `healthy` and clears the failing streak                                                                                                                       | `moby daemon/health.go:50`, `:209-211`                                      |
|  [04]   | Start period        | A failure while `starting` and inside `StartPeriod` does not count, so the status stays `starting`                                                                             | `moby daemon/health.go:213-227`                                             |
|  [05]   | Unhealthy           | `Retries` consecutive counted failures set `unhealthy`, 3 by default                                                                                                           | `moby daemon/health.go:195-198`, `:229-233`                                 |
|  [06]   | Cadence             | `StartInterval` between runs while `starting` inside the start period, capped at its end; `Interval` otherwise                                                                 | `moby daemon/health.go:256-284`                                             |
|  [07]   | First run           | One interval after start: no run at the moment of start                                                                                                                        | `moby daemon/health.go:23-25`, `:286`                                       |
|  [08]   | Timeout             | A run past `Timeout` fails with "Health check exceeded timeout"                                                                                                                | `moby daemon/health.go:132-146`                                             |
|  [09]   | Event               | A changed status emits `health_status: <status>`                                                                                                                               | `moby daemon/health.go:248-251`                                             |
|  [10]   | Image mount         | `Mount` of type `image` (API 1.48) mounts a local image's file system read-only at a target, with an optional `Subpath`                                                        | `moby api/types/mount/mount.go:22-23`, `api/docs/CHANGELOG.md:202`, `:234`  |
|  [11]   | Image mount source  | Read from the local image store with no pull, a layer per container and target                                                                                                 | `moby daemon/volumes.go:211-240`                                            |
|  [12]   | Image mount warning | Docker 29.5.2 answers "Image mount is an experimental feature"; the text is absent from `docker-v29.10.0`                                                                      | `moby@docker-v29.5.2 daemon/container.go:267`, `rg` over `moby`             |
|  [13]   | Userland proxy      | `userland-proxy` is true by default                                                                                                                                            | `moby daemon/config/config_linux.go:156`                                    |
|  [14]   | `docker-proxy`      | Accepts a client first, then dials the container, and closes the client when that dial fails                                                                                   | `moby cmd/docker-proxy/tcp_proxy_linux.go:28-31`, `:67`                     |
|  [15]   | Loopback publish    | A port published on `127.0.0.1` is reachable from the node at `127.0.0.1` and from no client                                                                                   | `moby daemon/libnetwork/docs/spec/bridge-networking.md:236-237`             |
|  [16]   | Direct access       | With `allow-direct-routing` false, the default, traffic routed from another host to a container address reaches no port                                                        | `moby daemon/libnetwork/docs/spec/bridge-networking.md:219`                 |
|  [17]   | Direct access rule  | A `raw PREROUTING` `DROP` per endpoint, skipped for `internal` networks and gateway modes `nat-unprotected` and `routed`                                                       | `moby daemon/libnetwork/drivers/bridge/internal/iptabler/endpoint.go:35-75` |
|  [18]   | Container endpoints | `json`, `top`, `logs`, `changes`, `export`, `stats`, `resize`, `start`, `stop`, `restart`, `kill`, `update`, `rename`, `pause`, `unpause`, `attach`, `wait`, `archive`, `exec` | `moby api/swagger.yaml`, `rg '^  /containers/\{id\}/'`                      |
|  [19]   | No dial             | No endpoint opens a connection to a container's port; `rg -i 'dial\|port-forward\|tunnel'` over the API finds VXLAN alone                                                      | `moby api/swagger.yaml:12443`, `:12546`                                     |
|  [20]   | CLI health command  | `--health-cmd` always writes `CMD-SHELL`, and `--health-start-interval` needs API 1.44                                                                                         | `cli cli/command/container/opts.go:270-271`, `:579-580`                     |

What `bollard` provides for each:
- Health config at create: `ContainerCreateBody::healthcheck` (`stubs models.rs:1211`, `:1275`), `HealthConfig { test, interval, timeout, start_period, start_interval, retries }` in nanoseconds (`:3332-3361`)
- Health read: `inspect_container` gives `state.health.status`, a `HealthStatusEnum` of `none`, `starting`, `healthy`, `unhealthy` (`bollard src/container.rs:777`, `stubs models.rs:3278-3289`), and `state.pid` (`:1659`)
- Health pushed: `events` with filters on `type`, `event`, `label`, and `container` yields `health_status: <status>` actions (`bollard src/system.rs:128`)
- Image mount: `HostConfig::mounts` of `Mount { typ: MountType::IMAGE, source, target, image_options: MountImageOptions { subpath } }` (`stubs models.rs:4593`, `:4606`, `:4628`, `:4732`, `:4848`)
- Network of a probe container: `HostConfig::network_mode`, `"container:<id>"` for another container's namespace (`stubs models.rs:3402`, `:3570`)
- Published port: `HostConfig::port_bindings` (`stubs models.rs:3574`), and an address per network in `EndpointSettings::ip_address` (`:2696`, `:2742`)
- Probe container: `create_container`, `start_container`, `wait_container` as a stream of exit codes, `remove_container` (`bollard src/container.rs:296`, `:336`, `:473`, `:426`)
- Exec: `create_exec`, `start_exec`, then `inspect_exec` for its exit code (`bollard src/exec.rs:172`, `:225`, `:315`)
- Copy in: `upload_to_container` takes a tar archive (`bollard src/container.rs:1412`)
- Probe image onto a daemon: `import_image` of a tar stream (`bollard src/image.rs:957`), or a pull through the registry of `DESIGN.md` section 09.2

## [04]-[MECHANISMS]

Each mechanism, with the same rows. "Mac" is Colima's guest, "Linux" a Linux developer computer with Docker on it, "machine" a deployed machine reached over the engine's SSH connection, and "cluster" K3s.

### [04.1]-[HEALTH_CHECK_FROM_THE_IMAGE]

A Docker health check written from `{ http }` or `{ tcp }`, running a client the image holds.

| [INDEX] | [ROW]          | [FACT]                                                                                                                                 |
| :-----: | :------------- | :------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Mac            | Works: Docker runs it inside the guest, and the engine reads the result over the forwarded Docker socket                               |
|  [02]   | Linux, machine | Works, read the same way                                                                                                               |
|  [03]   | Cluster        | No: the kubelet runs probes of the pod spec (section 04.8)                                                                             |
|  [04]   | Image          | `curl` or `wget` for `{ http }`, `nc` or `bash` for `{ tcp }`, and `sh` for `CMD-SHELL`; four of seven images read hold no HTTP client |
|  [05]   | Container      | `Healthcheck` enters the create body, so the config hash, and Docker runs it every `Interval` for the container's whole life           |
|  [06]   | Per probe      | One exec inside the daemon; 38 to 52 ms per run in trials [12] and [13]                                                                |
|  [07]   | `within`       | `StartPeriod` keeps the status `starting` through failures; `unhealthy` comes only `Retries` runs after it ends                        |
|  [08]   | Failed probe   | Exit code and up to 4096 bytes of output per run, the last five runs kept in `Health.Log` (`moby daemon/health.go:21`, `:45`)          |
|  [09]   | Member         | `HealthConfig`, then `events` or `inspect_container`                                                                                   |
|  [10]   | Repository     | A test list per form and the health config fields per `keep`; nothing beside the driver                                                |

### [04.2]-[PROBE_CONTAINER_ON_THE_NETWORK]

A short-lived container on the probed container's Docker network that makes the request.

| [INDEX] | [ROW]        | [FACT]                                                                                                                        |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Mac, Linux   | Works by address on the default bridge, and by name on a user-defined network (trial [06])                                    |
|  [02]   | Machine      | Works the same through the forwarded Docker socket                                                                            |
|  [03]   | Cluster      | No Docker; a pod would take its place                                                                                         |
|  [04]   | Image        | Nothing of the probed image; a probe image on each daemon                                                                     |
|  [05]   | Container    | None; a container with `network_mode` `none` or on an `internal` network with `isolated` gateway mode is unreachable this way |
|  [06]   | Per probe    | One create, start, wait, and removal: 348 to 408 ms in trial [06]                                                             |
|  [07]   | `within`     | The engine's own deadline over repeated runs                                                                                  |
|  [08]   | Failed probe | The probe container's exit code, and its logs                                                                                 |
|  [09]   | Member       | `create_container` with `networking_config`, `start_container`, `wait_container`, `remove_container`                          |
|  [10]   | Repository   | A probe image the engine publishes or picks, its reference pinned, and a label so `tend` removes a lost one                   |

### [04.3]-[PROBE_CONTAINER_IN_THE_NAMESPACE]

A container started with `network_mode: container:<id>` that probes `127.0.0.1`.

| [INDEX] | [ROW]        | [FACT]                                                                                                                              |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Mac, Linux   | Works with no route and no published port, for a shell-less image too (trial [07])                                                  |
|  [02]   | Machine      | Works the same through the forwarded Docker socket                                                                                  |
|  [03]   | Cluster      | No Docker; an ephemeral container of a pod shares its namespace                                                                     |
|  [04]   | Image        | Nothing of the probed image; a probe image on each daemon                                                                           |
|  [05]   | Container    | None, and it works for a container on any network, `none` included, while it runs                                                   |
|  [06]   | Per probe    | 199 to 292 ms in trial [07]                                                                                                         |
|  [07]   | `within`     | The engine's own deadline over repeated runs                                                                                        |
|  [08]   | Failed probe | Exit code: `curl` exit 7 for a refused port, 22 for an HTTP status of 400 or above with `-f`, and `nc -z` exit 1 for a refused port |
|  [09]   | Member       | `create_container` with `HostConfig::network_mode` `container:<id>`, then as section 04.2                                           |
|  [10]   | Repository   | As section 04.2                                                                                                                     |

### [04.4]-[PROBE_PROGRAM_IN_THE_CONTAINER]

A static probe program the engine places in the container, run by exec or as a `CMD` health check, placed by copy, bind mount, or image mount:

| [INDEX] | [WAY]       | [FACT]                                                                                                                              |
| :-----: | :---------- | :---------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Copy        | `upload_to_container` after create; refused for a read-only root file system (trial [10]), and lost when the container is recreated |
|  [02]   | Bind mount  | A host path in the guest: Colima mounts `$HOME` writable by default, and a machine holds the engine's Linux binary for `tend`       |
|  [03]   | Image mount | A probe image mounted read-only at a target, in a shell-less, read-only, non-root container (trials [12], [13])                     |

| [INDEX] | [ROW]        | [FACT]                                                                                                                                 |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Mac, Linux   | Works, through the Docker socket alone                                                                                                 |
|  [02]   | Machine      | Works the same; the probe image or binary must reach that daemon                                                                       |
|  [03]   | Cluster      | Image volumes are GA since Kubernetes 1.36 (`k8s pkg/features/kube_features.go:510`, `:1560-1565`), and the kubelet probes HTTP itself |
|  [04]   | Image        | Nothing of the probed image; the probe binary matches the container's architecture and is static                                       |
|  [05]   | Container    | One mount, so the config hash; as a health check, also the health config                                                               |
|  [06]   | Per probe    | Exec from the Mac's CLI 127 to 391 ms (trial [09]); a health check run inside the daemon 38 to 52 ms (trials [12], [13])               |
|  [07]   | `within`     | By exec, the engine's own deadline; as a health check, as section 04.1                                                                 |
|  [08]   | Failed probe | Exit code and output of the exec or of the health log                                                                                  |
|  [09]   | Member       | `Mount` of `MountType::IMAGE`, then `create_exec` and `start_exec`, or `HealthConfig` with a `CMD` test                                |
|  [10]   | Repository   | A static probe program for each architecture, and the image or file that holds it                                                      |

- The engine's own binary is a static Linux build that a machine already holds (`DESIGN 07.2`), so it can be the probe program on a machine
- Unverified: whether a probe that reads nothing but a socket stays under 1 MB when built from this workspace, settled by `cargo build --profile dist` of a probe target and `ls -l`

### [04.5]-[PUBLISHED_LOOPBACK_PORT]

A port of the container published on `127.0.0.1` at a host port Docker picks, probed from the engine.

| [INDEX] | [ROW]        | [FACT]                                                                                                                                                      |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Mac          | Works for `{ http }` once Lima's forward appears (trial [05]); Lima finds the port by a poll of `/proc/net/tcp` every 3 s or by eBPF events                 |
|  [02]   | Linux        | Works from the computer itself (section 03 [15])                                                                                                            |
|  [03]   | Machine      | Reaches the machine's loopback alone, so the engine needs a forward over SSH to it, as section 04.6                                                         |
|  [04]   | Cluster      | No                                                                                                                                                          |
|  [05]   | Image        | Nothing                                                                                                                                                     |
|  [06]   | Container    | A port binding, so the config hash; a release starts "with no published port" (`DESIGN 09.3`), and stop-first applies to a host port holder (`DESIGN 09.3`) |
|  [07]   | Per probe    | One connection from the engine; 70 to 85 ms from forward to HTTP 200 in trial [05]                                                                          |
|  [08]   | `within`     | The engine's own deadline                                                                                                                                   |
|  [09]   | Failed probe | `{ tcp }` gives no signal: `docker-proxy` accepts with nothing listening (trials [02], [03]); HTTP sees an empty reply                                      |
|  [10]   | Member       | `HostConfig::port_bindings`, the port read back from `inspect_container`, and the engine's own client                                                       |

- Lima's guest agent polls on a 3 second tick and adds an eBPF ticker where it can (`lima cmd/lima-guestagent/daemon_linux.go:57`, `:98-106`, `pkg/guestagent/guestagent_linux.go:51-54`)
- Lima 2.3.0 forwards by gRPC unless `LIMA_SSH_PORT_FORWARDER` is true (`lima pkg/hostagent/hostagent.go:1053-1066`), and Colima sets it true unless `portForwarder` is `grpc` (`colima environment/vm/lima/lima.go:389-394`, `cmd/start.go:200`)
- Under the `ssh` forwarder each port is one `ssh -L` process the host agent starts (trial [05], `ha.stderr.log`)

### [04.6]-[REACHING_THE_DOCKER_HOST]

A connection from the engine into the Docker host's own network namespace, where every container address is reachable (trial [04]).

| [INDEX] | [ROW]        | [FACT]                                                                                                                                                         |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Mac          | A `direct-tcpip` channel over Lima's SSH server reaches a container address (trial [14]); a route from the Mac does not, by section 05                         |
|  [02]   | Linux        | A plain connection to the container address; rootless Docker excepted (section 05 [08])                                                                        |
|  [03]   | Machine      | A `direct-tcpip` channel over the engine's one SSH connection (`DESIGN 07.2`) to the container address, from the machine's own namespace                       |
|  [04]   | Cluster      | No: the kubelet probes the pod address from its node (section 04.8)                                                                                            |
|  [05]   | Image        | Nothing                                                                                                                                                        |
|  [06]   | Container    | None                                                                                                                                                           |
|  [07]   | Per probe    | One channel and one request: 46 to 83 ms with the `ssh` program over an open connection, 305 to 510 ms with a new connection (trial [14])                      |
|  [08]   | `within`     | The engine's own deadline                                                                                                                                      |
|  [09]   | Failed probe | A refused port fails the channel open as `ConnectFailed` (trial [15]), apart from an HTTP status, so `{ tcp }` keeps its meaning                               |
|  [10]   | Member       | `russh` `Handle::channel_open_direct_tcpip(host, port, originator, originator_port)`, `Channel::into_stream`, and the container address of `inspect_container` |

- `channel_open_direct_tcpip` answers a refusal as `Error::ChannelOpenFailure` with `ConnectFailed`, `AdministrativelyProhibited`, `UnknownChannelType`, `ResourceShortage`, or `Other` (`russh russh/src/client/mod.rs:888-900`, `:766-767`, `russh/src/lib_inner.rs:411-417`)
- `Channel::into_stream` gives a stream with tokio's `AsyncRead` and `AsyncWrite` (`russh russh/src/channels/mod.rs:663`), which an HTTP/1 client connection of `hyper`, already in `bollard`'s tree, can take; this is an inference from the types
- Lima writes `ssh.config` per instance (`lima pkg/hostagent/hostagent.go:326`): on this computer `Hostname 127.0.0.1`, a local `Port`, `IdentityFile` `<lima home>/_config/user`, `User` the Mac's user, and a `ControlMaster`
- An SSH server with `AllowTcpForwarding no` refuses the channel as `AdministrativelyProhibited`; OpenSSH's default is `yes`
- A `{ tcp }` read with no connection: `/proc/<pid>/net/tcp` and `tcp6` of the container's main process list its listening sockets as state `0A`, readable by an unprivileged user on the Docker host (trial [16]); the engine reads `State.Pid` from `inspect_container`
- `nsenter -t <pid> -n` runs a host program in the container's namespace, with root (trial [17])

### [04.7]-[REVERSE_PROXY]

Checks the reverse proxy already runs, for a process that a route targets.

| [INDEX] | [ROW]        | [FACT]                                                                                                                                      |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | Mac, Linux   | Traefik reaches containers on its own Docker network, as on a machine                                                                       |
|  [02]   | Machine      | Same                                                                                                                                        |
|  [03]   | Cluster      | A Gateway API implementation of the environment                                                                                             |
|  [04]   | Image        | Nothing                                                                                                                                     |
|  [05]   | Container    | None; only a routed process has a route                                                                                                     |
|  [06]   | Per probe    | One request from the proxy process                                                                                                          |
|  [07]   | `within`     | Traefik has no start gate: every server starts healthy (`traefik pkg/healthcheck/healthcheck.go:109-115`); kamal-proxy has a deploy timeout |
|  [08]   | Failed probe | Traefik marks a server `DOWN` in `serverStatus`; kamal-proxy fails the deploy with `ErrorTargetFailedToBecomeHealthy`                       |
|  [09]   | Member       | Traefik's API on its `traefik` entry point, or `kamal-proxy deploy` by `docker exec` in the proxy container                                 |
|  [10]   | Repository   | The health fields of each route in the member's file, and a read of the proxy's API or exit code                                            |

Traefik v3.8.0, file provider:
- HTTP `loadBalancer.healthCheck` takes `scheme`, `mode`, `path`, `method`, `status`, `port`, `interval`, `unhealthyInterval`, `timeout`, `hostname`, `followRedirects`, `headers` (`traefik pkg/config/dynamic/http_config.go:488-501`), with interval 30 s and timeout 5 s (`:504-509`)
- Healthy is 200 to 399 with no `status`, or that exact code (`traefik pkg/healthcheck/healthcheck.go:244-250`); mode `grpc` requires `SERVING` (`:215-218`)
- A TCP service takes `healthCheck` with `port`, `send`, `expect`, `interval`, `unhealthyInterval`, `timeout` since v3.6.0 (`traefik pkg/config/dynamic/tcp_config.go:116`, `:225-238`), which dials and compares `expect` (`pkg/healthcheck/healthcheck_tcp.go:170-206`)
- A server marked down leaves the weighted round robin (`traefik pkg/server/service/loadbalancer/wrr/wrr.go:101-118`), and `GET /api/http/services/{id}` and the TCP service route return `serverStatus` as URL to `UP` or `DOWN` (`pkg/api/handler_http.go:44`, `:53`, `handler_tcp.go:39`, `:48`)
- The Docker provider, which `DESIGN.md` does not use, gives a container with a health check that is not `healthy` an empty load balancer (`traefik pkg/provider/docker/config.go:122-124`)

kamal-proxy v0.10.3:
- One HTTP `GET` per interval from the proxy process, with the first at once, `User-Agent: kamal-proxy` (`kproxy internal/server/health_check.go:62-94`)
- Only 200 to 299 is healthy (`kproxy internal/server/health_check.go:109-114`); path `/up`, interval 1 s, timeout 5 s, deploy timeout 30 s by default (`internal/server/service.go:34-42`)
- `deploy` blocks in the proxy until every target is healthy or the deploy timeout passes (`kproxy internal/server/router.go:363-377`, `load_balancer.go:136-147`, `:268-270`)
- A target is `<host>:<port>` dialed over the shared Docker network (`kproxy internal/server/target.go:27`, `:485-491`); no TCP check exists

### [04.8]-[CLUSTER]

The kubelet's own probes, which the engine reads and never runs.

| [INDEX] | [ROW]        | [FACT]                                                                                                                                                                                                                                                                                        |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Cluster      | `httpGet`, `tcpSocket`, and `grpc` are dialed by the kubelet at the pod address; `exec` runs in the container (`k8s pkg/kubelet/prober/prober.go:152-208`)                                                                                                                                    |
|  [02]   | Image        | Nothing for `httpGet` and `tcpSocket`                                                                                                                                                                                                                                                         |
|  [03]   | HTTP         | 200 to 399, redirects counted as success, TLS unverified, 10 KB of body read (`k8s pkg/probe/http/http.go:34-53`, `:137-143`)                                                                                                                                                                 |
|  [04]   | TCP          | A dial that connects (`k8s pkg/probe/tcp/tcp.go:50-58`)                                                                                                                                                                                                                                       |
|  [05]   | `within`     | A startup probe gets about `initialDelaySeconds + failureThreshold × periodSeconds` (`k8s pkg/kubelet/prober/worker.go:344-403`)                                                                                                                                                              |
|  [06]   | Failed probe | A failed startup probe restarts the container (`k8s staging/src/k8s.io/api/core/v1/types.go:3392-3400`)                                                                                                                                                                                       |
|  [07]   | Defaults     | `periodSeconds` 10, `failureThreshold` 3 (`k8s staging/src/k8s.io/api/core/v1/types.go:3076-3086`)                                                                                                                                                                                            |
|  [08]   | No readiness | A container with no readiness probe is ready once started (`k8s pkg/kubelet/prober/prober_manager.go:363-370`)                                                                                                                                                                                |
|  [09]   | Read         | Pod conditions `ContainersReady` and `Ready` (`k8s pkg/kubelet/status/generate.go:52`, `:113`, `:127`), and a Deployment's `Progressing` condition with reason `ProgressDeadlineExceeded` after `progressDeadlineSeconds`, 600 by default (`staging/src/k8s.io/api/apps/v1/types.go:460-467`) |
|  [10]   | Member       | `kube`, ledger row [28], named for phase 11 and not read here                                                                                                                                                                                                                                 |

## [05]-[GUEST_NETWORK]

Facts on reaching container addresses from outside the Docker host:

| [INDEX] | [SUBJECT]                | [FACT]                                                                                                                                                                         | [SOURCE]                                                                                               |
| :-----: | :----------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | `--network-address`      | Gives the VM a reachable address, off by default, macOS alone                                                                                                                  | `colima cmd/start.go:213`, `docs/FAQ.md:409-426`                                                       |
|  [02]   | Under `vz`               | Adds a `VZNAT` interface `col0` with no root and no `socket_vmnet`; `vmnet` serves `qemu`, `krunkit`, and bridged mode                                                         | `colima environment/vm/lima/yaml.go:143-155`, `daemon.go:17-21`                                        |
|  [03]   | Routes                   | Colima adds a Mac route for Incus's subnet alone, none for a Docker network                                                                                                    | `colima environment/container/incus/route.go:13-45`                                                    |
|  [04]   | Docker's filter          | A packet routed from the Mac to a container address arrives on `col0` and meets section 03 [16] and [17]                                                                       | `moby daemon/libnetwork/docs/spec/bridge-networking.md:219`                                            |
|  [05]   | `docker-mac-net-connect` | A WireGuard `utun` on the Mac, a host-network setup container that adds a `raw PREROUTING` accept, `DOCKER-USER` accepts, and a masquerade, and a Mac route per Docker network | `dmnc main.go:115-116`, `:317-386`, `client/main.go:189-233`, `networkmanager/networkmanager.go:39-77` |
|  [06]   | Colima support           | `docker-mac-net-connect` lists Colima from v0.1.6                                                                                                                              | `dmnc README.md:16-18`                                                                                 |
|  [07]   | Open issues              | Colima issues #1262 (a manual route and `iptables -I FORWARD`), #1584, and #449 (only the VM address) are open                                                                 | `gh issue view` on `abiosoft/colima`                                                                   |
|  [08]   | Rootless Docker          | "the IP address is not reachable from the host without `nsenter`-ing into the network namespace"                                                                               | `docs content/manuals/engine/security/rootless/troubleshoot.md:81`                                     |
|  [09]   | Lima's SSH server        | Accepts a `direct-tcpip` channel to a container address in the guest (trial [14])                                                                                              | `run`                                                                                                  |

## [06]-[PEERS]

How each peer learns that a container serves:

| [INDEX] | [PEER]    | [PROBES_FROM]                                           | [IMAGE_NEEDS]                               | [FACT]                                                                                                                    | [SOURCE]                                                                                                                |
| :-----: | :-------- | :------------------------------------------------------ | :------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Compose   | Docker's health check                                   | The check's client                          | Polls `ContainerInspect` every 500 ms; `service_healthy` with no check fails "has no healthcheck configured"              | `compose pkg/compose/dependency_wait.go:102`, `:282-311`                                                                |
|  [02]   | Compose   | `up --wait`                                             | None without a check                        | A container with no check passes once `running`; `--wait-timeout` in seconds, 0 meaning no limit                          | `compose pkg/compose/dependency_wait.go:179-180`, `cmd/compose/up.go:172-173`                                           |
|  [03]   | Compose   | `start_interval`                                        | None                                        | Refused without `start_period`                                                                                            | `compose pkg/compose/convert.go:71-80`                                                                                  |
|  [04]   | `tc-java` | Test process through the mapped port, and exec inside   | `sh`, then `/proc/net/tcp`, `nc`, or `bash` | Both checks run together under a 60 s timeout; the inside check's result is ignored                                       | `tc-java .../HostPortWaitStrategy.java:58-108`, `InternalCommandPortListeningCheck.java:26-60`                          |
|  [05]   | `tc-java` | HTTP from the test process to the mapped port           | None                                        | 200 by default, 1 s read timeout, one call per second                                                                     | `tc-java .../HttpWaitStrategy.java:72`, `:212-221`, `:282`, `AbstractWaitStrategy.java:30-33`                           |
|  [06]   | `tc-go`   | Mapped port, then exec inside                           | `sh`, or the inside check passes            | Exit 126 or 127 of the inside check passes after the outside one; `SkipInternalCheck` for shell-less images               | `tc-go wait/host_port.go:17-18`, `:40-43`, `:236-335`                                                                   |
|  [07]   | `tc-go`   | HTTP from the test process                              | None                                        | 1 s client timeout, 200 by default, 100 ms poll, 60 s timeout                                                             | `tc-go wait/http.go:65-67`, `:294`, `wait/wait.go:59-65`                                                                |
|  [08]   | `tc-rs`   | Health status, or HTTP from the test process            | The check's client                          | No TCP or listening-port wait; no check configured is `HealthCheckNotConfigured`                                          | `tc-rs core/wait/mod.rs:28-43`, `health_strategy.rs:35-51`, `http_strategy.rs:214-244`                                  |
|  [09]   | Aspire    | HTTP from the AppHost process to the host-side endpoint | None                                        | `WaitFor` waits for `Healthy`; no check means healthy once `Running`; checks every 1 to 5 s while unhealthy               | `aspire src/Aspire.Hosting/ResourceBuilderExtensions.cs:2849`, `Health/ResourceHealthCheckService.cs:19-20`, `:120-130` |
|  [10]   | DCP       | Its own TCP proxy in front of container ports           | None                                        | The proxy accepts and parks connections before an endpoint exists, so a TCP connect succeeds before the container listens | `dcp internal/proxy/netproxy.go:61-66`, `:248-250`                                                                      |
|  [11]   | Kamal     | Kamal-proxy on the `kamal` network                      | None                                        | A proxied role never reads Docker health; `kamal-proxy deploy` runs by `docker exec` in the proxy container               | `kamal lib/kamal/cli/app/boot.rb:53-57`, `lib/kamal/commands/app/proxy.rb:4-5`                                          |
|  [12]   | Kamal     | `docker inspect`, for a role with no proxy              | The image's own check                       | Accepts `running` or `healthy`, waits `readiness_delay` 7 s on `running`, within `deploy_timeout` 30 s                    | `kamal lib/kamal/cli/healthcheck/poller.rb:4-35`, `lib/kamal/configuration.rb:232-241`                                  |
|  [13]   | Coolify   | Docker's health check, polled over SSH                  | `curl` or `wget`                            | Writes `curl … \|\| wget … \|\| exit 1` as `CMD-SHELL`; an image with neither turns `unhealthy` and the deploy rolls back | `coolify app/Jobs/ApplicationDeploymentJob.php:4876-4892`, `:5141-5143`, `:5655-5660`                                   |
|  [14]   | Dokploy   | Swarm task state                                        | A stated check alone                        | Writes a health check only where a user states one; a deploy waits on task state, not health                              | `dokploy packages/server/src/utils/docker/utils.ts:665-667`, `builders/index.ts:225-279`                                |
|  [15]   | Uncloud   | Docker's health status through the machine's API        | The image's own check                       | No check: running after a 5 s monitor period; with one, a 1 s poll and a deadline from its own fields                     | `uncloud pkg/client/container.go:425-570`                                                                               |
|  [16]   | Kubelet   | The kubelet on the node, at the pod address             | None for HTTP and TCP                       | Section 04.8                                                                                                              | `k8s pkg/kubelet/prober/prober.go:152-208`                                                                              |

- No peer read probes a container's address from a Mac through Colima's guest network
- DCP's proxy parks a TCP connect before the container listens, the fault a proxy that accepts first gives
- `tc-java` and `tc-go` pair every outside check with an inside one, and neither names `docker-proxy` in a comment (`rg -i 'docker-proxy|userland'`)

## [07]-[CONTRADICTIONS]

Each row quotes both sides:

| [INDEX] | [SUBJECT]               | [SPEC_SAYS]                                                                                                                   | [SOURCE_SHOWS]                                                                                             | [SPEC_LINE]                                                                                                                                     | [SOURCE_LINE]                                                              |
| :-----: | :---------------------- | :---------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | Reason of decision [47] | "probed by the engine from outside a container, since a health check runs inside an image that can hold no client"            | An image mount places a client in any image unchanged, and a `CMD` health check runs it there              | DESIGN 08.2, 16 [47] as first worded; [47] now probes by a helper in the probed container's network namespace, which needs nothing of the image | `moby api/types/mount/mount.go:22-23`, trials [12], [13]                   |
|  [02]   | No probe from outside   | "Colima forwards published ports alone, so a probe from outside cannot reach `{ http }` or `{ tcp }` of a container on a Mac" | A `direct-tcpip` channel over Lima's SSH server reaches a container address with no published port         | STANDARD:190                                                                                                                                    | Trial [14]                                                                 |
|  [03]   | `{ tcp }` from outside  | "`{ http }` and `{ tcp }` are probed by the engine" in the Docker column                                                      | Through a published port a TCP connect succeeds with nothing listening, since `docker-proxy` accepts first | DESIGN 08.2 [04]                                                                                                                                | `moby cmd/docker-proxy/tcp_proxy_linux.go:28-31`, `:67`, trials [02], [03] |
|  [04]   | Kamal and health        | "Docker does not restart an unhealthy container: Kamal and Coolify each act on container health themselves"                   | Kamal reads Docker health only for a role with no proxy; a proxied role gates on kamal-proxy's HTTP check  | DESIGN 08.1                                                                                                                                     | `kamal lib/kamal/cli/app/boot.rb:53-59`                                    |
|  [05]   | Unverified row settled  | "Unverified: whether the host reaches a container's address or an unpublished port under Colima's defaults"                   | Neither is reached from the Mac                                                                            | `research/this-computer.md:598`                                                                                                                 | Trial [01], `research/parts.md` section 08                                 |

## [08]-[UNVERIFIED]

- Unverified: that a route from the Mac over `col0` to a Docker network reaches no port under Docker 29's default filter, read from Docker's own specification alone, settled by a Colima profile started with `--network-address`, `sudo route -n add -net 172.17.0.0/16 <col0 address>`, and `curl` to a container address
- Unverified: whether Docker 29.10.0 still answers an image mount with the "experimental" warning, settled by one create with a `Mount` of type `image` against a 29.10.0 daemon
- Unverified: whether an image mount works under Docker's classic graph drivers as under the containerd image store of the trials, settled by the same create on a daemon with `features.containerd-snapshotter` false
- Unverified: cost of a `direct-tcpip` channel opened by `russh` in the engine's process, where trial [14] timed the `ssh` program, settled by a live test that opens one channel per probe and times it
- Unverified: whether `/proc/<pid>/net/tcp` of a rootless Docker container shows its namespace from the host, settled by `cat /proc/$(docker inspect -f '{{.State.Pid}}' <c>)/net/tcp6` under rootless Docker
- Unverified: whether a machine reads `/proc/<pid>/net/tcp6` over SFTP, where procfs reports a size of 0, settled by `russh-sftp` reading the file to its end
- Unverified: whether a hardened machine with `hidepid` on `/proc` hides a root container's process from the SSH user, settled by `mount | grep proc` and the read of trial [16] on a machine
- Unverified: that the kubelet dials probes from the node's host network namespace, settled by comparing `/proc/$(pgrep kubelet)/ns/net` with `/proc/1/ns/net` on a K3s node
- Unverified: that the kubelet ignores an image's `HEALTHCHECK`, settled by `rg -n -i healthcheck pkg/kubelet` at `k8s` and a pod of an image that declares one
- Unverified: why `tc-java` runs an inside check beside its outside one, settled by `git log -S InternalCommandPortListeningCheck` on a full clone
- Unverified: whether Swarm's start-first update waits on a task's health check, settled by `rg -n -i health manager/orchestrator/update/updater.go` in `moby/swarmkit`
