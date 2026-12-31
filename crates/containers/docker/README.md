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
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Namespace, Project};
use zirbana_registry::PinnedImage;

async fn deploy(image: PinnedImage) -> Result<Option<SocketAddr>, DockerError> {
    const PORT: NonZero<u16> = NonZero::new(8080).unwrap();
    const BOUND: NonZero<usize> = NonZero::new(4).unwrap();
    let project = Project::new(Namespace::new("example"), "shop");
    let shop = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?.project(&project, BOUND);

    let service = ContainerSpec::service(&project, "web", image, &[(PORT, None)], ContainerCreateBody::default());
    let probe = Probe { check: Some(Check::Http { port: PORT, path: "/health".to_owned() }), within: Duration::from_secs(30), .. };
    let web = ContainerSpec { probe, drain: Duration::from_secs(20), ..service };

    let held = shop.container(&shop.install(&web).await?).await?;
    Ok(held.and_then(|held| held.endpoint(PORT, IpAddr::is_loopback)))
}
```

`Docker::project` returns a `ProjectClient`, which works for one project and sends up to `BOUND` requests at once. It does all that a `Docker` does. `ProjectClient::install` starts or changes one container, leaves the others alone and returns its ID. Repeating it is safe, and starts the container again when it stopped.

References with a digest parse to a `PinnedImage`. `Docker::resolve` pins any reference and asks the client of [zirbana-registry](../registry/README.md) unless the engine has the image under that digest. For private images, give that client to `Docker::with_registry`. The engine then gets a login when it pulls an image whose registry asks for one. `ContainerSpec::service` publishes ports on `127.0.0.1`, restarts the container after each exit and rotates its logs. `Host::socket` names an engine of this computer. A `Machine` of [zirbana-machine](../../hosts/machine/README.md) turns into the `Host` of the engine it runs, also when it is reached over SSH.

Bindings without a host port get a free one when their container is created, and keep it when Docker starts the container again. The number lies below the range systems use for outgoing connections, so none of those takes it while the container is stopped. No other container gets it either: `Docker::occupied_ports` returns the ports of all containers of the engine, also of stopped ones, whose ports Docker does not list. When another program took the number meanwhile, the container starts as a copy of itself with another one. Ports that the kernel setting `ip_local_reserved_ports` keeps for others are never drawn.

Set `ContainerSpec::allow_extra_networks` when other workloads attach their networks to this container. A plan still requires each declared network and its aliases. Extra attachments alone leave the container running.

List projects that share these networks in `Project::network_peers`. The planner accepts a peer container when its project label belongs to the same namespace, it has no session owner and Docker reports its attachment to the network ID. Cleanup leaves peer containers alone.

Project networks give their containers IPv4 and IPv6 addresses. Where the kernel of the host has no IPv6, a network has IPv4 alone, and later plans accept it as it is. A network that differs in another setting is refused, with the command that removes it.

Set `Project::external_network` to the name of an existing network that the project's containers join in place of one of their own. Plans never create, change or remove it. Give both projects an `Owner` with the same `home` and `engine`, so that a plan of the project owning the network accepts these containers there. Their sessions can end apart.

To let containers of one project and those of another reach each other and nothing else of either, pass the same `SharedNetwork` to `ContainerSpec::sharing` in both. A plan of its `owner` creates the internal network, on which not even the host has an address, and removes it once nobody is on it. Containers of the owner answer there under their full name. A plan of the `peer` joins the network and fails while it is missing.

Running containers join and leave networks without a restart when nothing else about them changes. The same holds for their aliases, links, reserved addresses, gateway priority and driver options there. An address that a container no longer reserves stays with it until its next version. A network that Docker replaced under the same name still takes a new container.

Containers that declare no network belong to the one of their `network_mode`, which is Docker's `bridge` unless you state another. They leave all others, except with `allow_extra_networks`, and are replaced when they are on others alone.

`ProjectClient::set_aliases` gives a container exactly the names you state on one network, and an empty set takes them away. The container leaves the network and joins it again for that, as Docker changes no endpoint in place. A running one that loses its names keeps its address, so that its open connections go on. Whoever changes or starts the container after an interruption finishes the step: a label of the container names its only network, and one on more networks, or changed since it was created, is noted on the label of an empty volume until it is back.

Invocations can share their project's network while a plan runs. Their project and session labels must match, and each invocation label must name the attached container.

Set `Project::journal` to the container labels that should accompany each message to the Linux journal. Containers created for that project then use Docker's `journald` driver. The journal holds their output after Docker removes them and Docker can still read the active container's logs.

`ProjectClient::converge` takes every container the project should have, and removes its containers and networks that you omit. An empty `Desired` removes all of them. Names, networks and volumes of somebody else are refused before anything changes.

To look at a plan before it runs, observe, plan and apply yourself. Each `Step` prints as a sentence, with the reasons for which a container is replaced, and `Step::interruption` says what it does to clients:

```rust
use zirbana_docker::projects::plan::{Applied, Desired, Interruption, at_once};
use zirbana_docker::{DockerError, ProjectClient};

pub async fn apply_quietly(shop: &ProjectClient, desired: &Desired) -> Result<Option<Applied>, DockerError> {
    let plan = shop.plan(desired, &shop.observe().await?)?;
    plan.steps.iter().for_each(|step| println!("{step} (interrupts: {})", step.interruption));
    let is_quiet = plan.steps.iter().all(|step| step.interruption < Interruption::Service);
    Ok(if is_quiet { Some(shop.apply(plan, at_once).await) } else { None })
}
```

- `None`: clients notice nothing
- `Connections`: something answers all the time, and connections that outlast a drain or a change of networks end
- `Service`: until the change is complete, or from then on, nothing answers under the name

`Plan::step` finds what happens to one resource, and `Plan::replacement` the version that takes over from a container, with the reasons. `Applied` says what is complete, what failed and what was left as it was, because a step it needs failed. `Applied::into_result` returns the IDs by resource, or all failures as one `DockerError`, which `DockerError::failures` lists.

Containers you omit go once the new ones of the plan are ready, so whatever takes over from them can start beside them. When a new one needs their port, volume or device, they go first. When a new one fails, they stay.

`Observation` holds what Docker reported, and `Desired` the containers and what you decide about the others:

| [INDEX] | [DESIRED]                  | [EFFECT]                                                                      |
| :-----: | :------------------------- | :---------------------------------------------------------------------------- |
|  [01]   | `serving`                  | Clients still use these containers, so a plan keeps them where it can choose  |
|  [02]   | `ready`                    | These containers passed their probe before, so a plan does not repeat it      |
|  [03]   | `restarting`               | These containers are replaced although nothing about them changed             |
|  [04]   | `removed_volumes`          | These volumes go with their data, after the containers that mount them        |
|  [05]   | `keeps_undeclared`         | Containers and networks that you omit stay                                    |
|  [06]   | `admits_foreign_endpoints` | Containers of others can be on the networks of the project                    |
|  [07]   | `home`                     | Plan covers sessions of this `Owner::home`, by default the one of the project |

No plan removes a volume you do not name in `removed_volumes`. A named one is refused when it belongs to somebody else or a container that stays mounts it. To remove a whole project with its data, name all its volumes of `Observation::volumes` there and state no container.

`ProjectClient::drain_and_stop` ends a container: it takes its network names away, waits for its open connections as long as the container's `drain`, and stops it. A `limit` below `drain` ends that wait sooner, for example when a successor needs the same port. Pass `Duration::MAX` for the whole time. `ProjectClient::start_again` brings it back when you no longer have its specification. The container gets its names again, starts and is asked with the probe it was created with, once at least and for as long as `patience` allows. `Returned::refusal` holds the last answer of one that is not ready by then, and another call asks it again. When you pass a restart policy, it applies once the container is ready. The call fails when the program ended before. Both can be repeated after an interruption, with the same ID. `ProjectClient::relaunch` starts a container that you stopped yourself, without its names or a probe.

Stopped containers keep their host ports, but other programs do not know that. When a program took a port you left to Docker, the container starts as a copy of itself with another port: same settings, volumes and changed files, under its name and with a new ID. The first container goes once the copy runs, and so does a [version you still kept](#022-keep_the_old_version) from before it. Plans and `start_again` do this alike. `Returned::container` holds the one that runs, and `ProjectClient::current` finds it by the ID you knew, for example after a replacement went back. Read the ports from it. A port you stated is never changed, so the start fails with `DockerError::PortAllocated`.

`Docker::containers` accepts Docker's list filters and returns summaries across projects, including stopped containers. `Docker::running_containers` lists those with a running program, also while it is paused. Pass a summary's ID to `Docker::container` to inspect it.

`Docker::network` finds a network by name, and `Docker::remove_network` removes it by the ID you found, unless a container is still on it.

`Desired::containers` holds sets, whose members start in order. When one is replaced, those after it are replaced too, unless one of them has an owner or a deadline, removes itself or runs once. Sets start beside each other:

```rust
#![feature(default_field_values)]

use nonempty_collections::nev;
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, ProjectClient};

pub async fn converge(shop: &ProjectClient, [database, api, site]: [ContainerSpec; 3]) -> Result<(), DockerError> {
    let desired = Desired { containers: vec![nev![database, api], nev![site]], .. };
    shop.converge(&desired).await.map(drop)
}
```

Independent steps still finish after a failure. Observe and plan again to continue.

## [02]-[REPLACEMENT]

Containers are replaced when their image or settings change. New resource limits and restart policies go to the running one, but a removed limit replaces it.

| [INDEX] | [CASE]                            | [WHAT_CLIENTS_SEE]                                                 |
| :-----: | :-------------------------------- | :----------------------------------------------------------------- |
|  [01]   | Both versions can run             | Old one serves until the new one is ready, then it drains          |
|  [02]   | Both versions need the same thing | Old one stops first, and nothing serves until the new one is ready |
|  [03]   | New version does not become ready | Old one goes on, or starts again if it had to stop                 |

Such things are fixed host ports, writable volumes or folders, stated addresses and devices. Versions that mount separate subpaths of one volume can both run. Volumes that the image declares count as well. The old one also stops first with `volumes_from`, the network of the host or of another container, and when more than one member of a set changes.

`Member::order` in a `Change::Install` says which of both cases a plan expects, and `Order::between` answers it for a pair of versions without a plan. `ContainerSpec::order` states it yourself. `StopFirst` lets the old one stop although both could run, and `StartFirst` refuses a replacement that would interrupt it. Docker checks the volumes of the image when it prepares the replacement, and refuses a further conflict before it stops anything.

- `drain` is the time that open connections of the old container get to end, by default 10 seconds
- Aliases reach both versions for a moment
- To get its aliases, a new version leaves its network and joins it again, as Docker adds none to a member
- Docker can give it another address on that occasion, and nothing starts it again. Let its program listen on every address
- Container names move by renames and resolve to neither version in between, so clients have to repeat a failed lookup
- To rename a container, state its former name in `replaces`. Without it, the old one goes like any you omit, and passes on no unnamed volumes

Names and labels of the containers hold the state of a replacement. After a killed process or a restart of Docker, `ProjectClient::recover` and the next plan complete it when all new containers have their names and are ready. Otherwise they go back to the old ones. If somebody took the name of an old one meanwhile, it runs on under another name and the call fails with that conflict. The next recovery gives the name back once it is free.

### [02.1]-[VERSIONS_THAT_STOP_FIRST]

Old containers that have to stop first get no time to drain by themselves, as nothing answers new clients meanwhile. Take them out of your routes when `ProjectClient::apply` asks. It calls your closure once per replacement, after the new containers were created and before the first old one stops, with the running containers about to stop. It calls it for a running container you omit as well, which then drains by itself.

```rust
use zirbana_docker::containers::Container;
use zirbana_docker::projects::plan::{Applied, Plan};
use zirbana_docker::{DockerError, ProjectClient};

pub async fn release(shop: &ProjectClient, plan: Plan, close_routes: impl AsyncFn(&str) -> Result<(), DockerError>) -> Applied {
    let before_stop = async |stopping: &[Container]| {
        for container in stopping {
            close_routes(&container.id).await?;
            shop.drain_as_recorded(container).await;
        }
        Ok(())
    };
    shop.apply(plan, before_stop).await
}
```

`drain_as_recorded` waits for the open connections as long as the `drain` that the container was created with. The closure can fail with an error type of your own that a `DockerError` turns into. When it does, the new containers go, the old one was never interrupted, and `Applied::failed` holds your error. A container you omit stays then.

### [02.2]-[KEEP_THE_OLD_VERSION]

With `ContainerSpec::keeps_predecessor`, the old container stays until you call `ProjectClient::settle` with the ID of the new one. `Handover::Complete` removes the old one and `Handover::RollBack` returns to it. `ProjectClient::withdraw` returns to the old one too, and removes a container that had none. When a program took the port of a new one that stopped, the new one [starts as a copy of itself](#01-deploy_a_service), and the old one goes then, as no record could hold both.

Settle before you plan the next version. A plan that finds an undecided replacement goes back to the old version first. It completes the replacement when `Desired::serving` names the new container alone, or when the next version keeps no predecessor.

### [02.3]-[REVISIONS]

Set `ContainerSpec::revision` to run files that change more often than the image, such as the sources of an app in development. `archive` is a tar file with paths from the root of the container. It is unpacked before the program starts, and its files belong to the user of the container.

Each new digest starts a new version with the files of its archive, by the rules above. The old version goes on when the new one does not become ready. Versions that write to one volume cannot overlap, so there the old one stops first and starts again after a failure.

For a program that watches its files, also state `Revision::update`: the digest it starts from, and the files that differ. When a running container has that digest, the plan holds a `Change::Keep` with these files, and the container stays. Its program alone knows whether it took them, so no probe runs.

- Files reach the container by the rules of [`ProjectClient::update_files`](#052-files), with other files that change in the same plan
- `Contents::revision` is the digest a container runs, or `None` after an interrupted update. The next plan then replaces the container
- Keep files inside a mounted volume out of the archive. They would reach the volume of the version that serves, so the next one is refused
- When a file takes the place of a folder in which files of the revision lay, or the reverse, the container is replaced
- Folders that only the program wrote to give way to the file

## [03]-[READINESS]

`Probe::check` decides when a new version is ready, within one minute by default. HTTP passes with a status below 400. HTTP and TCP probes dial the network address of the container, so its program has to listen on more than `127.0.0.1`. Without a check of yours, the one of the request or image counts, and then a connection to `Probe::port`, which `ContainerSpec::service` sets to its first port. Without any of them, a container is ready once it has run for `Probe::min_ready` without ending, counted from when its start was seen. That is no time by default, so a program that ends right after its start counts as ready. State a `within` longer than `min_ready`.

Versions that end or do not become ready fail with `DockerError::NotReady`, which names the container. `NotReady::Exited` has the exit status, the cause where Docker knows one, and the last lines the program printed. `NotReady::Failed` has the same of a probe, with its command.

`ProjectClient::readiness` asks a container once whether it answers now, with the probe it was created with. It runs a command itself and accepts no result that Docker recorded earlier.

When a running container fails its probe later, the next plan reports it and leaves it as it is. A watchdog on the machine can restart it.

### [03.1]-[LIVENESS]

State `liveness` in a `ContainerSpec`, and `Containers` finds it on the container. It gives the containers of your projects to the [watchdog of `zirbana-service-manager`](../../hosts/service-manager/README.md#021-liveness), which asks them on their addresses and restarts those that hang:

```rust
use nonempty_collections::nev;
use zirbana_docker::containers::liveness::{Containers, Records, Watchdog};
use zirbana_docker::{Docker, Project};

async fn supervise(docker: &Docker, project: Project) {
    let containers = Containers::new(docker, nev![project], async |_, start| Ok(start.await.map(|()| true)?));
    Watchdog::from(Records::default()).supervise(&containers).await;
}
```

- Run it on the machine of the engine, as `root`
- Containers need the restart policy `always` or `unless-stopped`, as the watchdog ends their program itself and Docker starts it again
- Containers that somebody stopped stay down, also when that happens during a restart
- Containers that Docker could not start, as their disk or network came late, are started once it is there
- Your closure starts a container whose volume was missing. It gets the path of that volume and can hold it meanwhile
- What your closure answers says whether the container may run here

During the startup period after a restart, a previous readiness record alone cannot satisfy a probe. This includes an explicit restart even when Docker's restart count stays at zero.

## [04]-[LOSSES]

- Files outside volumes go with the old container
- Named volumes stay until you name them in `Desired::removed_volumes`, call `remove_volume` or remove their session
- Paths that an image declares as volumes get named volumes, which the next version finds again
- Containers without a predecessor get new volumes for these paths. To give one back its files, record the volume's name and mount it by name
- In containers of a session, with a deadline or with `AutoRemove`, these volumes are anonymous and go with the container
- Its next version mounts such a volume by name, and Docker then keeps it when the program of an `AutoRemove` container ends by itself
- `docker volume prune` removes a volume that Docker kept that way, as does every removal through this library
- `Observation::storage` says which volumes a removal keeps
- Old containers with `AutoRemove` go when they stop. A copy takes their place if the new version fails, unless a warning says that Docker refused it
- `prune_images` covers the whole engine. It asks `keep` about each unused image, so return `true` for names that are not yours
- `remove_owned`, `remove_scope` and `stop_and_remove` stop containers without a drain, so open connections are cut
- `stop_and_remove` takes any container you name, also one of somebody else
- `wait_removed` returns once a container is gone, also when it was gone before
- `remove_scope` and `reaper` delete everything of a session, volumes with their data included

Plans create the volumes that containers mount by name. A mount states the driver of its volume, the options and further labels in `volume_options`, as the Engine does. `volumes::directory` gives the driver settings for a directory of the host, whose path has to be UTF-8. Volumes that exist with another driver or other options are refused.

```rust
use std::path::Path;

use bollard::models::{Mount, MountType, MountVolumeOptions};
use zirbana_docker::{DockerError, Project, volumes};

pub fn published_version(project: &Project, directory: &Path, version: &str) -> Result<Mount, DockerError> {
    let options = MountVolumeOptions { driver_config: Some(volumes::directory(directory)?), subpath: Some(version.to_owned()), no_copy: Some(true), ..MountVolumeOptions::default() };
    Ok(Mount {
        typ: Some(MountType::VOLUME),
        source: Some(project.container_name("dataset")),
        target: Some("/srv/dataset".to_owned()),
        read_only: Some(true),
        volume_options: Some(options),
        ..Mount::default()
    })
}
```

To create a volume without a container, pass the request of `Project::volume` to `ProjectClient::ensure_volume`. `ContainerSpec::existing_volumes` names volumes that have to be there. A plan and `ProjectClient::create` make any other volume that a container states and nobody has made yet, and the network of its project.

Pass the `Volume` returned by `Docker::volume` to `archive_volume` or `extract_volume`. Where programs mount one folder of it, state that folder as `subpath`, as for `read_volume_file` and `write_volume_file`. Both operations compare its identity and storage settings after mounting it. Extraction replaces all entries in that volume. It clears them first, so compare what the archive needs with the free room and `ProjectClient::volume_bytes`, the room its present files take, before you call it.

`ProjectClient::rehearse_extraction` extracts such an archive into a volume without a name on a temporary container, and writes what that volume then holds to your writer, again as an archive. Compare it with what you captured. Docker removes both at the end, also when your program is killed in between.

Nothing locks a project. A second process takes a replacement under way for an interrupted one and can undo it, so let one change a project at a time. If you hold a lock or lease, pass a closure that asks for it to `Docker::fenced`, which asks before each write. `create` asks once more when Docker has created the container. If the fence closed meanwhile, `create` removes that container again, unless somebody else has started it. Its `io::Error` comes back in `DockerError::Fenced`, and `DockerError::kind` answers with the kind it has.

When you drop the future of a replacement before the new version is ready, the old one goes on, or starts again if it had to stop. Once the new version is ready, the replacement completes. Either way the work continues in the background, as an update of files does once it began. Hold the project lock while you await `Docker::finished`. Clones of one client wait for such work before they observe or change a project. A client of its own takes it for interrupted work of a second process.

If your deadline expires, call `Docker::shutdown` before releasing the lock. This cancels such work across all clones of the client and waits for it to end. Docker may already have accepted the last request. Use a new client for the next plan, which completes the replacement or restores its predecessor. If the old container had to stop, nothing serves until then.

What only cleans up behind your own calls goes on after `shutdown` and past a closed fence: the end of a pause, of a command you left and of an isolated container. `finished` waits for it. `Docker::release_later` adds a release of your own, which gets a client without a fence. Work in the background keeps its SSH connection open and ends when the engine has been silent for a minute.

## [05]-[TEMPORARY_CONTAINERS]

`containers::temporary::Container::start` replaces the entry point and command with `cat` and keeps its input open without a terminal. Use an image that supplies `cat`. Run commands with `run` and call `close` to await removal, or use `scoped` to close the container on success or failure. Dropping the handle closes the stream and Docker removes the container on exit.

`ProjectClient::isolated` runs a `ContainerSpec` for one piece of work, for example a server on the volume of a stopped one. It creates and starts the container, waits until it is ready, passes it to your closure and removes it, also when you drop the future. It refuses with `DockerError::VolumeInUse` while another active container mounts one of its volumes.

`Project::owned_by` labels all objects of a project with a session. `Docker::reaper` starts a container that removes them once your process ends, is killed or drops the `Reaper`. The container hears a sign of life five times within the `reconnection_timeout` you pass, and begins the removal when it heard none for that long. A broken connection to Docker therefore costs nothing as long as it returns in time: the `Reaper` connects again by itself. Timeouts below one second count as one second.

`Reaper::lost` returns when the container is gone, for example after a restart of Docker, or when the removal has begun, which is `DockerError::OwnerTimeout`. Call `remove_scope` then. While Docker does not answer, `lost` goes on waiting.

`ContainerSpec::expiring` gives a container a `Lifetime` and a deadline, and `expiry::Sweep::remove_expired` removes it once that is over. Schedule its calls, as the labels alone stop nothing. The sweep keeps its records in a directory of the computer it runs on.

To plan such containers again, read these records once with `Deadlines::read`, also from another computer. It takes the lifetime of each container by its `identity`. `limit` then gives a specification the deadline of the version it replaces, as long as duration and renewal stay the same, and a new one otherwise. `has_ended` is true for a container that a sweep removed with that same lifetime. Leave it out of the plan, or it starts again.

Include every engine that shares the `Sweep::deadlines` directory. Each sweep can renew deadlines on new outside TCP connections and removes containers past their deadlines. Renewal requires a separate network namespace. Only after listing every supplied engine successfully can a sweep discard expired records for absent containers. It keeps unexpired records.

### [05.1]-[COMMANDS]

For a command that runs once, call `ContainerSpec::invocation` with the name and labels of the run. It turns off restarts and automatic removal and gives the container no aliases. Plans leave the container alone, as its label marks it as an invocation of the project.

To run a container later or from another program, store its whole `ContainerSpec`. The text holds the values of its variables and the contents of its uploads, so the type implements neither `Serialize` nor `Deserialize`, and `Debug` prints the names of the variables alone. Name it on the field that stores it, and encrypt the result:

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

`ProjectClient::create` puts the uploads and the revision in place and returns the ID of the container. Save it before anything starts the command.

`containers::runs::Run` runs that container once and keeps how it ended, also when the program that asked is gone. Its folder on the Docker host holds the decision to start and the outcome:

```rust
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::PathBuf;

use zirbana_docker::Docker;
use zirbana_docker::containers::runs::{Run, Stage};
use zirbana_docker::containers::supervision::Dispatch;
use zirbana_machine::{Machine, Privilege};

pub async fn export(docker: &Docker, folder: PathBuf, container: String) -> Result<Stage, Box<dyn Error>> {
    const OUTPUT: NonZero<usize> = NonZero::new(32 * 1024).unwrap();
    let (run, privilege) = (Run { folder, container }, Privilege::User);
    run.prepare(&Machine::LOCAL, privilege, Dispatch::Start).await?;
    run.supervise(docker, Some(Duration::from_mins(10)), OUTPUT).await?;
    Ok(run.stage(&Machine::LOCAL, privilege).await?)
}
```

- `supervise` runs on the Docker host, in a process of its own when the caller can end first
- One supervisor holds the lock of the folder. A second one returns at once
- Each start is recorded before Docker gets the request. After an interruption the next supervisor follows the container and never starts it again
- `prepare`, `stage`, `withdraw` and `remove` also work from another computer, on a `Machine` over SSH, with the privilege of the folder's owner
- `withdraw` takes a run back that no supervisor started. When it returns `Stage::Started`, stop the container
- `remove` waits for a supervisor on the same computer. From another one, end the supervisor first, as it would write the folder again
- `is_supervised` answers on the Docker host. When nobody supervises a run that has not ended, start another supervisor
- After the loss of a folder, prepare the run with `Dispatch::Retire`, so that a supervisor follows the container and never starts it

To keep the outcome elsewhere, pass the ID to `Docker::supervise`, on which `Run` is built. Give one worker exclusive control of that ID. For a new container, supervision attaches to both output streams and subscribes to the next exit before calling `before_start`. It does the same for a container that Docker already refused to start. Record the dispatch for that ID before returning `containers::supervision::Dispatch::Start`. Returning an error stops the call before dispatch. When Docker does not answer the subscription or the start and the container has not started, the call fails and leaves the container in place.

When a previous worker already recorded the dispatch and Docker still shows a new container, return `Dispatch::Retire`. The worker tries to remove the container without force. If the earlier start wins, the worker follows that command. Removal alone can give Docker's exit waiter a zero status. When the container disappears before its dispatch or during retirement, the worker looks for its start in Docker's recent events. Without evidence of a start it returns `Outcome::Retired`.

`containers::supervision::Outcome` says how the command ended:
- `Exited` holds the exit status, including nonzero ones, its time and the output. It can arrive even when Docker removes the container at once
- `Refused` holds the reason Docker recorded when it could not start the container
- `Retired` is a command that never started
- `Missing` is a container Docker no longer holds, without a sign of how its command ended

Pass a runtime limit as `limit` or `None` for unlimited runtime. Supervision starts the timer at dispatch and adjusts it to Docker's start time when available. If the start request stalls, the original deadline still applies. At expiry the worker tries to kill a running command or remove an unstarted container. It looks at the container before each step, and repeats an inspection that gave no answer for 10 seconds. When Docker answers nothing at all, it notices the end of the limit one to four minutes late.

`timed_out` is true when Docker confirms a forced stop at the deadline. Otherwise Docker's recorded duration determines whether the command reached the limit, even when the exit notification arrives late. Without a usable duration, the worker counts an exit observed during deadline enforcement as a timeout.

`output` keeps up to `each_end` input bytes at each end of the combined output, including trailing spaces, tabs and blank lines. When it omits the middle, the omitted byte count includes any partial UTF-8 characters at either cut. Invalid UTF-8 in the retained bytes becomes replacement characters.

Once the exit is known, `Docker::supervise` waits for the rest of the output, as long as the request timeout from `Docker::with_request_timeout` or the default `Limits::within` of 2 minutes allows. Reading retained logs after an interruption or failed capture gets a separate interval of the same length, including the response body. If output remains unavailable, `output` reports the error and `exit` keeps the result.

Dropping the future ends supervision and leaves a running command under Docker's control. Resume with the same ID and runtime limit to follow the command or recover its status and retained logs. Neither path calls `before_start`. If the initial inspection finds no container, supervision returns `Outcome::Missing`. Save the outcome before calling `Docker::remove_stopped` with the ID. Docker refuses removal while the command runs.

For a command inside a running container, `Docker::capture` limits the call to `Limits::within`. It returns stdout up to `Limits::bytes` and keeps the beginning and end of long stderr diagnostics. Set `Limits::complete_stderr` to capture both streams in full. The byte limit then applies separately to each stream, and either overflow returns `DockerError::OutputLimit`.

`ProjectClient::interact` runs a command on a `zirbana_terminal::console::Console` and returns its exit status. On a terminal, the command gets its size, each change of the size and the `TERM` of your process. Without one, standard output and standard error stay apart. The command ends when a reader of its output leaves or you drop the future. A dropped future ends it in the background, which `Docker::finished` waits for.

### [05.2]-[FILES]

`ContainerSpec::uploads` puts files into a container before it starts. Without an `owner`, a file belongs to the user the container runs as. `FileOwner::Named` looks a user or group up in the image's own `/etc/passwd` and `/etc/group`, and a number needs no entry there.

`ProjectClient::update_files` changes and removes files in a running container. It uploads all new versions beside their destinations, then one command deletes what you name in `removed` and moves the new versions into place in the order you give. No program reads half a file, and a program can see some files of an update before the others. A path in both is gone until its turn.

Former files stay beside the new ones until all are in place. When a step fails, the command puts them back, so a failure changes nothing. A folder is no file to replace or remove, and goes with its last file. Images without a shell get the command from a helper container. A stopped or paused container takes new files alone.

Changed uploads replace the container, unless `Upload::on_change` says what else to do. The plan then holds a `Change::Keep` with the files that differ:

| [INDEX] | [UPLOAD_CHANGE] | [EFFECT_OF_A_CHANGED_FILE]                                                           |
| :-----: | :-------------- | :----------------------------------------------------------------------------------- |
|  [01]   | `Recreate`      | New container takes over by the [rules of a replacement](#02-replacement)            |
|  [02]   | `Reload`        | File changes in the running container, and `ContainerSpec::reload` tells its program |
|  [03]   | `Replace`       | File changes in the running container, whose program watches it                      |
|  [04]   | `Keep`          | Nothing. The file only counts when a container starts                                |

- Reloads send a signal, `HUP` by default, or run a command in the container, once for all changed files. The probe runs after it
- `ProjectClient::signal` sends the signal from the host, as Docker would take its own `kill` for a stop and no longer restart the container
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

`ProjectClient::relay` connects a project's network to a socket of this computer, with the `relay` feature. `Relay::answer_to` gives the socket a name on that network. Containers connect to the name and port, for example `telemetry:4318`, and reach the address you pass, even one on loopback.

```rust
use core::net::SocketAddr;
use core::num::NonZero;

use zirbana_docker::relay::Relay;
use zirbana_docker::{DockerError, ProjectClient};

pub async fn receive(shop: &ProjectClient, port: NonZero<u16>, receiver: SocketAddr) -> Result<Relay, DockerError> {
    shop.ensure_network(shop.project.network()).await?;
    let relay = shop.relay(port, receiver).await?;
    relay.answer_to("telemetry").await.map(|()| relay)
}
```

Relays use a small container that holds the names and forwards over its own attached streams. No container dials the host, so rootless engines and host firewalls need no exception. Give a name to one relay or container at a time, as Docker answers a shared name with each address in turn.

When the container or its connection is lost, for example after the engine restarted, the relay starts both again and repeats that until it succeeds. Open connections end, and later ones reach the socket as before. Plans of the project leave the container alone.

`Relay::stand_in` puts a program of this computer in place of a running container, for example to debug it. The relay takes the container's names, then the container finishes its connections and stops. `Relay::step_back` starts the container, waits until it is ready, returns its names, ends the relay and hands you the container that runs. Peers always reach the container or the relay, except while a lost relay starts again.

Dropping the `Relay` ends the container, as does the end of your process. `close` waits for its removal and returns what failed.

### [05.4]-[PAUSES]

`ProjectClient::pause` stops the programs of containers in the middle of their work, for a moment in which nothing may change. Their connections stay open and wait. `Paused` holds the containers this call paused, so one that was paused before, is gone or does not run stays as it is. `Paused::missed` names the ones of these that can still run: somebody else paused them, also a moment before this call, or Docker is starting them again. When Docker cannot pause one of them, the others go on before the error returns.

`Paused::resume` wakes them and returns those that had already run again, for example since a restart of the engine, together with those it missed. A copy you took of their data meanwhile may not be consistent. Dropping the value wakes them in the background, which `Docker::finished` waits for.

State a limit for a pause that has to end without you, as when your process is killed or loses its network. A small container on the host then waits that long and wakes all containers of the call, also one that somebody else paused meanwhile. It runs before the first container is paused. Without a limit, record the IDs before you pause and pass them to `Docker::resume` afterwards, which leaves running containers alone.

Rootless engines need cgroup v2 with systemd to pause a container. Paused servers can hold confirmed writes in memory, so pause the programs that write and read the data from a running server.

## [06]-[PROGRESS_AND_LOGS]

`Docker::observed` takes a function that hears each step of a pull as `progress::Progress`. A step named `pulling <reference>` has the layers as its parts, with their transferred bytes, and ends as completed or failed. Builds of [zirbana-build](../build/README.md) report through the same type, and `progress::Reporter` reports steps of your own.

`ProjectClient::events` reports what the containers of a project do from a time on, such as their starts, exits, health, changed limits or restart policies, and removal. An exit says whether Docker starts the container again. `Action::Signalled` stands for `docker stop` and `docker kill`: until its next start, Docker leaves that container down once it ends. The stream goes on after a lost connection and repeats no event. Docker holds its latest 256 events, and none from before its own restart. When it no longer holds the events in between, the stream ends with `DockerError::EventsLost`. Observe the containers again and follow the events from there.

`Docker::logs` reads what a container printed as whole lines, even where Docker stores a long one in parts. `containers::logs::Selection` states the first and the last time, the number of last lines, and whether to follow the container through its restarts until it stops. `Line::bytes` holds the line as the program printed it, with its ending. `output::text` returns it as text.

## [07]-[ENGINES]

`Docker::connect` opens no connection, so a stopped engine shows at the first request. `Host::answer` returns the client of an engine that answers. It asks one that is still starting again until your time is over, and otherwise returns the last failure. With a time of zero it asks once. An engine that accepts the connection and says nothing counts as gone after 10 seconds.

`Host::prepare` brings a Linux `Machine` to an engine that this library can use, and returns the machine that reaches it. It installs Docker where there is none, starts a stopped one and adds the login of that machine to its group. An installed release stays, unless it is too old for this library. Where no Docker was, it first writes the file you name, by which [`docker::remove`](../../hosts/machine/README.md) knows that it may take Docker away again.

`Docker::daemon_id` asks which engine is behind the socket. Compare it with the ID you recorded before you change anything there, as a socket can lead to another engine later.

`Container::start_failure` says whether Docker lacked a network or the device of a volume when it last tried to start it. Both can come back, so `Docker::launch` may succeed later.

`Docker::statistics` inspects a container and measures it, and `Docker::usage` repeats that at an interval. `Docker::memory` costs one request and returns what a container uses with its limit, which is the memory of the machine for a container without one.

## [08]-[REQUIREMENTS]

- Engine API 1.57 or later, with images in the containerd store. `Docker::daemon` refuses graph drivers and names the setting to change
- Access to the socket of the engine, which equals root on that machine
- Access of the engine to `quay.io` for HTTP and TCP probes, drains, reapers and pauses with a limit
- Access to `registry.k8s.io` for lifetimes that renew on activity, and to `docker.io` for relays
- `containers::temporary::IMAGES` names the images of both lines, for engines that get them another way
- `Docker::with_request_timeout` limits the wait for response headers and [output after exit](#051-commands). Headers have no default deadline

Feature `relay`, on by default, adds [relays](#053-relays) and the SSH client of `zirbana-machine`. Without it, enable `ssh` of that package yourself to reach engines over SSH. Feature `opentelemetry` maps statistics of containers to metrics.

This package manages one engine at a time, and moves nothing to another when that fails. It builds no images, which [zirbana-build](../build/README.md) does. `export_image` and `import_image` give an image to another engine under the same digest, with every platform the first one holds. [Processes](../../../docs/design/processes.md#03-handover) describes what a Zirbana deployment does with these operations.
