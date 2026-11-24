# Docker access audit

Audit of how the engine reaches and drives Docker at `HEAD` (`b9c39e9`), read on 2026-11-24 against Moby at `docker-v29.10.0` (API 1.57, sparse clone), `bollard` 0.21.1 in `~/.cargo/registry/src` and `bollard` `master` at `b12ebd0` of 2026-11-24 (still 0.22.0, unreleased), Lima `v2.3.0`, Ryuk `0.14.0`, testcontainers-rs `0.28.0`, buildx `v0.39.1`, BuildKit `v0.35.1`, and Apple `container` `1.7.1`. It repeats nothing of `docs/research/docker-access.md`, `this-computer.md`, `ready-probes.md`, `reachability.md`, `build-input.md`, or `phase-05-plan.md`. Two runs on this Mac, each on Colima's default profile (Docker 29.5.2) and each removed after: a `docker:29.10.0-dind` container `zirbana-trial-ulimits` started with `--default-ulimit nofile=1024:2048`, its pulled image removed with it, and `docker buildx bake -f - --print` over a JSON definition with no build.

Moby paths are `moby <path>:<line>` at `docker-v29.10.0`. `bollard` paths are `bollard-0.21.1 <path>:<line>` or `bollard@b12ebd0 <path>:<line>`.

Counts: 3 `fault`, 2 `reduction`, 2 `depth`, 3 `decision`, 9 `refused`.

## [01]-[FAULT]

### F1. A daemon's default ulimits recreate every container on every plan, and the config hash drops fields Docker never updates

- Bears on `crates/planner/src/docker.rs:239-258` (`resources!`, `fixed`, `limited`), `:207` (`planned`), and decision [214]
- What stands: `limited` marks a held container for a recreate when any field of `ContainerUpdateBody` holds a value past its default, `ulimits` among them, and `fixed` clears all of those fields from the hash on the premise that "the cleared fields are the ones Docker changes in place"
- Run: under `dockerd --default-ulimit nofile=1024:2048` (Docker 29.10.0, API 1.57), `docker inspect` of a container created with no ulimit printed `HostConfig.Ulimits` `[{"Name":"nofile","Hard":2048,"Soft":1024}]`, `Init` null, `OomKillDisable` false. Inspect merges the daemon's defaults into the reported host config (`moby daemon/inspect.go:89-90`, `daemon/oci_linux.go:1093-1106`). On such a daemon `limited` is true for every container of the project, so `plan` names `Change::Recreate` for each on every run and `apply` never converges
- Source: Moby's update applies `BlkioWeight`, the five per-device blkio lists, `CPUShares`, `NanoCPUs`, `CPUPeriod`, `CPUQuota`, `CpusetCpus`, `CpusetMems`, `Memory`, `MemorySwap`, `MemoryReservation`, `CPURealtimePeriod`, `CPURealtimeRuntime`, `PidsLimit`, and the restart policy alone (`moby daemon/container/container_unix.go:244-335`), and drops the per-device blkio lists below API 1.55 (`moby daemon/server/router/container/container_routes.go:523-529`). `cgroup_parent`, `devices`, `device_cgroup_rules`, `device_requests`, `memory_swappiness`, `oom_kill_disable`, `init`, `ulimits`, `cpu_count`, `cpu_percent`, `io_maximum_iops`, and `io_maximum_bandwidth` are fixed at create, so a change of any of them is a recreate that the hash must see
- Replacement, which keeps the exhaustive pattern that fails the build on a new field:

```rust
/// Reads over each resource field of `ContainerUpdateBody`: those Moby's update applies at the API version the engine names
/// (`daemon/container/container_unix.go:244-335`), and those it fixes at create.
macro_rules! resources {
    (updated: $($updated:ident),+; fixed: $($ignored:ident),+) => {
        /// A host config with its restart policy and each resource Docker updates in place cleared.
        fn fixed(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, $($updated: None,)+ ..host } }

        /// Whether a host config holds a resource Docker updates in place past the zero, empty text, or `false` it reports for one a body leaves out.
        fn limited(host: &HostConfig) -> bool {
            let ContainerUpdateBody { restart_policy: _, $($updated: _,)+ $($ignored: _),+ } = ContainerUpdateBody::default();
            $(host.$updated.as_ref().is_some_and(|value| <_ as PartialEq>::ne(value, &Default::default())))||+
        }
    };
}

resources! {
    updated: cpu_shares, memory, blkio_weight, cpu_period, cpu_quota, cpu_realtime_period, cpu_realtime_runtime, cpuset_cpus, cpuset_mems, memory_reservation,
        memory_swap, nano_cpus, pids_limit;
    fixed: cgroup_parent, blkio_weight_device, blkio_device_read_bps, blkio_device_write_bps, blkio_device_read_iops, blkio_device_write_iops, devices,
        device_cgroup_rules, device_requests, memory_swappiness, oom_kill_disable, init, ulimits, cpu_count, cpu_percent, io_maximum_iops, io_maximum_bandwidth
}
```

- Removes the recreate loop. Adds no type, no public item, and no line of output: every body the planner writes today leaves all 17 moved fields `None`, which `bollard-stubs` skips when it serializes, so every golden hash holds
- Tests: a pure row in `tests/src/docker.rs` whose held inspect matches every label and holds `ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".into()), soft: Some(1024), hard: Some(2048) }])` expects `Change::Unchanged` (oracle `moby daemon/inspect.go:89-90`), and the existing `memory_limit_set_by_hand_is_planned_as_a_recreate` stays. A live case in `plan_sees_a_hand_change.rs` runs `docker:29.10.0-dind` with `--default-ulimit` as `docker_answers_at_the_named_version.rs` runs its `28.0.4-dind`, and plans a fresh container `Unchanged`
- Decision [214] amended: "The config hash is SHA-256 over the RFC 8785 bytes of the `ContainerCreateBody` the driver sends, written by `serde_jcs`, with `labels`, `host_config.restart_policy`, and each resource Moby's update applies at the API version the engine names cleared (`moby daemon/container/container_unix.go:244-335`), and with the image as its row writes it. A resource Docker fixes at create, `init` and `ulimits` among them, stays in the hash"

### F2. A reference with no tag pulls every tag of its repository

- Bears on `crates/drivers/src/docker.rs:143-147` (`pulled`), called from `:189` and `crates/drivers/src/docker/probe.rs:46`
- What stands: `CreateImageOptions { from_image: image, ..default }` with no `tag`. `Container::image` is a bare `String` (`crates/document/src/local.rs:67`), and nothing refuses `image: 'nginx'`
- Source: "If neither a tag nor digest is specified, all tags are pulled" and "Tag or digest. If empty when pulling an image, this causes all tags for the given image to be pulled" (`moby api/swagger.yaml:9920`, `:9932`), "If reference is not tagged, all tags are pulled" (`moby daemon/containerd/image_pull.go:42`). `plan` meanwhile resolves the same text to `latest` through the distribution endpoint, so the digest check passes after gigabytes of other tags land
- Replacement, as Docker's own client does with `TagNameOnly`:

```rust
/// Pulls an image, its progress streamed and read no further. A reference that names neither a tag nor a digest pulls `latest`, since
/// Docker pulls every tag of one otherwise (`api/swagger.yaml:9920`).
async fn pulled(docker: &Docker, image: Option<String>) -> Result<(), Error> {
    let named = |image: &str| image.rsplit('/').next().is_some_and(|last| last.contains([':', '@']));
    let tag = image.as_deref().filter(|image| !named(image)).map(|_| "latest".to_owned());
    let options = CreateImageOptions { from_image: image, tag, ..CreateImageOptions::default() };
    docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await
}
```

- The last path segment decides it: `localhost:5000/app` holds its port before the last `/`, and `repo@sha256:…` holds `@`. Adds two lines. The other route, a refusal at check of a reference with no tag and no digest, is the owner's (it changes what a writer may state)
- Test: a case of `apply_brings_docker_to_local.rs` with `image` of a small repository written with no tag, which reads after `apply` that `list_images` with `reference=<repo>` holds one tag

### F3. A container that `AutoRemove` removes between a list and an inspect fails `plan` or `apply`

- Bears on `crates/drivers/src/docker.rs:110-113` (`observed`), `:159` (the `removed` closure of `changed`), and `:202` (`Change::Recreate`)
- What stands: each listed id is inspected with `?`, the `removed` closure inspects before its `gone`-wrapped stop, and a recreate inspects for the old id. Decision [406] makes ephemeral containers of `local` with `AutoRemove`, and Docker removes one the moment it exits (`moby daemon/start.go:125-126`, `daemon/monitor.go:352`). Any of them that exits between `plan`'s list and its inspect, or between `plan` and `apply`, answers 404, and the whole command fails
- Replacement:

```rust
// observed, in place of `.and_then(async |id| Ok(docker.inspect_container(&id, None).await?))`
stream::iter(ids).try_filter_map(async |id| match docker.inspect_container(&id, None).await {
    Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(None),
    held => Ok(Some(held?)),
}).try_collect().await
```

```rust
// changed, first line of `removed`
let held = match docker.inspect_container(name, None).await {
    Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => return Ok(()),
    held => held?,
};
```

- A recreate whose old container is gone takes the create path: `Change::Recreate(wanted)` reads the id through the same match and, on 404, runs `created(wanted.name.clone(), &wanted)` and `started(&wanted)` alone
- Removes three failure paths. Adds no type
- Test: a live case starts an ephemeral container of the project with `command: ['true']`, waits for its exit, and runs `apply` of a plan made before the exit, expecting `Ok`

## [02]-[REDUCTION]

### R1. The helper image joins the plan's pulls, and the probe's 404 branch goes

- Bears on `crates/drivers/src/docker/probe.rs:44-50` and `crates/planner/src/docker.rs:214-219`
- What stands: `apply` pulls `curlimages/curl` at its gate when a create answers 404, a pull `plan` never names, where decision [400] holds that each change `apply` makes is one `plan` names
- Replacement: the pulls of `planned` read the helper beside the container, its digest being the text after `@` of `probe.pin`:

```rust
let pulls = containers.iter().flat_map(|change| {
    let made = match change { Change::Create(made) | Change::Recreate(made) => Some(made), _ => None };
    let own = made.and_then(|made| made.body.image.as_deref().zip(made.body.labels.as_ref()?.get(IMAGE).map(String::as_str)));
    let helper = made.and_then(|made| made.helper.as_ref()?.image.as_deref()).and_then(|image| Some((image, image.rsplit_once('@')?.1)));
    own.into_iter().chain(helper)
});
```

and `probe.rs:44-51` becomes `let id = docker.create_container(None, helper.clone()).await?.id;`, with `pulled` leaving its imports
- Removes one branch, a second create call, and one import in `drivers`. The pull is checked against its digest by `Change::Pull`'s own read (`crates/drivers/src/docker.rs:185-191`)
- Test: the `tests/src/docker.rs` row of a `{ http }` container expects a second `Change::Pull` of the pin

### R2. The version rewrite leaves the transport with the `bollard` 0.22.0 release

- Bears on `crates/drivers/src/docker.rs:89` and the `PathAndQuery` import at `:18`, and decision [202]'s "until a `bollard` release sends the prefix itself"
- What stands: the closure rebuilds every URI as `/v1.53<path>`, since 0.21.1's `Uri::parse` writes `/v1.53<path>` and then `url.join(path)` with an absolute path replaces it (`bollard-0.21.1 src/uri.rs:35-44`)
- Source: `master` sets every connector, the custom transport among them, to `ApiVersion::pinned(client_version)` (`bollard@b12ebd0 src/docker.rs:790`, `:262-297`) and writes `url.set_path("/v{major}.{minor}{path}")` (`src/uri.rs:88-94`), from commit `d89a17a` of 2026-07-28. No release holds it: crates.io's newest is 0.21.1 of 2026-08-16
- Replacement on the bump, in the same commit, since the old rewrite would then send `/v1.53/v1.53/<path>`:

```rust
let (mut head, body) = request.into_parts();
head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
```

- The `Host` insert stays: Go's server refuses an HTTP/1.1 request with no `Host` header whatever its request target, and `hyper`'s `client::conn` sets none
- Removes one fallible URI build, one import, and the reason the comment at `:78-81` gives for keeping the rewrite in the transport
- Test: `every_request_names_the_version_and_the_host_over_a_connection_of_its_own` already reads the request line, and stays the oracle

## [03]-[DEPTH]

### D1. An `{ exec }` gate reads an exited container as exited, at once

- Bears on `crates/drivers/src/docker/probe.rs:70-78`, decisions [221] and [411]
- What stands: the loop polls `inspect_container` each second until `healthy`, so a container that exits at its start holds `apply` for all of `within` (60 s by default, decision [222]) and is reported `Unhealthy`, where the helper path reports `Unready::Exited` at once (`:59`)
- Replacement, from the same inspect, with `ContainerState::restarting` (`bollard-stubs-1.53.1-rc.29.3.1 src/models.rs:1645`) keeping a container its restart policy brings back:

```rust
let healthy = async {
    loop {
        let state = docker.inspect_container(&wanted.name, None).await?.state.unwrap_or_default();
        match (state.health.and_then(|health| health.status), state.running, state.restarting) {
            (Some(HealthStatusEnum::HEALTHY), _, _) => break Ok(()),
            (_, Some(false), Some(false) | None) => break Err(unready(Unready::Exited)),
            _ => time::sleep(Duration::from_secs(1)).await,
        }
    }
};
time::timeout(Duration::from_nanos(within.unsigned_abs()), healthy).await.map_err(|Elapsed { .. }| unready(Unready::Unhealthy))?
```

- Adds one arm, no type. Completes decision [411]'s failure naming for `{ exec }` as decision [410] completes it for the helper
- Test: a case of `ready_holds_until_the_probe_passes.rs` with `{ exec: ['true'], within: '60s' }` and `command: ['false']` expects `Unready::Exited` within 5 seconds

### D2. A stated resource is an update, never a recreate, once phase 06 states one

- Bears on `crates/planner/src/docker.rs:189-190` and `:205-211`, decisions [218] and [392]
- What stands: the comment holds that no container of `local` states a resource, so `limited` reads any held resource as one no update clears. Once phase 06 writes `memory` or `cpus` into a body, the held container reports it, `limited` is true, and every plan recreates it
- Replacement: `limited` compares the held updatable fields with the wanted ones, reading a wanted `None` as Docker's zero, and Docker's own fill of `MemorySwap` as twice `Memory` where a body states `Memory` and no swap (`moby daemon/daemon_unix.go:320-323`). A difference names `Change::Update` with a `ContainerUpdateBody` of the wanted updatable fields and the restart policy, and a held value the wanted body lacks stays a recreate, since an update cannot clear it (`moby daemon/container/container_unix.go:302-309` applies only a non-zero value)
- Owed with the phase 06 slice that first states a resource. F1's macro is the list both read

## [04]-[DECISION]

### DEC1. The engine names API 1.44, the floor of every field it sends, in place of 1.53

- Bears on decisions [200] and [202], ledger row [14], open row [151], and `crates/drivers/src/docker.rs:89`, `:97`
- What stands: 1.53 refuses Docker 29.1 and older: Docker 28.5.2 serves 1.51, 29.0.0 and 29.1.0 serve 1.52, 29.2.0 first serves 1.53, 29.3.0 serves 1.54 (`MaxAPIVersion` and `DefaultVersion` at each tag). GitHub's `ubuntu-24.04` runner holds 28.0.4 at 1.48
- Facts:
  - The one field of the create body gated above 1.24 is `Healthcheck.StartInterval`, zeroed in silence below 1.44 (`moby daemon/server/router/container/container_routes.go:676-680`). Image mounts need 1.48 (`:719-723`), `Umask` 1.56 (`:780-783`), and per-device blkio on update 1.55 (`:523-529`), and the engine sends none of them
  - Every call the engine makes exists by 1.44: `wait` conditions (1.30), one-shot `stats` (1.41), distribution inspect, label and name filters
  - 1.54 to 1.57 add an image `identity` parameter, attestations, an `annotation` filter, `Umask`, and `restarting` on `die` (`moby api/docs/CHANGELOG.md:16-66`). The engine reads none, and `restarting` is set with no version gate (`moby daemon/monitor.go:116-126`)
  - Docker 25.0.0 first serves 1.44 (`moby@v25.0.0 api/common.go`), and 29.10.0 still accepts down to 1.40 (`moby daemon/config/config.go:69`)
  - Negotiation through `negotiate_version` costs a `/version` call per client and lowers below the floor in silence (`bollard@b12ebd0 src/docker.rs:290-296`), so a fixed floor gives the same reach with no call
- Amended decision [200]: "The engine names Docker API 1.44, the lowest version that carries every field it sends, on every request, raises it in the commit whose field first needs a later one, and reports an older daemon's refusal, a status 400 whose text calls the client version too new, with the command that installs the pinned release on Linux, and on a Mac as the replacement of decision [429]"
- Code: `const VERSION: ClientVersion = ClientVersion { major_version: 1, minor_version: 44 };` in `drivers/src/docker.rs`, read at `:89` and `:97` in place of `API_DEFAULT_VERSION`, and `planner` keeps `bollard-stubs` 1.53 models, which read 1.44 answers since no model refuses an unknown or absent field
- What the owner holds: newest-only (`CLAUDE.md` section 02) reads against a floor below the newest API. The gain is CI on GitHub's runner and every Linux computer on Docker 25 to 29.1, and open row [151] closes

### DEC2. Lima alone in place of Colima on a Mac

- Bears on `ARCHITECTURE.md` section 03 row [02], decisions [206], [207], [210], [413], [416], [426], [429], [440], and `crates/drivers/src/docker/colima.rs`, `crates/planner/src/colima.rs`, `docker.pin`, `colima.pin`
- What Colima costs the engine, each from the decisions above: a second Go program and its pin, the `docker` client fetched only because Colima refuses to start without it on `PATH`, a Docker context written into `DOCKER_CONFIG` that `--activate=false` does not stop, saved-config semantics that forced the stop-then-start of [440], `--memory` as a float of GiB that forced the arithmetic of [426], and a guest frozen at the Docker of Colima's image (29.5.2), which forced the replacement path of [429]
- What Lima 2.3.0 gives in its place:
  - Its `docker-rootful` template is a YAML file of a provision script, a `docker.socket` drop-in setting `SocketUser` to the guest user, and a forward of `/var/run/docker.sock` to `{{.Dir}}/sock/docker.sock` (`lima-vm/lima@v2.3.0 templates/docker-rootful.yaml:28-38`, `:62-64`). The template installs by `curl -fsSL https://get.docker.com | sh` unpinned (`:34`); an engine-written file runs the script and release decision [203] already pins, so the Mac's guest runs 29.10.0 as Linux does
  - `memory` and `disk` in the YAML are parsed by `units.RAMInBytes` (`pkg/limayaml/validate.go:112-116`), so the planner writes bytes and decision [426]'s GiB formatting goes
  - `limactl list <name> --json` reports `status`, `cpus`, `memory`, and `disk` in bytes for a stopped instance too (`pkg/limatype/lima_instance.go:27-36`), where `colima status` exits 1 with no output for a stopped profile
  - No `docker` client is needed on the host
- Replacement: `planner` renders the instance's YAML (as it renders a property list), the driver runs `limactl start --name zirbana --tty=false <file>` under `LIMA_HOME=<engine>/lima`, reads `limactl list zirbana --json`, restarts by `limactl stop zirbana`, `limactl edit zirbana --cpus <n> --memory <GiB>` or a rewritten `lima.yaml`, then `limactl start zirbana`, and the socket becomes `<engine>/lima/zirbana/sock/docker.sock`. An outdated guest Docker is raised by the pinned script through `limactl shell zirbana sudo sh …`, the Linux path of decision [203]
- Removes `colima.pin`, `docker.pin`, `Packed::Member`, `Invocation`'s `DOCKER_CONFIG`, `mebibytes` and `gibibytes`, `Guest::Replace`, and `Observed::Outdated`'s delete step. Adds one YAML render in `planner`
- Cost: a first start downloads Lima's Ubuntu image and then Docker's packages inside the guest, so it needs the network twice and takes longer than Colima's prebuilt image; a trial settles by how much (Unverified below). The engine's agent under `start: 'login'` runs `limactl start zirbana --foreground`, which Lima's own autostart writes with `ProcessType Background` that decision [209] refuses, so the engine keeps writing its own property list
- What the owner holds: a change of helper program in `ARCHITECTURE.md` section 03, which changes what a Mac downloads on first use

### DEC3. Phase 07's build routes collapse to a quiet build and `docker buildx bake` as a helper

- Bears on open row [120], decision [394], and `ARCHITECTURE.md` section 02.2's build line
- Facts:
  - API 1.53 deprecates `POST /grpc` and `POST /session`, "will be removed in a future version" (`moby api/docs/CHANGELOG.md:75`), and `bollard`'s Moby BuildKit driver rides both (`bollard@b12ebd0 src/grpc/driver/moby.rs:76`, `src/grpc/mod.rs:1959`)
  - `bollard` `master` still stops `buildkit_providerless` with `compile_error!` without `time` or `chrono` (`src/grpc/mod.rs:86-88`), and its `ssl_providerless` now pulls `rustls-platform-verifier` 0.7.1 (`Cargo.toml:53`, `:88`), which `research/phase-05-plan.md` section 02.2 row [02] found refused by `deny.toml`. `build_image_with_session_providers` (`src/image.rs:723`) sits behind that same feature
  - `bollard`'s `DockerContainer` driver runs `buildctl dial-stdio` in a BuildKit container (`src/grpc/driver/docker_container.rs:257`), off the deprecated endpoints and behind the same feature
  - `docker buildx bake -f -` read a JSON definition of two targets with `dockerfile-inline` from standard input and printed it, run with buildx v0.39.0 on this Mac; buildx v0.39.1 is newest
- Amended open row [120]: "An image build is one quiet call of Docker's `/build` where it needs no session, and otherwise one `docker buildx bake -f -` of a JSON definition the engine writes, every image of an apply as one target of it, since Docker deprecates `/grpc` and `/session` at API 1.53 and `bollard`'s session needs `time` or `chrono` and a verifier `deny.toml` refuses". The `docker` client and buildx plugin then return as fetched helpers in phase 07, which DEC2 otherwise drops

## [05]-[REFUSED]

| [INDEX] | [CONSIDERED]                                                                                     | [FACT_AGAINST]                                                                                                                                                                                                                                                                                       |
| :-----: | :----------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `connect_with_unix` of `pipe`, or `hyper-util`'s pooled `Client`, in place of the closure        | 0.21.1 drops the version on every connector (`bollard-0.21.1 src/uri.rs:35-44`), and `with_request_modifier` cannot fail where a URI build can; the closure is the least code until R2. Decision [395] keeps no idle connection, so a pool buys nothing                                            |
|  [02]   | Joining hyper's connection future instead of `tokio::spawn`                                      | The connection must run after the transport returns, while `bollard` reads the body, and `hyper-util`'s own client spawns it the same way                                                                                                                                                          |
|  [03]   | `docker-api`, `shiplift`, `bollard-next`, `dockworker`, a client generated with `progenitor`     | `research/this-computer.md` section 03 found each stale or unversioned; `bollard-stubs` is already generated from Moby's specification. Peers: testcontainers-rs 0.28.0 and Vector call `bollard`'s own connectors with `API_DEFAULT_VERSION` (`bollard_client.rs:24-30`, `src/docker.rs:54-83`), so on 0.21.1 they send no version; cross, Kamal, and Coolify run the `docker` program; Omicron drives no Docker |
|  [04]   | The events stream for `plan`, `tend`, or the `{ exec }` gate                                     | The daemon replays at most 256 events (`moby daemon/events/events.go:14`), `since` reads the daemon's clock, which a Colima guest skews after a Mac sleeps, and decision [229] runs each reader at a moment of its own. `health_status` does match as a prefix (`daemon/events/filter.go:37-44`), so D1 reads the same answer from inspect |
|  [05]   | One compound call, `size=true`, or `system df` in place of list and inspect                      | No endpoint returns a restart policy or resources in a list (`ContainerSummary.HostConfig` holds `NetworkMode` and `Annotations`), sizes cost a layer walk, and the inspect is the price of decision [218]'s update in place, which Compose does not offer since its hash covers both                        |
|  [06]   | Prune endpoints for the session's removal, or `container prune --filter until` for an expiry     | One prune of a kind runs per daemon and a second answers 409 (`moby daemon/prune.go:25`, `:36-38`), a network prune logs a failed removal and returns none (`:121-123`), a volume prune skips a volume with driver options (`daemon/volume/service/service.go:226-229`), container prune skips a running container (`prune.go:64`), and Ryuk 0.14.0 lists and removes each object itself (`reaper.go:447-696`) |
|  [07]   | An image mount of a static probe and a `CMD` health check in place of the helper                 | It enters the create body and the hash, the check runs for the container's whole life, decision [381] gives `{ http }` and `{ tcp }` no health check, it needs API 1.48 (`container_routes.go:719-723`), and `curlimages/curl` is dynamically linked against its own root                       |
|  [08]   | Production defaults in the create body: `init`, `no-new-privileges`, read-only root, `cap_drop`, `ulimits`, `oom_score_adj`, `cgroup_parent`, `pids_limit` | `SHAPE.md` section 03.4 lets a writer state `image`, `command`, `env`, `lifetime`, `keep`, `port`, and `on` alone, so each is a default every consumer image takes unasked: a read-only root and `cap_drop: ALL` break the `postgres` entrypoint, which writes `/var/run/postgresql` and changes owners before it steps down; `no-new-privileges` breaks images that raise privilege through a setuid program; `init` and `ulimits` are fixed at create (F1) and change PID 1 of every image. Log rotation (`local`, 20 MiB × 5), `StopTimeout`, `StopSignal` (decision [378]), and `start_interval` (decision [221]) are set and whole |
|  [09]   | Apple `container` 1.7.1, OrbStack, Docker Desktop, checkpoint, live restore                      | Apple's tool serves an XPC API, no Docker Engine API, on macOS 26 alone (`apple/container@1.7.1 README.md:20`, `:107`); OrbStack and Docker Desktop are another owner's Docker, which `DESIGN.md` section 07.1 leaves unused, both under paid commercial licenses; checkpoint needs CRIU under experimental mode, and live restore is a `daemon.json` key decision [211] does not write |

## [06]-[UNVERIFIED]

- Unverified: that `hyper`'s `client::conn::http1` writes the absolute-form target `bollard` 0.22.0 builds for a custom transport and that Docker routes it, settled by a scratch manifest naming `bollard = { git = "https://github.com/fussybeaver/bollard", rev = "b12ebd0" }` running `every_request_names_the_version_and_the_host_over_a_connection_of_its_own` with R2's closure
- Unverified: which distributions ship `default-ulimits` with their own Docker package (Fedora's `moby-engine`, Amazon Linux's `docker`), settled by `docker run --rm fedora:43 sh -c 'dnf -y install moby-engine >/dev/null; cat /etc/sysconfig/docker'` and the same on `amazonlinux:2023` with `dnf install docker`
- Unverified: that a daemon with `"init": true` in `daemon.json` leaves `HostConfig.Init` null in an inspect, as the run read for a daemon without it, settled by `docker:29.10.0-dind --init` and `docker inspect -f '{{json .HostConfig.Init}}'` of a bare container inside it
- Unverified: DEC2's first start, its time, and that the pinned script installs 29.10.0 in Lima's Ubuntu image, settled by `LIMA_HOME=$(mktemp -d) limactl start --name zirbana-trial-lima --tty=false <yaml>` of a file holding `docker-rootful.yaml`'s keys with `sh install.sh --version 29.10.0` as its provision, then `limactl list zirbana-trial-lima --json`, `docker -H unix://$LIMA_HOME/zirbana-trial-lima/sock/docker.sock version`, and `limactl delete -f zirbana-trial-lima`
- Unverified: whether Lima rounds a `memory` that is no whole MiB for `vz`, which Apple requires, settled by the same start with `memory: "6442450945"` and the bytes `limactl list --json` reports
- Unverified: whether `docker buildx bake -f -` serves a build secret and a shared stage across two targets in one solve, settled by a bake of two `dockerfile-inline` targets sharing `FROM … AS deps` with `RUN --mount=type=secret` and `--progress=rawjson`, under `zirbana-trial-` tags removed after
- Unverified: the Docker release on GitHub's `ubuntu-24.04` image on this day, settled by `images/ubuntu/Ubuntu2404-Readme.md` of `actions/runner-images` at its newest `ubuntu24/*` release
