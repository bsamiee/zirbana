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
#![feature(default_field_values)]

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

A reference with a digest parses to a `PinnedImage`, and [zirbana-registry](../registry/README.md) finds the digest of a tag. `ContainerSpec::service` publishes ports on `127.0.0.1`, restarts the container after each exit and rotates its logs. `Host` also names an engine over SSH.

A binding without a host port gets a free one when its container is created, and keeps it when Docker starts the container again. The number lies below the range systems use for outgoing connections, so none of those takes it while the container is stopped.

Set `ContainerSpec::allow_extra_networks` when other workloads attach their networks to this container. A plan still requires each declared network and its aliases. Extra attachments alone leave the container running.

List projects that share these networks in `Project::network_peers`. The planner accepts a peer container when its project label belongs to the same namespace, it has no session owner and Docker reports its attachment to the network ID. Cleanup leaves peer containers alone.

Set `Project::external_network` to the name of an existing network that the project's containers join in place of one of their own. Plans never create, change or remove it. Give both projects an `Owner` with the same `home` and `engine`, so that a plan of the project owning the network accepts these containers there. Their sessions can end apart.

To let containers of two projects reach each other and nothing else of either, pass the same `networks::SharedNetwork` to `ContainerSpec::sharing` in both. A plan of its `owner` creates the internal network and removes it once nobody is on it. Containers of the owner answer there under their full name. A plan of the `peer` joins the network and fails while it is missing.

A running container joins and leaves networks without a restart when nothing else about it changes. A network that Docker replaced under the same name still takes a new container.

Invocations can share their project's network while a plan runs. Their project and session labels must match, and each invocation label must name the attached container.

Set `Project::journal` to the container labels that should accompany each message to the Linux journal. Containers created for that project then use Docker's `journald` driver. The journal holds their output after Docker removes them and Docker can still read the active container's logs.

`Plan::new` takes every container the project should have, and removes its containers and networks that your list omits. An empty list removes all of them. Read `Plan::steps` before you apply. To change one container and leave the others alone, call `Docker::converge`. Names, networks and volumes of somebody else are refused before anything changes.

`Docker::containers` accepts Docker's list filters and returns summaries across projects, including stopped containers. `Docker::running_containers` lists those with a running program, also while it is paused. Pass a summary's ID to `Docker::container` to inspect it.

`Docker::network` finds a network by name, and `Docker::remove_network` removes it by the ID you found, unless a container is still on it.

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

With `Retention::Keep`, `Plan::interrupted` names the containers that have to wait until an active predecessor stopped. Drain the traffic of that one before you apply the plan. `Member::succession` says the same of each container in a `Change::Install`.

### [02.2]-[REVISIONS]

Set `ContainerSpec::revision` to run files that change more often than the image, such as the sources of an app in development. `archive` is a tar file with paths from the root of the container. It is unpacked before the program starts, and its files belong to the user of the container.

Each new digest starts a new version with the files of its archive, by the rules above. The old version goes on when the new one does not become ready. Versions that write to one volume cannot overlap, so there the old one stops first and starts again after a failure.

For a program that watches its files, also state `Revision::update`: the digest it starts from, and the files that differ. When a running container has that digest, the plan holds a `Change::Keep` with these files, and the container stays. Its program alone knows whether it took them, so no probe runs.

- Files reach the container by the rules of [`Docker::update_files`](#052-files), with other files that change in the same plan
- `Contents::revision` is the digest a container runs, or `None` after an interrupted update. The next plan then replaces the container
- Keep files inside a mounted volume out of the archive. They would reach the volume of the version that serves, so the next one is refused
- Replacing a folder by a file, or a file by a folder, replaces the container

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

When you drop the future of a replacement before the new version is ready, the old one goes on, or starts again if it had to stop. Once the new version is ready, the replacement completes. Either way the work continues in the background, as an update of files does once it began. Hold the project lock while you await `Docker::finished`. Clients in one process wait for unfinished replacements of the same project on the same Docker daemon, even through different sockets.

If your deadline expires, call `Docker::shutdown` before releasing the lock. This cancels tracked work across all clones of the client and waits for those tasks to exit. Docker may already have accepted the last request. Use a new client for the next plan, which completes the replacement or restores its predecessor. If the old container had to stop, nothing serves until then.

## [05]-[TEMPORARY_CONTAINERS]

`containers::temporary::Container::start` replaces the entry point and command with `cat` and keeps its input open without a terminal. Use an image that supplies `cat`. Run commands with `run` and call `close` to await removal, or use `scoped` to close the container on success or failure. Dropping the handle closes the stream and Docker removes the container on exit.

`Project::owned_by` labels all objects of a project with a session. `Docker::reaper` starts a container that removes them once your process ends, is killed or drops the `Reaper`. The container hears a sign of life five times within the `reconnection_timeout` you pass, and begins the removal when it heard none for that long. A broken connection to Docker therefore costs nothing as long as it returns in time: the `Reaper` connects again by itself. Timeouts below one second count as one second.

`Reaper::lost` returns when the container is gone, for example after a restart of Docker, or when the removal has begun, which is `DockerError::OwnerTimeout`. Call `remove_scope` then. While Docker does not answer, `lost` goes on waiting.

Use `expiry::Lifetime::deadline` to reuse a predecessor's deadline when the duration and renewal policy match. Supply the current and former container names in order. Add `Lifetime::labels` to the container and schedule calls to `expiry::Sweep::remove_expired`. Labels alone do not stop the container.

Include every engine that shares the `Sweep::deadlines` directory. Each sweep can renew deadlines on new outside TCP connections and removes containers past their deadlines. Renewal requires a separate network namespace. Only after listing every supplied engine successfully can a sweep discard expired records for absent containers. It keeps unexpired records.

### [05.1]-[COMMANDS]

For a command that runs once, call `ContainerSpec::invocation` with the name and labels of the run. It turns off restarts and automatic removal and gives the container no aliases. Plans leave the container alone, as its label marks it as an invocation of the project.

To run a container later or from another program, store its whole `ContainerSpec`. The text holds the values of its variables, the contents of its uploads and the login for its registry, so the type implements neither `Serialize` nor `Deserialize`. Name it on the field that stores it, and encrypt the result:

```toml
[dependencies]
serde = { version = "1", features = ["derive"] }
```

```rust
use serde::{Deserialize, Serialize};
use zirbana_docker::ContainerSpec;

#[derive(Deserialize, Serialize)]
struct Job {
    schedule: String,
    #[serde(with = "ContainerSpec")]
    container: ContainerSpec,
}
```

- `Revision::archive` is stored as a path, so its file has to be there when the run starts
- `Revision::update` is left out, as a new container gets every file from the archive
- Docker's maps have no order. Compare stored containers as values, or sort the keys of their text

Save the ID from `Docker::create`, call `Docker::populate` to put its uploads and revision in place, and pass the ID to `Docker::supervise`. Give one worker exclusive control of that ID. For a new container, supervision attaches to both output streams and subscribes to the next exit before calling `before_start`. It does the same for a container that Docker already refused to start. Record the dispatch for that ID before returning `containers::supervision::Dispatch::Start`. Returning an error stops the call before dispatch.

When a previous worker already recorded the dispatch and Docker still shows a new container, return `Dispatch::Retire`. The worker tries to remove the container without force. If the earlier start wins, the worker follows that command. Removal alone can give Docker's exit waiter a zero status. When the container disappears during retirement, the worker looks for its start in Docker's recent events. Without evidence of a start it returns `Outcome::Retired`.

`containers::supervision::Outcome` says how the command ended:
- `Exited` holds the exit status, including nonzero ones, its time and the output. It can arrive even when Docker removes the container at once
- `Refused` holds the reason Docker recorded when it could not start the container
- `Retired` is a command that never started
- `Missing` is a container Docker no longer holds, without a sign of how its command ended

Pass a runtime limit as `limit` or `None` for unlimited runtime. Supervision starts the timer at dispatch and adjusts it to Docker's start time when available. If the start request or inspection stalls, the original deadline still applies. At expiry the worker tries to kill a running command or remove an unstarted container.

`timed_out` is true when Docker confirms a forced stop at the deadline. Otherwise Docker's recorded duration determines whether the command reached the limit, even when the exit notification arrives late. Without a usable duration, the worker counts an exit observed during deadline enforcement as a timeout.

`output` keeps up to `each_end` input bytes at each end of the combined output, including trailing spaces, tabs and blank lines. When it omits the middle, the omitted byte count includes any partial UTF-8 characters at either cut. Invalid UTF-8 in the retained bytes becomes replacement characters.

Once the exit is known, `Docker::supervise` waits concurrently for remaining output and the final inspection. Both use the request timeout from `Docker::with_request_timeout` or the default `Limits::within` of 2 minutes. Reading retained logs after an interruption or failed capture gets a separate interval of the same length, including the response body. If output remains unavailable, `output` reports the error and `exit` keeps the result.

Dropping the future ends supervision and leaves a running command under Docker's control. Resume with the same ID and runtime limit to follow the command or recover its status and retained logs. Neither path calls `before_start`. If the initial inspection finds no container, supervision returns `Outcome::Missing`. Save the outcome before calling `Docker::remove_stopped` with the ID. Docker refuses removal while the command runs.

For a command inside a running container, `Docker::capture` limits the call to `Limits::within`. It returns stdout up to `Limits::bytes` and keeps the beginning and end of long stderr diagnostics. Set `Limits::complete_stderr` to capture both streams in full. The byte limit then applies separately to each stream, and either overflow returns `DockerError::OutputLimit`.

`Docker::interact` runs a command on a `zirbana_terminal::console::Console` and returns its exit status. On a terminal, the command gets its size, each change of the size and the `TERM` of your process. Without one, standard output and standard error stay apart. The command ends when a reader of its output leaves or you drop the future. A dropped future ends it in the background, which `Docker::finished` waits for.

### [05.2]-[FILES]

`ContainerSpec::uploads` puts files into a container before it starts. Without an `owner`, a file belongs to the user the container runs as. `FileOwner::Named` looks a user or group up in the image's own `/etc/passwd` and `/etc/group`, and a number needs no entry there.

`Docker::update_files` changes and removes files in a running container. It uploads all new versions beside their destinations, then one command deletes what you name in `removed` and moves the new versions into place in the order you give. No program reads half a file, and a program can see some files of an update before the others. A path in both is gone until its turn.

The command keeps the former files beside the new ones until all are in place. When a step fails, it puts them back, so a failure changes nothing. A folder is no file to replace or remove, and goes with its last file. Images without a shell get the command from a helper container. A stopped or paused container takes new files alone.

A changed upload replaces the container, unless `Upload::on_change` says what else to do. The plan then holds a `Change::Keep` with the files that differ:

| [INDEX] | [UPLOAD_CHANGE] | [EFFECT_OF_A_CHANGED_FILE]                                                               |
| :-----: | :-------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `Recreate`      | A new container takes over by the [rules of a replacement](#02-replacement)              |
|  [02]   | `Reload`        | The file changes in the running container, and `ContainerSpec::reload` tells its program |
|  [03]   | `Replace`       | The file changes in the running container, whose program watches it                      |
|  [04]   | `Keep`          | Nothing. The file only counts when a container starts                                    |

- Reloads send a signal, `HUP` by default, or run a command in the container, once for all changed files. The probe runs after it
- When the reload or the probe fails, the former files return. The program reloads them, or starts again if it ended
- Signals that the program neither handles nor blocks are refused before a file changes. Behind an init, the program it runs has to handle them
- Docker reports no more than that a signal was sent. A probe right after it can still see the former state, and a command reports its own failure
- `Observation::contents` returns the digests of a container's files. They are complete once the program has reloaded
- After an interrupted update the next plan makes it again, and the former files stay in the container until then
- When the fence of `Docker::fenced` refuses a write, nothing is put back, as somebody else may own the container by then
- Containers that do not run, or whose root file system is read-only, are replaced. Another path, owner or mode replaces them too
- Paused containers stay as they are. Plans neither change their files nor probe them, and make up for that once they run again

`Docker::restart_with` stops the container before it writes, for a program that writes the same file when it ends.

### [05.3]-[RELAYS]

`Docker::relay` connects a project's network to a socket of this computer, with the `ssh` feature. `Relay::answer_to` gives the socket a name on that network. Containers connect to the name and port, for example `telemetry:4318`, and reach the address you pass, even one on loopback.

```rust
use core::net::SocketAddr;
use core::num::NonZero;

use zirbana_docker::containers::relay::Relay;
use zirbana_docker::{Docker, DockerError, Project};

pub async fn receive(docker: &Docker, project: &Project, port: NonZero<u16>, receiver: SocketAddr) -> Result<Relay, DockerError> {
    docker.ensure_network(&project.namespace, project.network()).await?;
    let relay = docker.relay(project, port, receiver).await?;
    relay.answer_to("telemetry").await.map(|()| relay)
}
```

A small container carries the names and forwards over its own attached streams. No container dials the host, so rootless engines and host firewalls need no exception. Give a name to one relay or container at a time, as Docker answers a shared name with each address in turn.

When the container or its connection is lost, for example after the engine restarted, the relay starts both again and repeats that until it succeeds. Open connections end, and later ones reach the socket as before. Plans of the project leave the container alone.

`Relay::stand_in` puts a program of this computer in place of a running container, for example to debug it. The relay takes the container's names, then the container finishes its connections and stops. `Relay::step_back` starts the container, waits until it is ready, returns its names and ends the relay. Peers always reach the container or the relay, except while a lost relay starts again.

Dropping the `Relay` ends the container, as does the end of your process. `close` waits for its removal and returns what failed.

### [05.4]-[PAUSES]

`Docker::pause` stops the programs of containers in the middle of their work, for a moment in which nothing may change. Their connections stay open and wait. `Paused` holds the containers this call paused, so one that was paused before, is gone or does not run stays as it is. When Docker cannot pause one of them, the others go on before the error returns.

`Paused::resume` wakes them and returns what failed. Dropping the value wakes them in the background, which `Docker::finished` waits for. When your process is killed, nothing wakes them. Record their IDs before you pause and pass them to `Docker::resume` afterwards, which leaves running containers alone.

Rootless engines need cgroup v2 with systemd to pause a container. Paused servers can hold confirmed writes in memory, so pause the programs that write and read the data from a running server.

## [06]-[PROGRESS_AND_LOGS]

`Docker::observed` takes a function that hears each step of a pull as `progress::Progress`. A step named `pulling <reference>` has the layers as its parts, with their transferred bytes, and ends as completed or failed. Builds of [zirbana-build](../build/README.md) report through the same type, and `progress::Reporter` reports steps of your own.

`Docker::events` reports what the containers of a project do from a time on, such as their starts, exits, health and removal. An exit says whether Docker starts the container again. The stream goes on after a lost connection and repeats no event. Docker holds its latest 256 events, and none from before its own restart. When it no longer holds the events in between, the stream ends with `DockerError::EventsLost`. Observe the containers again and follow the events from there.

`Docker::logs` reads what a container printed as whole lines, even where Docker stores a long one in parts. `output::Selection` states the first and the last time, the number of last lines, and whether to follow the container through its restarts until it stops. `Line::bytes` holds the line as the program printed it, with its ending. `output::text` returns it as text.

## [07]-[ENGINES]

`Docker::connect` opens no connection, so a stopped engine shows at the first request. `Host::ping` asks once and returns the client of an engine that answers. One that accepts the connection and says nothing counts as gone after 10 seconds. `Host::wait` asks until an engine that is still starting answers, within the time you give, and otherwise returns the last failure.

`Docker::daemon_id` asks which engine is behind the socket. Compare it with the ID you recorded before you change anything there, as a socket can lead to another engine later.

`StartFailure::read` says from the state of a container whether Docker lacked a network or the device of a volume when it last tried to start it. Both can come back, so `Docker::launch` may succeed later.

`Docker::statistics` inspects a container and measures it, and `Docker::usage` repeats that at an interval. `Docker::memory` costs one request and returns what a container uses with its limit, which is the memory of the machine for a container without one.

## [08]-[REQUIREMENTS]

- Engine API 1.57 or later, with images in the containerd store. `Docker::daemon` refuses graph drivers and names the setting to change
- Access to the socket of the engine, which equals root on that machine
- Access of the engine to `quay.io` for HTTP and TCP probes, drains and reapers
- Access to `registry.k8s.io` for lifetimes that renew on activity, and to `docker.io` for relays
- `containers::temporary::IMAGES` names the images of both lines, for engines that get them another way
- `Docker::with_request_timeout` limits the wait for response headers and [output after exit](#051-commands). Headers have no default deadline

Feature `ssh`, on by default, adds engines over SSH. Feature `opentelemetry` maps statistics of containers to metrics.

This package manages one engine at a time, and moves nothing to another when that fails. It builds no images, which [zirbana-build](../build/README.md) does. `export_image` and `import_image` give an image to another engine. [Processes](../../../docs/design/processes.md#03-handover) describes what a Zirbana deployment does with these operations.
