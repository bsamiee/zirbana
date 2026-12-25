# [DOCKER]

`zirbana-docker` brings the containers, networks and volumes of a project on one Docker Engine to the state you describe. It starts a new version beside the old one where both can run, and returns to the old one when the new one fails.

This example starts or replaces a web server and returns its address on this computer:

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

`PinnedImage::parse` reads a reference with a digest, and [zirbana-registry](../registry/README.md) finds the digest of a tag. `ContainerSpec::service` publishes ports on `127.0.0.1`, restarts the container after each exit and rotates its logs.

## [01]-[PLANS]

`Plan::new` takes every container the project should have. It replaces those whose settings differ, and removes containers and networks that your list omits. `Plan::steps` names both. New resource limits and restart policies go to the running container, while a removed limit replaces it. Names, networks and volumes of somebody else are refused before anything changes.

- `Docker::converge` plans one container and leaves the others alone, as `Observation::retain_others` does for a whole plan
- Containers under a new name are new, and the old one is stopped at once. State its name in `ContainerSpec::replaces` to hand over
- Members of a set, the third argument, start in order. Without an owner of the project, a replaced one replaces those after it
- Labels and variables in `Provenance`, such as a commit, replace nothing when they change
- `Plan::without_removals` leaves out what your list omits, to remove it once the new versions serve

After a failure, independent steps still finish. `apply_plan` returns the failures alone, and `advance_plan` also what completed. Observe and plan again to continue.

Nothing locks a project. Another process, or a second run of yours beside one that still runs, takes a replacement under way for an interrupted one and can undo it. Let one change a project at a time. If you keep a lock or lease for that, pass a closure that asks for it to `Docker::fenced`. It is asked before each write, and its error stops that write as `DockerError::Fenced`. Reads pass, and a replacement that fails is still undone.

## [02]-[REPLACEMENT]

New versions start beside a running old one, unless both need the same fixed host port, writable volume or folder, stated address or device. Volumes that an image declares count as well. `volumes_from`, the network of the host or of another container, and a set with more than one changed member also rule it out. Then the versions run in turn:

| [INDEX] | [STEP]        | [BESIDE]                                            | [IN_TURN]                                    |
| :-----: | :------------ | :-------------------------------------------------- | :------------------------------------------- |
|  [01]   | Start         | New container starts under a temporary name         | Old one is stopped first, without a drain    |
|  [02]   | Ready         | It gets its aliases, then the name of the old one   | It gets the name. Until then, nothing serves |
|  [03]   | Leave         | Old one drains, gives up its aliases and is stopped | Old one is removed                           |
|  [04]   | New one fails | It is removed, and the old one served all the time  | It is removed, and the old one starts again  |

Draining keeps accepted connections for up to the old container's own `ContainerSpec::drain`, 10 seconds by default, so a new value counts from the next replacement on. An old container with a published port keeps its aliases until it has drained, as Docker resets the connections of that port when the aliases go. Without one, it gives them up first and gets no new connections.

From the moment the new one is ready until the old one gives them up, aliases reach both versions. The container's name moves by two renames, between which it resolves to neither, so clients have to retry a failed lookup. A new container can start twice, as Docker may give it another address with its aliases.

### [02.1]-[LOSS_AND_INTERRUPTION]

- Files outside volumes go with the old container. Volumes your request names always stay
- Volumes an image declares move to the new version if it declares the same path. Otherwise they stay, and a warning names them
- Containers that stay get a named volume for each path that their image or request declares and nothing is mounted on. It belongs to the `identity` in the project, and serves the container again when it returns, also under another name
- Containers of a session, with a deadline or with `AutoRemove` get anonymous volumes, and so does each container of `Docker::create`
- Old containers with `AutoRemove` go when they stop, with their unnamed volumes. If one has to stop first, a copy takes its place in case the new version fails: its settings, its volumes, and the uploads that the new version has too. If Docker refuses the copy, a warning says so and there is no way back
- First versions that fail their probe are stopped and stay for their logs, or are removed if they have `uploads`

What an interruption leaves:
- Caller drops the future -> Goes back by itself if the new container is not ready, or completes
- Process killed before the name moved -> Next plan goes back. Nothing serves until then if the old one had to stop
- Process killed after the name moved -> Next plan completes if the new one is still ready, or goes back
- Process killed with an old one removed -> Next plan removes the others
- Process killed while an old one with `AutoRemove` stops -> Next plan goes back to its copy, without the files outside volumes

Dropped replacements go on in the runtime, so await `Docker::finished` before your process ends. `Docker::release_later` starts a release of your own once such work has ended, and `finished` waits for it too. Within the process, observing, applying and settling the project wait for them, through any `Docker`. A task you abort counts as dropped once you have joined it.

### [02.2]-[KEEP_THE_OLD_VERSION]

`Retention::Keep` leaves the old container until `Docker::settle` decides. It takes the ID of the new container, so a version that somebody installed since stays as it is. `KeepRunning` refuses a replacement that would have to stop it.

- `Complete` drains and removes the old container, and `RollBack` returns to it and removes the new one
- `Archive` drains and stops it, and renames it to `<namespace>.retained.<id>`. `Docker::launch` starts it again, with its aliases

Settle before you plan the next version. A plan that finds both goes by `Observation::serving`, the IDs that clients use. With the new one alone in it, the plan archives the old one and continues. With neither, it returns to the old version first, and with both it refuses. The next plan also removes archived containers, unless `serving` names them or `retain_others` is set.

## [03]-[READINESS]

| [INDEX] | [PROBE]         | [READY_WHEN]                                    | [AFTERWARDS]                    |
| :-----: | :-------------- | :---------------------------------------------- | :------------------------------ |
|  [01]   | `Command`       | Command exits with status 0                     | Engine repeats the command      |
|  [02]   | `Http` or `Tcp` | Status below 400, or an accepted connection     | Next plan asks, unless recorded |
|  [03]   | None            | Check of the image or request passes            | Engine repeats that check       |
|  [04]   | `port` alone    | Port accepts, if neither image nor request asks | Next plan asks, unless recorded |
|  [05]   | Neither         | Running, also when its program ends right after | Nothing asks                    |

`ContainerSpec::service` states its first port. HTTP and TCP probes dial the container's network address, so its program has to listen on more than `127.0.0.1`. `Probe::within` bounds the wait, one minute by default.

Each plan asks these probes, and a `port` alone, again for a running container. State the IDs of containers you saw ready in `Observation::ready` to spare that. Plans then ask only after a restart within the last `Probe::within`, and do not notice a container that stopped answering. A command runs again while Docker does not call its container healthy. A running container that fails its probe is reported and left as it is.

## [04]-[REMOVAL]

| [INDEX] | [OPERATION]                       | [REMOVES]                                                | [NEVER_TOUCHES]                          |
| :-----: | :-------------------------------- | :------------------------------------------------------- | :--------------------------------------- |
|  [01]   | `Plan` of project, `remove_owned` | Containers and networks outside your list, or one        | Named volumes, containers with a session |
|  [02]   | `stop_and_remove`                 | Any container you name                                   | Named volumes                            |
|  [03]   | `remove_scope`, `reaper`          | Containers, networks and volumes of sessions, with data  | Objects without a session label          |
|  [04]   | `Sweep::remove_expired`           | Containers past their deadline, and ended helpers        | Named volumes                            |
|  [05]   | `prune_images`                    | Names of images that `keep` refuses, on the whole engine | Images of running or stopped containers  |

Removing a container for good also deletes its anonymous volumes, unless another container uses them. Only a replacement keeps them. `Observation::storage` says which volumes of a container a removal keeps and which go. It sends the stop signal without a drain. Repeat a removal that was cut off. A plan with an empty list removes a whole project except its named volumes, which `remove_volume` deletes.

A command started with `attach_exec` goes on in its container after you drop `Attached`. `end_exec` ends it as a closed terminal would, with `SIGHUP` to its process group, and with `SIGKILL` after ten seconds.

### [04.1]-[SESSIONS_AND_DEADLINES]

`Project::owned_by` labels all objects of a project with a session, volumes included. `Docker::reaper` starts a container that removes such a `Scope` once your process ends, is killed or drops the `Reaper`. After a restart of Docker, or when `Reaper::lost` returns, call `remove_scope`.

`Lifetime::labels` give a container a deadline, and `Sweep::remove_expired` ends what is due when you call it. State every engine whose containers keep a record in the folder `Sweep::deadlines`, as it forgets the record of a container that none of them has. A lifetime that renews on activity needs its record. Without it, a container past its deadline gets its whole time again.

### [04.2]-[IMAGES]

`prune_images` asks `keep` about each name of each unused image, also of those that other programs pulled, so return `true` for names that are not yours. `keep` answers for the listed image, and again for its present names before one is removed.

## [05]-[FILES_AND_IMAGES]

- `ContainerSpec::uploads` are written before the start. New content replaces the container, unless `UploadChange::Keep` leaves it to `replace_file`
- `export_image` writes an image to the [temporary folder](../registry/README.md#05-limits), and `import_image` gives it to another engine with its names
- Engines behind SSH pull the layers they lack, or get the whole image where the server forwards no port

## [06]-[REQUIREMENTS]

- Engine API 1.57 or later, with images in the containerd store. `Docker::daemon` refuses graph drivers and names the setting to change
- Access to the engine's socket, which equals root on that machine. Over SSH, it is `/var/run/docker.sock`, or the `docker` program
- Engine access to `quay.io` for HTTP and TCP probes, drains, reapers and `end_exec`, and to `registry.k8s.io` for lifetimes that renew

When the helper of a drain cannot start, a warning says so and the old container stops at once. Requests have no time limit unless `Docker::with_request_timeout` sets one. Feature `ssh`, on by default, adds `Host::Ssh`, and `opentelemetry` maps container statistics to metrics.

[Processes](../../../docs/design/processes.md) describes what a Zirbana deployment does with these operations.
