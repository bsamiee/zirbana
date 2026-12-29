# [DOCKER]

`zirbana-docker` brings the containers, networks and volumes of a project on one Docker Engine to the state you describe. It starts a new version beside the old one where both can run, and returns to the old one when the new one fails.

## [01]-[DEPLOY_A_SERVICE]

```toml
[dependencies]
bollard = "0.22"
nonempty-collections = "1.5"
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function starts or replaces a web server and returns its address on this computer. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::path::Path;

use bollard::models::ContainerCreateBody;
use nonempty_collections::NEVec;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Namespace, Project};
use zirbana_registry::PinnedImage;

async fn deploy(image: PinnedImage) -> Result<Option<SocketAddr>, NEVec<DockerError>> {
    const PORT: NonZero<u16> = NonZero::new(8080).unwrap();
    const BOUND: NonZero<usize> = NonZero::new(4).unwrap();
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");

    let service = ContainerSpec::service(&project, "web", image, &[(PORT, None)], ContainerCreateBody::default());
    let probe = Probe { check: Some(Check::Http { port: PORT, path: "/health".to_owned() }), within: Duration::from_secs(30), .. };
    let web = ContainerSpec { probe, drain: Duration::from_secs(20), ..service };

    let observed = docker.observe_project(&project, BOUND).await?;
    let plan = Plan::new(&project, &[web], &[], &observed)?;
    docker.apply_plan(&project, plan, BOUND).await?;

    let held = docker.container(&project.container_name("web")).await?;
    Ok(held.and_then(|held| ports::endpoint(&held, PORT, IpAddr::is_loopback)))
}
```

`PinnedImage::parse` reads a reference with a digest, and [zirbana-registry](../registry/README.md) finds the digest of a tag. `ContainerSpec::service` publishes ports on `127.0.0.1`, restarts the container after each exit and rotates its logs. `Host` also names an engine over SSH.

Set `ContainerSpec::fixed_ports` to assign concrete host ports to dynamically published bindings when a container is created. Its bindings keep those ports when Docker starts the same container again.

Set `ContainerSpec::allow_extra_networks` when other workloads attach their networks to this container. A plan still requires each declared network and its aliases. Extra attachments alone leave the container running.

List projects that share these networks in `Project::network_peers`. The planner accepts a peer container when its project label belongs to the same namespace, it has no session owner and Docker reports its attachment to the network ID. Cleanup leaves peer containers alone.

Invocations can share their project's network while a plan runs. Their project and session labels must match, and each invocation label must name the attached container.

Set `Project::journal` to the container labels that should accompany each message to the Linux journal. Containers created for that project then use Docker's `journald` driver. The journal holds their output after Docker removes them and Docker can still read the active container's logs.

`Plan::new` takes every container the project should have, and removes its containers and networks that your list omits. An empty list removes all of them. Read `Plan::steps` before you apply. To change one container and leave the others alone, call `Docker::converge`. Names, networks and volumes of somebody else are refused before anything changes.

`Docker::containers` accepts Docker's list filters and returns summaries across projects, including stopped containers. Pass a summary's ID to `Docker::container` to inspect it.

Sets, the third argument, hold containers that start in order. When one is replaced, those after it are replaced too, unless the project has an owner.

Independent steps still finish after a failure. Observe and plan again to continue.

## [02]-[REPLACEMENT]

Containers are replaced when their image or settings change. New resource limits and restart policies go to the running one, but a removed limit replaces it.

| [INDEX] | [CASE]                            | [WHAT_CLIENTS_SEE]                                                 |
| :-----: | :-------------------------------- | :----------------------------------------------------------------- |
|  [01]   | Both versions can run             | Old one serves until the new one is ready, then it drains          |
|  [02]   | Both versions need the same thing | Old one stops first, and nothing serves until the new one is ready |
|  [03]   | New version does not become ready | Old one goes on, or starts again if it had to stop                 |

Such things are fixed host ports, writable volumes or folders, stated addresses and devices. Volumes that the image declares count as well. The old one also stops first with `volumes_from`, the network of the host or of another container, and when more than one member of a set changes.

- `drain` is the time that open connections of the old container get to end, by default 10 seconds. A container that has to stop first gets none
- Aliases reach both versions for a moment
- To get its aliases, a new version leaves its network and joins it again, as Docker adds none to a member
- Docker can give it another address on that occasion, and nothing starts it again. Let its program listen on every address
- Container names move by renames and resolve to neither version in between, so clients have to repeat a failed lookup
- To rename a container, state its former name in `replaces`. Without it, the old one is stopped at once

### [02.1]-[KEEP_THE_OLD_VERSION]

With `Retention::Keep`, the old container stays until you call `Docker::settle` with the ID of the new one. `Complete` removes the old one, `RollBack` returns to it, and `Archive` stops it and keeps it for a later `Docker::launch`. Settle before you plan the next version, which also removes archived containers unless `Observation::serving` names them.

Use `Retention::KeepRunning` when the old container must serve until the new one is ready. `Plan::new` refuses a known conflict, such as a writable volume both containers need. Docker checks the image's volumes when it prepares the replacement and refuses any further conflict before it stops the old container.

With `Retention::Keep`, call `Plan::interrupted` with the observation that produced the plan to find active containers that must stop first. Drain their traffic before applying the plan. Use `ContainerSpec::fixed_ports` to give a port with no requested host number a stable binding across Docker restarts.

## [03]-[READINESS]

`Probe::check` decides when a new version is ready, within one minute by default. HTTP passes with a status below 400. HTTP and TCP probes dial the network address of the container, so its program has to listen on more than `127.0.0.1`. Without a check of yours, the one of the request or image counts, and then a connection to `Probe::port`, which `ContainerSpec::service` sets to its first port. Without any of them, a container is ready once it runs, also when its program ends right after.

When a running container fails its probe later, the next plan reports it and leaves it as it is.

During the startup period after a restart, a previous readiness record alone cannot satisfy a probe. This includes an explicit restart even when Docker's restart count stays at zero.

## [04]-[LOSSES]

- Files outside volumes go with the old container
- Named volumes stay until you call `remove_volume` or remove their session
- Paths that an image declares as volumes get named volumes, which the next version finds again
- Containers without a predecessor get new volumes for these paths. To give one back its files, record the volume's name and mount it by name
- In containers of a session, with a deadline or with `AutoRemove`, these volumes are anonymous and go with the container
- `Observation::storage` says which volumes a removal keeps
- Old containers with `AutoRemove` go when they stop. A copy takes their place if the new version fails, unless a warning says that Docker refused it
- `prune_images` covers the whole engine. It asks `keep` about each unused image, so return `true` for names that are not yours
- Removals send the stop signal without a drain, so open connections are cut
- `stop_and_remove` takes any container you name, also one of somebody else
- `remove_scope` and `reaper` delete everything of a session, volumes with their data included

To bind a host directory, pass its UTF-8 path to `Docker::named_volume`. For a path outside UTF-8, registration returns `DockerError::Malformed` and `Project::owns_volume` returns `false`.

Pass the `Volume` returned by `Docker::volume` to `archive_volume` or `extract_volume`. Both operations compare its identity and storage settings after mounting it. Extraction replaces all entries in that volume.

Nothing locks a project. A second process takes a replacement under way for an interrupted one and can undo it, so let one change a project at a time. If you hold a lock or lease, pass a closure that asks for it to `Docker::fenced`, which asks before each write.

Dropping a replacement future leaves its work running. Hold the project lock while you await `Docker::finished`. Clients in one process wait for unfinished replacements of the same project on the same Docker daemon, even through different sockets.

If your deadline expires, call `Docker::shutdown` before releasing the lock. This cancels tracked work across all clones of the client and waits for those tasks to exit. Docker may already have accepted the last request. Use a new client for the next plan, which completes the replacement or restores its predecessor. If the old container had to stop, nothing serves until then.

## [05]-[TEMPORARY_CONTAINERS]

`containers::temporary::Container::start` replaces the entry point and command with `cat` and keeps its input open without a terminal. Use an image that supplies `cat`. Run commands with `run` and call `close` to await removal, or use `scoped` to close the container on success or failure. Dropping the handle closes the stream and Docker removes the container on exit.

`Project::owned_by` labels all objects of a project with a session. `Docker::reaper` starts a container that removes them once your process ends, is killed or drops the `Reaper`. After a restart of Docker, or when `Reaper::lost` returns, call `remove_scope`.

Use `expiry::Lifetime::deadline` to reuse a predecessor's deadline when the duration and renewal policy match. Supply the current and former container names in order. Add `Lifetime::labels` to the container and schedule calls to `expiry::Sweep::remove_expired`. Labels alone do not stop the container.

Include every engine that shares the `Sweep::deadlines` directory. Each sweep can renew deadlines on new outside TCP connections and removes containers past their deadlines. Renewal requires a separate network namespace. Only after listing every supplied engine successfully can a sweep discard expired records for absent containers. It keeps unexpired records.

### [05.1]-[COMMANDS]

For a command that runs once, disable restarts and automatic removal. Save the ID from `Docker::create` and pass it to `Docker::supervise`. Give one worker exclusive control of that ID. For a new container, supervision attaches to both output streams and subscribes to the next exit before calling `before_start`. Record the dispatch for that ID before returning `containers::supervision::Dispatch::Start`. Returning an I/O error stops the call before dispatch.

When a previous worker already recorded the dispatch and Docker still shows a new container, return `Dispatch::Retire`. The worker tries to remove the container without force. If the earlier start wins, the worker follows that command. Removal alone can give Docker's exit waiter a zero status. When the container disappears during retirement, the worker looks for its start in Docker's recent events. Without evidence of a start it returns `Ok(None)`.

`Outcome::exit` holds the exit status, including nonzero exits, or a start error Docker recorded on the unstarted container. Exit notifications can arrive even when Docker immediately removes the container.

Pass a runtime limit as `within` or `None` for unlimited runtime. Supervision starts the timer at dispatch and adjusts it to Docker's start time when available. If the start request or inspection stalls, the original deadline still applies. At expiry the worker tries to kill a running command or remove an unstarted container.

`Outcome::timed_out` is true when Docker confirms a forced stop at the deadline. Otherwise Docker's recorded duration determines whether the command reached the limit, even when the exit notification arrives late. Without a usable duration, the worker counts an exit observed during deadline enforcement as a timeout.

`Outcome::output` keeps up to `each_end` input bytes at each end of the combined output, including trailing spaces, tabs and blank lines. When it omits the middle, the omitted byte count includes any partial UTF-8 characters at either cut. Invalid UTF-8 in the retained bytes becomes replacement characters.

Once the exit is known, `Docker::supervise` waits concurrently for remaining output and the final inspection. Both use the request timeout from `Docker::with_request_timeout` or the default `Limits::within` of 2 minutes. Reading retained logs after an interruption or failed capture gets a separate interval of the same length, including the response body. If output remains unavailable, `Outcome::output` reports the error and `Outcome::exit` keeps the result.

Dropping the future ends supervision and leaves a running command under Docker's control. Resume with the same ID and runtime limit to follow the command or recover its status and retained logs. Neither path calls `before_start`. If the initial inspection finds no container, supervision returns `Ok(None)`. Save the outcome before calling `Docker::remove_stopped` with the ID. Docker refuses removal while the command runs.

For a command inside a running container, `Docker::capture` limits the call to `Limits::within`. It returns stdout up to `Limits::bytes` and keeps the beginning and end of long stderr diagnostics. Set `Limits::complete_stderr` to capture both streams in full. The byte limit then applies separately to each stream, and either overflow returns `DockerError::OutputLimit`.

## [06]-[REQUIREMENTS]

- Engine API 1.57 or later, with images in the containerd store. `Docker::daemon` refuses graph drivers and names the setting to change
- Access to the socket of the engine, which equals root on that machine
- Access of the engine to `quay.io` for HTTP and TCP probes, drains and reapers, and to `registry.k8s.io` for lifetimes that renew on activity
- `Docker::with_request_timeout` limits the wait for response headers and [output after exit](#051-commands). Headers have no default deadline

Feature `ssh`, on by default, adds engines over SSH. Feature `opentelemetry` maps statistics of containers to metrics.

This package manages one engine at a time, and moves nothing to another when that fails. It builds no images, which [zirbana-build](../build/README.md) does. `export_image` and `import_image` give an image to another engine. [Processes](../../../docs/design/processes.md#03-handover) describes what a Zirbana deployment does with these operations.
