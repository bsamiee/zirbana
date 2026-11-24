# Docker Engine API 1.50 to newest

What Docker's Engine API gained, changed, deprecated, and removed from version 1.50 through 1.57, the newest any released or prereleased Engine serves, read on 2026-11-24 against what the engine at `HEAD` (`eb5b547`) sends and reads, and what phases [06] and [07] will ask of Docker. It repeats nothing of the audit `scratchpad/behind/docker.md` (F1 to F3, R1, R2, D1, D2, DEC1 to DEC3, refused rows [01] to [09]) or of `docs/research/docker-access.md`, `ready-probes.md`, `build-input.md`, `reachability.md`, and `this-computer.md` section 13 row [02], and names them where a finding bears on them.

Sources, each read at the source:
- `moby`: `moby/moby` at `docker-v29.10.0` (2026-11-13, API 1.57) and `main` at `e26b679` (2026-11-24), whose `MaxAPIVersion` is still `"1.57"` (`daemon/config/config.go:64`, `client/client.go:111`). The version history is `api/docs/CHANGELOG.md`, the same file at the tag and on `main`; `docs/api/version-history.md` exists at neither. No tag `docker-v29.11*` or `docker-v30*`, prerelease included, exists (`git ls-remote --tags`)
- Specifications: `api/docs/v1.49.yaml` to `v1.56.yaml` and `v1.57-swagger.yaml`, each flattened by `yq`/`jq` with parameters keyed by place and name and descriptions dropped, and diffed against the one before, so the 1.57 diff holds only what the OpenAPI 3.2 regeneration moved
- Release notes: `docker/docs` at `e9df242` (2026-11-24), `content/manuals/engine/release-notes/28.md` from 28.2.0 and `29.md` through 29.10.0
- `bollard-0.21.1` and `bollard-stubs-1.53.1-rc.29.3.1` under `~/.cargo/registry/src`, and `bollard` `master` at `b12ebd0` (2026-11-24), still `0.22.0` unreleased; crates.io's newest `bollard-stubs` is `1.53.2-rc.29.3.1` of 2026-11-15, and no stubs past API 1.53 exist
- Runs on this Mac: Colima's `default` profile serves Docker 29.5.2, API 1.54, minimum 1.40, on the containerd image store (`docker version`, `docker info`). A `docker:29.10.0-dind` container `zirbana-trial-api-b` ran each 1.55-to-1.57 trial, and it and its pulled image were removed after; Colima, Docker's settings, and launchd were left as found

Paths are `moby <path>:<line>` at `docker-v29.10.0` unless a ref is named, and repository paths are at `HEAD`.

Counts over the 39 rows of section 02 (44 bullets of the version history, the six Swarm bullets of 1.52 in one row): 0 `use`, 2 `capability`, 1 `superseded`, 3 `watch`, 33 `none`. Section 03 adds 13 rows the version history does not hold: 2 `capability`, 2 `watch`, 9 `none`.

## [01]-[WHO_SERVES_WHAT]

| [API]  | [FIRST_ENGINE] | [DATE]     | [SOURCE]                                         |
| :----: | :------------- | :--------- | :----------------------------------------------- |
|  1.50  | 28.2.0         | 2025-05-28 | `moby@v28.2.0 api/common.go`                     |
|  1.51  | 28.3.0         | 2025-06-20 | `moby@v28.3.0 api/common.go`, to 28.5.2          |
|  1.52  | 29.0.0         | 2025-11-10 | `moby@docker-v29.0.0 daemon/config/config.go`    |
|  1.53  | 29.2.0         | 2026-01-26 | `moby@docker-v29.2.0 daemon/config/config.go`    |
|  1.54  | 29.3.0         | 2026-03-05 | to 29.5.3, Colima 0.10.3's guest (29.5.2) among them |
|  1.55  | 29.6.0         | 2026-06-18 | to 29.7.2                                        |
|  1.56  | 29.8.0         | 2026-09-03 | to 29.9.3                                        |
|  1.57  | 29.10.0        | 2026-11-13 | newest release, and `main`                       |

- Colima's newest release is still v0.10.3 of 2026-06-04 (`gh release list -R abiosoft/colima`), so decision [429]'s replacement brings 29.5.2 at 1.54 again
- Run: `/v1.54/_ping` answered `OK` on the Mac's 29.5.2, and `/v1.55/_ping` and `/v1.57/_ping` answered 400 `{"message":"client version 1.55 is too new. Maximum supported API version is 1.54"}`, which `zirbana_planner::access::outdated` (`crates/planner/src/access.rs:54`) reads as outdated

## [02]-[EVERY_ENTRY]

| [VERSION] | [CHANGE]                                                                                                     | [MARK]       | [BEARS_ON]                                                                                                     |
| :-------: | :----------------------------------------------------------------------------------------------------------- | :----------- | :------------------------------------------------------------------------------------------------------------- |
|   1.50    | `GET /info` adds `DiscoveredDevices` (CDI)                                                                   | `none`       | No device field in `SHAPE.md`                                                                                  |
|   1.50    | `DELETE /images/{name}` takes `platforms`                                                                    | `capability` | 4.5, phase [07], owner's                                                                                       |
|   1.50    | `GET /info` omits `BridgeNfIptables`, `BridgeNfIp6tables`                                                    | `none`       | The engine reads no `/info`                                                                                    |
|   1.50    | `GET /images/{name}/json` omits ten container-only `Config` fields                                           | `none`       | The engine reads `RepoDigests` alone of an image (`crates/drivers/src/docker.rs:185`)                          |
|   1.51    | `GET /images/json` sets `Containers` to a real count, where it was -1                                        | `capability` | 4.5, phase [07], owner's                                                                                       |
|   1.51    | `NetworkSettings.Bridge` deprecated                                                                          | `none`       | Not read                                                                                                       |
|   1.51    | `KernelMemoryTCP` of update and inspect deprecated                                                           | `none`       | `bollard-stubs` 1.53 holds no such field, and `resources!` matches every field it holds                        |
|   1.51    | `KernelMemoryTCP` of `/info` deprecated                                                                      | `none`       | Not read                                                                                                       |
|   1.51    | `Parent`, `DockerVersion` of image inspect deprecated                                                        | `none`       | Not read                                                                                                       |
|   1.51    | `Config.DockerVersion` of plugins and images deprecated                                                      | `none`       | Not read                                                                                                       |
|   1.52    | `GET /images/{name}/get` takes several `platform`                                                            | `none`       | An image reaches a machine through the tunnelled registry, by digest (`DESIGN.md` section 09.2)               |
|   1.52    | `POST /images/load` takes several `platform`                                                                 | `none`       | Same                                                                                                           |
|   1.52    | `GET /events` drops `status`, `id`, `from`                                                                   | `none`       | Decision [229]: no event stream                                                                                |
|   1.52    | `GET /networks/{id}` adds IPAM `Status`                                                                      | `none`       | The engine inspects no network                                                                                 |
|   1.52    | An empty `PortBindings` list is still filled at start, now with a warning at create, and a later API drops it | `watch`      | 4.3, phase [06]                                                                                                |
|   1.52    | Image inspect omits unset `Config` fields                                                                    | `none`       | Not read                                                                                                       |
|   1.52    | Image inspect omits empty `Parent`, `Comment`, `DockerVersion`, `Author`                                     | `none`       | Not read                                                                                                       |
|   1.52    | Container inspect omits an empty `Config.OnBuild`                                                            | `none`       | Not read; decision [434] hashes the sent body, never an inspect                                                |
|   1.52    | Container inspect drops the top-level `NetworkSettings` fields of the default bridge                         | `none`       | Not read; containers join the project's network by alias (decision [213])                                      |
|   1.52    | `KernelMemoryTCP` removed from update and inspect                                                            | `none`       | As 1.51                                                                                                        |
|   1.52    | `KernelMemoryTCP` removed from `/info`                                                                       | `none`       | Not read                                                                                                       |
|   1.52    | `GET /events` negotiates `application/x-ndjson` or `application/json-seq`                                    | `none`       | Decision [229]                                                                                                 |
|   1.52    | `POST /containers/create` refuses `Config.MacAddress`                                                        | `none`       | Not sent (`crates/planner/src/docker.rs:93-138`)                                                               |
|   1.52    | Services and tasks carry `SwapBytes`, `MemorySwappiness` (six bullets)                                       | `none`       | Swarm                                                                                                          |
|   1.52    | `GET /containers/{id}/stats` adds `os_type`                                                                  | `none`       | Decision [228] reads `networks` alone (`crates/drivers/src/docker/deadline.rs:25`)                             |
|   1.52    | `GET /system/df` adds per-type usage and `verbose`                                                           | `none`       | No command reports disk use                                                                                    |
|   1.52    | `GET /system/df` legacy fields deprecated, gone from 1.53                                                    | `none`       | Not read                                                                                                       |
|   1.53    | `GET /info` adds `NRI`                                                                                       | `none`       | Not read                                                                                                       |
|   1.53    | `GET /events` also serves `application/jsonl`                                                                | `none`       | Decision [229]                                                                                                 |
|   1.53    | Image inspect adds `Identity` (pull repository, build ref, signature)                                        | `none`       | No spec line verifies a signature; decision [217] keys an image by digest                                      |
|   1.53    | `POST /grpc` and `POST /session` deprecated                                                                  | `superseded` | 4.1, open row [120], decision [394], `crates/drivers/src/docker.rs:215-226`                                    |
|   1.54    | `GET /images/json` takes `identity`, which needs `manifests=1`                                               | `none`       | As 1.53 `Identity`                                                                                             |
|   1.54    | `POST /networks/{id}/connect` applies `EndpointSettings.MacAddress`                                          | `none`       | No connect call; no MAC stated                                                                                 |
|   1.55    | `GET /images/{name}/attestations`                                                                            | `none`       | No spec line reads an SBOM or provenance; no `bollard` member                                                  |
|   1.55    | `POST /containers/{id}/update` applies the five per-device blkio lists                                       | `watch`      | 4.2, audit F1, decision [214], `crates/planner/src/docker.rs:239-258`                                         |
|   1.56    | `GET /containers/json` takes an `annotation` filter                                                          | `none`       | Decision [212] lists by label                                                                                  |
|   1.56    | `HostConfig.Umask` on create                                                                                 | `none`       | No spec field; not in `bollard-stubs` 1.53; section 03 row [07]                                               |
|   1.57    | `die` events carry `restarting`                                                                              | `none`       | Decision [229]                                                                                                 |
|   1.57    | The specification is OpenAPI 3.2, with a generated Swagger 2.0 beside it                                     | `watch`      | 4.6, ledger row [14]                                                                                           |

No row is `use`. Each call the engine makes was read against every row: `list_containers` with `label` and `name` filters, `inspect_container`, `list_networks`, `inspect_registry_image`, `inspect_image`, `create_image`, `create_network`, `remove_network`, `create_container`, `start_container`, `stop_container`, `wait_container` with `removed` and `not-running`, `rename_container`, `update_container`, `remove_container`, one-shot `stats`, quiet `build_image`, `ping`, `list_volumes`, `remove_volume` (`crates/drivers/src/docker.rs`, `docker/*.rs`, `tend.rs`). No entry from 1.50 to 1.57 answers in one call what the engine reads in two, or removes a workaround the engine holds.

## [03]-[OUTSIDE_THE_HISTORY]

Changes the specifications, the daemon's version gates (`git grep '"1\.(49|5[0-9])"'` over non-test Go at the tag), or the release notes hold, and `api/docs/CHANGELOG.md` does not:

| [INDEX] | [SINCE]        | [CHANGE]                                                                                                                                       | [SOURCE]                                                                                          | [MARK]       |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------ | :----------- |
|  [01]   | Engine 29.2.0  | The socket serves gRPC natively over h2c with prior knowledge, BuildKit's `moby.buildkit.v1.Control` among it, with no version path          | `moby daemon/command/httphandler.go:38-47`, `daemon/command/daemon.go:343-357`                    | `capability` |
|  [02]   | API 1.54       | `GET /containers/{id}/logs` answers JSON lines when `format=json` or an `Accept` of JSON lines is sent, marked experimental                    | `moby daemon/server/router/container/container_routes.go:226-240`, `:259-263`                     | `capability` |
|  [03]   | Engine 29.0.0  | The containerd image store is the default of a fresh install                                                                                   | `moby daemon/image_store_choice.go:15-31`, release notes 29.0.0                                   | `watch`      |
|  [04]   | Engine 29.10.0 | Loopback registries stop being insecure once `insecure-registries` is set explicitly                                                           | release notes 29.10.0, moby#53868                                                                 | `watch`      |
|  [05]   | API 1.52       | `ContainerSummary.Health` (`Status`, `FailingStreak`) in a container list                                                                      | `api/docs/v1.52.yaml`, `container_routes.go:147-151`                                              | `none`       |
|  [06]   | API 1.52       | Container inspect adds `Storage.RootFS.Snapshot`, and `GraphDriver` is null under the containerd store                                         | `api/docs/v1.52.yaml`, release notes 29.0.0                                                       | `none`       |
|  [07]   | API 1.56       | `Umask` sent below 1.56 is dropped with no warning, and inspect below 1.56 hides it                                                            | `container_routes.go:780-783`, `daemon/server/router/container/inspect.go:38-41`                  | `none`       |
|  [08]   | API 1.52       | `error` and `progress` leave the stream models of pull, push, and build; the daemon still writes `error` beside `errorDetail`                  | `api/docs/v1.52.yaml`, `daemon/internal/streamformatter/streamformatter.go:45-56`                 | `none`       |
|  [09]   | API 1.52       | `Network` splits into `NetworkSummary` for a list and `NetworkInspect`, which alone holds `Containers`                                         | `api/docs/v1.52.yaml`                                                                             | `none`       |
|  [10]   | API 1.52       | `AuthConfig.email` leaves the specification                                                                                                    | `api/docs/v1.52.yaml`                                                                             | `none`       |
|  [11]   | Engine 29.10.0 | JSON stream errors carry an HTTP status in `errorDetail.code`                                                                                  | release notes 29.10.0, moby#54133                                                                 | `none`       |
|  [12]   | Engine 29.10.0 | Experimental daemon-run one-shot and cron jobs, behind `--enable-extension org.mobyproject.jobs.v0`                                            | release notes 29.10.0                                                                             | `none`       |
|  [13]   | Engine 29.3.0  | The daemon's default minimum API falls from 1.44 to 1.40                                                                                       | release notes 29.3.0, `daemon/config/config.go:69`                                                | `none`       |

Why each `none` of this table bears on nothing:
- [05] A list with `Health` saves no call: the `{ exec }` gate reads one container by name either way (`crates/drivers/src/docker/probe.rs:70-78`), and audit D1 reads its exit from the same inspect. Run on 29.10.0: `/v1.51/containers/json` answered `"Health":null`, and `/v1.53` answered `{"Status":"healthy","FailingStreak":0}`
- [06], [09], [10] Nothing of them is read or sent
- [07] Run on 29.10.0: a create with `"Umask":18` at `/v1.53` answered no warning and inspect at `/v1.57` read `null`, where the same create at `/v1.57` read `18`. The engine cannot send it, since `bollard-stubs` 1.53's `HostConfig` holds no `umask`
- [08] `bollard-0.21.1 src/image.rs:138-146`, `:513-521`, and `:739-742` read `errorDetail`, so a stream failure stays `DockerStreamError` at every version
- [11] `bollard-0.21.1` keeps `errorDetail.message` alone in `DockerStreamError { error }`, so the code reaches no caller
- [12] It needs a daemon flag, and decision [211] writes no daemon setting
- [13] The engine names a version above both floors

## [04]-[FINDINGS]

Ranked by what each removes or completes.

### 4.1 `superseded`: the BuildKit route `bollard` rides is replaced by gRPC on the socket itself, served from the release that first serves 1.53

- Bears on open row [120], decision [394], `crates/drivers/src/docker.rs:215-226` (`built`), and audit DEC3, which recorded the deprecation and proposed `docker buildx bake` as a helper
- Deprecated: `POST /grpc` and `POST /session` at 1.53 (`moby api/docs/CHANGELOG.md:75`). The daemon's own words name the replacement: "The Engine now properly supports HTTP/2 and h2c requests and can serve gRPC without this endpoint. Clients should establish gRPC connections directly over HTTP/2" (`moby daemon/server/router/grpc/grpc.go:1-6`, `daemon/server/router/session/session.go:13-14`), and "New clients should use native gRPC over the Docker socket instead", citing docker/buildx#3369 and #3780 (`daemon/server/router/grpc/grpc_routes.go:41-49`)
- Replacement: since Engine 29.2.0 (moby#50744, merged 2025-12-12, an ancestor of `docker-v29.2.0` and not of `docker-v29.1.5`) the daemon serves HTTP/1, HTTP/2, and h2c on its listener (`daemon/command/daemon.go:343-348`) and hands each HTTP/2 request whose `Content-Type` starts `application/grpc` to a gRPC server holding BuildKit's controller (`daemon/command/httphandler.go:38-47`, `daemon.go:356-357`, `daemon/internal/builder-next/builder.go:148-149`). BuildKit's `Control` service holds `Solve` and the bidirectional `Session` stream (`bollard-buildkit-proto-0.8.1 resources/moby/buildkit/v1/control.proto:14-19`), so secrets, file sync, and cache export ride `Control.Session` with no `/session` upgrade
- Run on this Mac's Docker 29.5.2: `curl --http2-prior-knowledge --unix-socket <colima default>/docker.sock -H 'content-type: application/grpc' -H 'te: trailers' --data-binary <5 zero bytes> http://localhost/moby.buildkit.v1.Control/ListWorkers` answered `HTTP/2 200`, `grpc-status: 0`, and a worker whose executor is `containerd`. The path holds no `/v1.xx`, so the version prefix of decision [202] does not apply to it
- Fact for the version: the first release serving 1.53 is the first serving this route (29.2.0), so an engine that names 1.53 or later meets no daemon without it
- What still rides the deprecated endpoints: `bollard` 0.21.1 and `master` upgrade `/grpc` and `/session` with `Upgrade: h2c` (`bollard@b12ebd0 src/grpc/mod.rs:1959-1966`, `src/grpc/driver/moby.rs:76-83`), and no branch or open pull request of `bollard` speaks prior-knowledge h2c
- What it opens for phase [07]: the engine's own BuildKit client, `bollard-buildkit-proto`'s generated `Control` client over a connector that opens the same Unix stream, or the `russh` stream to a machine's socket, that decision [202]'s transport opens, serves the builds decision [394] sends to `docker buildx`. It brings `tonic` 0.14 and `prost` 0.14 (`bollard-buildkit-proto-0.8.1 Cargo.toml:50-60`) and `hyper`'s `http2` feature, none of them a ledger row, and the session's file sync, secrets, and auth providers are written by the engine, where `bollard`'s are behind `buildkit_providerless` and its `time` or `chrono` requirement (ledger row [14])
- Amended open row [120], for the owner: "An image build is one quiet call of Docker's `/build` where it needs no session, and otherwise one `Control.Solve` with its `Control.Session` over gRPC on the daemon's own socket, which Docker serves from 29.2.0 in place of the `/grpc` and `/session` it deprecates at 1.53, or `docker buildx` as a helper, whose docker driver takes the same route"

### 4.2 `watch`: from 1.55 an update applies the per-device blkio lists, so the hash's partition of resources depends on the version the engine names

- Bears on audit F1's `resources!` partition (`fixed:` holds `blkio_weight_device`, `blkio_device_read_bps`, `blkio_device_write_bps`, `blkio_device_read_iops`, `blkio_device_write_iops`), decisions [214] and [218], and `crates/planner/src/docker.rs:239-258`
- Source: below 1.55 the update handler sets all five to `nil` before it applies anything (`moby daemon/server/router/container/container_routes.go:523-529`)
- Run on 29.10.0: `POST /v1.53/containers/<id>/update` with `{"BlkioDeviceReadBps":[{"Path":"/dev/vda","Rate":1048576}]}` answered `{"Warnings":null}` and inspect read `null`; the same at `/v1.55` read `[{"Path":"/dev/vda","Rate":1048576}]`, and `{"BlkioDeviceReadBps":[]}` at `/v1.57` cleared it to `[]`, which `limited`'s comparison with `Default::default()` reads as unset
- What the engine observes: at 1.53, audit F1's partition is right, and a stated per-device limit could only be a recreate. The day the engine names 1.55 or later, those five fields move from `fixed:` to `updated:` in the same commit, or every plan recreates a container whose only change is one of them. No `SHAPE.md` field states blkio today, so no plan changes until one does
- For the rebuilder landing F1: the macro's doc comment names the version its partition holds for, "at the API version the engine names", as F1 writes, and a test row at 1.53 holds a held `blkio_device_read_bps` as a recreate

### 4.3 `watch`: an empty `PortBindings` list warns at create and stops binding in a later API, which phase [06] meets with its first published port

- Bears on phase [06]'s create body of a part whose port this computer reaches, and on `crates/drivers/src/docker.rs:172-175`, `:198`, and `:204`, which drop the `ContainerCreateResponse` and its `warnings`
- Source: `handlePortBindingsBC` fills each empty list with one binding of empty `HostIp` and `HostPort`, warns from 1.52 "Following container port(s) have an empty list of port-bindings: … Such bindings will be discarded in a future version", and holds commented out the drop "for the API version that ships in 30.x" (`moby container_routes.go:1000-1036`, issue moby#51727)
- Run on 29.10.0: a create at `/v1.53` and at `/v1.57` with `{"80/tcp":[]}` each answered that warning, and inspect read `[{"HostIp":"","HostPort":""}]`
- What phase [06] writes: each published port as an explicit binding, `HostIp` and `HostPort` stated, never `[]`, so the body means the same under 29.x and the API of 30.x and its hash holds. A warning Docker answers at create reaches no person while the driver drops the response, the rootless discards of `research/docker-access.md` section 04.3 rows [04] and [05] among them

### 4.4 `capability`: a container's logs as JSON lines, from 1.54, experimental

- Bears on phase [09]'s `logs` act, which `DESIGN.md` section 11 counts as a renewal, and on decision [411], whose failed gate leaves a container for a person to read
- Source: from 1.54 the logs handler answers JSON lines when `format=json` is sent or the `Accept` header names `application/jsonl`, `application/x-ndjson`, or `application/json-seq` (`moby container_routes.go:186-190`, `:226-240`, `:259-263`), marked "currently experimental … Change this to API 1.55 once the remaining parts are completed", and the gate still reads 1.54 at 29.10.0. The version history does not list it and the specification holds no response schema
- Reach: `bollard-stubs` 1.53's `LogsOptions` holds no `format`, and `bollard` sends no `Accept`, so its multiplexed-stream decoder stays right at every version. The engine reaches it only by a request `bollard` does not type
- Placement: phase [09], once Docker documents it; nothing earlier reads a container's logs

### 4.5 `capability`: removing images no container runs, by one list, owner's

- Bears on phase [07], where each release pulls a new app image by digest onto a machine and no spec line removes an old one (`DESIGN.md` sections 09.2 and 09.3, `rg -i 'prune|image.{0,30}remov'` over `docs/` found none)
- Source: from 1.51 `GET /images/json` counts each image's containers where it wrote -1 (`moby daemon/server/router/image/image_routes.go:521`), and from 1.50 `DELETE /images/{name}?platforms=` removes one platform's content of a multi-platform image (`image_routes.go:340-345`)
- Run on 29.10.0: `/v1.51/images/json` read `"Containers":2` for an image two containers ran, and `/v1.50` read `-1`
- Reach: `bollard-stubs` 1.53 holds `ImageSummary.containers` and `RemoveImageOptions.platforms` (`query_parameters.rs:2525-2530`)
- What the owner holds: whether `tend` on a machine removes release images that no container runs and that no rollback keeps. Nothing is written until a decision states it

### 4.6 `watch`: Moby publishes no per-version Swagger 2.0 after 1.57, which is the file `bollard-stubs` is generated from

- Bears on ledger row [14] and when the engine can read a model past 1.53
- Source: "Future API versions won't get a per-version Swagger 2.0 copy, so update tooling that depends on these files to use the OpenAPI 3.2 specifications" (release notes 29.10.0, moby#53630); `api/swagger.yaml` stays a generated Swagger 2.0. `bollard`'s generator reads `moby/moby/docker-v29.4.1/api/docs/v1.53.yaml` with swagger-codegen 2.4.53 (`bollard@b12ebd0 codegen/swagger/pom.xml:13`, `:28`)
- `bollard` `master` names `API_DEFAULT_VERSION` 1.53 (`src/docker.rs:101-104`) and pins `bollard-stubs = "=1.53.1-rc.29.3.1"` (`Cargo.toml:67`) although `1.53.2-rc.29.3.1` was published for it on 2026-11-15 (#852); no issue or pull request asks for 1.54 or later. A move to 0.22.0 gives the engine no model past 1.53

### 4.7 `watch`: the containerd image store is the default of a fresh install, and the engine reads nothing it changes

- Source: from 29.0.0 a fresh daemon chooses containerd, and a graph driver stays where chosen or already in use (`moby daemon/image_store_choice.go:15-31`; recorded in `research/one-machine.md:281`). This Mac's guest runs it (`DriverStatus` `io.containerd.snapshotter.v1`)
- What changes in an answer, run on 29.10.0's containerd store: an image's `Id` is its index digest, equal to the digest in `RepoDigests` (`sha256:a7dbc319…` for `busybox:1.37` in both), where a graph driver's `Id` is the config digest; `GET /images/json?manifests=1` lists each platform and each attestation manifest; container inspect carries `Storage` and a null `GraphDriver`; and image inspect's `Size` counts the unpacked snapshot only from 29.8.0 (release notes 29.8.0, moby#53426)
- What the engine observes: nothing. `Change::Pull` reads `RepoDigests` (`crates/drivers/src/docker.rs:185`), which holds the pulled digest under both stores, and nothing reads `Id`, `Size`, `GraphDriver`, or manifests

### 4.8 `watch`: a machine whose owner configured `insecure-registries` refuses the tunnelled registry on loopback, from 29.10.0

- Bears on phase [07]'s tunnelled registry, reached from a machine at a loopback port by an SSH remote forward (`DESIGN.md` section 09.2, `ARCHITECTURE.md:121`), and on decision [211], which writes no daemon setting
- Source: "If you explicitly configure `insecure-registries` … Docker Engine no longer automatically treats loopback addresses (`127.0.0.0/8` and `::1/128`) as insecure registries … When `insecure-registries` is omitted, loopback registries remain insecure by default" (release notes 29.10.0, moby#53868)
- What the engine observes: a pull over plain HTTP from `127.0.0.1:<port>` passes on a machine of the baseline, which writes no `daemon.json`, and fails with Docker's TLS error on an owned machine whose `daemon.json` lists any insecure registry, which the plan of phase [07] reads no setting to foresee

## [05]-[THE_VERSION_THE_ENGINE_NAMES]

- A version past 1.53 is served by released Engines today: 1.54 from 29.3.0, and 1.57 by 29.10.0 of 2026-11-16, the newest release; `main` still serves 1.57, and no 29.11 or 30 release candidate exists
- What naming each refuses, beyond the Docker 29.1 and older that 1.53 refuses: 1.54 adds 29.2.x; 1.55 adds every 29.3 to 29.5 release, Colima 0.10.3's guest at 29.5.2 among them, so every Mac's guest refuses the engine and decision [429]'s replacement brings 29.5.2 back; 1.57 refuses all but 29.10.0
- What a version past 1.53 changes in what the engine sends or reads, from section 02 and the gates of section 03: at 1.54, nothing, since `identity` needs a parameter `bollard-stubs` 1.53 lacks, no connect call is made, and the JSON logs need an `Accept` `bollard` never sends; at 1.55, the per-device blkio lists an update applies (4.2), which no writer states; at 1.56 and 1.57, nothing the engine can send through `bollard-stubs` 1.53 or reads
- The engine should name 1.53: the newest version its models are generated for (`bollard-stubs` 1.53, and `bollard`'s own `API_DEFAULT_VERSION`), the version whose first release also first serves gRPC on the socket (4.1), and below the 1.54 that the Mac's guest caps it at. Naming 1.54 changes no answer and refuses 29.2.x; naming 1.55 or later refuses every Mac
- What moves the number: a guest that runs the pinned 29.10.0 (audit DEC2's Lima route with the pinned script, or a Colima release past v0.10.3 whose image brings 29.6 or later) lifts the Mac's cap to 1.57, and models past 1.53, which `bollard` does not plan, give the engine a field past 1.53 to send. With the cap lifted and no new models, 1.57 gives the engine the per-device blkio update alone, and decision [200]'s refusal then names every Linux computer below 29.10.0

## [06]-[FOR_THE_REBUILDER]

1. Land nothing from this range in `drivers` now: no entry gives a call that replaces one the engine makes
2. When audit F1 lands, keep the five per-device blkio lists under `fixed:` at 1.53 and state in the macro's comment that they move to `updated:` with the commit that names 1.55 or later (4.2)
3. Keep 1.53 in decision [200] with the facts of section 05, and record 4.1's route in open row [120] for phase [07]
4. Phase [06] writes every published port as an explicit binding (4.3)

## [07]-[UNVERIFIED]

- Unverified: that a whole BuildKit build, `Control.Solve` with a `Control.Session` serving file sync and a secret, runs over h2c on Docker 29.5.2's socket with no `/session`, settled by `buildctl --addr unix://<colima default>/docker.sock build --frontend dockerfile.v0 --local context=. --local dockerfile=. --secret id=s,src=<file>` of a `RUN --mount=type=secret` Dockerfile, with buildctl v0.35.1 run on the Mac, its image tagged `zirbana-trial-grpc` and removed after
- Unverified: that h2c with prior knowledge passes through the `russh` stream forward of a machine's socket, settled by the `curl --http2-prior-knowledge` call of 4.1 through `ssh -L <sock>:/var/run/docker.sock` to a Docker 29.10.0 host
- Unverified: whether `tonic` 0.14 with `default-features = false` and a custom connector passes `deny.toml` with no second `hyper`, `http`, or `tower`, settled by a scratch manifest naming `bollard-buildkit-proto = "0.9.2"` and `tonic = { version = "0.14", default-features = false, features = ["transport"] }` and `cargo deny check` against the repository's `deny.toml`
- Unverified: which Docker version buildx's docker driver needs for the native route of docker/buildx#3369 and #3780 and whether it falls back to `/grpc` on an older daemon, settled by reading `driver/docker/driver.go` of `docker/buildx` at v0.39.1
- Unverified: whether the JSON logs of 4.4 hold a schema of their own (stream, timestamp, attributes) stable across 29.8 to 29.10, settled by `curl --unix-socket <sock> 'http://l/v1.54/containers/<id>/logs?stdout=1&stderr=1&format=json'` against 29.5.2 and 29.10.0 and a diff of `moby daemon/logger/logstream` at both tags
- Unverified: whether Docker 30's first API drops an empty `PortBindings` list as `handlePortBindingsBC` comments, settled by `moby/moby` `main`'s `container_routes.go` once a `docker-v30*` tag exists
