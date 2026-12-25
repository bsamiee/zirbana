# [DOCKER]

`zirbana-docker` brings the containers, networks and volumes of a project on one Docker Engine to the state you describe. It starts a changed container beside its old version where both can run, and returns to the old version when the new one fails.

This example starts a web server from a pinned image, or replaces the version that runs, and returns its address on this computer:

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
    let probe = Probe { check: Some(Check::Http { port: PORT, path: "/health".to_owned() }), within: Duration::from_secs(30) };
    let web = ContainerSpec { probe, drain: Duration::from_secs(20), ..service };

    let observed = docker.observe_project(&project, BOUND).await?;
    let plan = Plan::new(&project, &[web], &[], &observed)?;
    docker.apply_plan(&project, plan, BOUND).await?;

    let held = docker.container(&project.container_name("web")).await?;
    Ok(held.and_then(|held| ports::endpoint(&held, PORT, IpAddr::is_loopback)))
}
```

Its first run creates network `example.shop` and container `example.shop.web`. Another run with the same image changes nothing. `PinnedImage::parse` reads a reference with a digest, and [zirbana-registry](../registry/README.md) finds the digest of a tag. Requests and answers of the engine are types of `bollard`, which your crate has to depend on as well.

`ContainerSpec::service` joins the project's network under an alias, publishes ports on `127.0.0.1`, restarts the container after each exit and rotates its logs. Construct a `ContainerSpec` yourself for other settings.

## [01]-[PLANS]

`Plan::new` takes every container the project should have. It creates what is missing, replaces containers whose settings differ, and removes containers and networks of the project that your list omits. New resource limits and restart policies go to the running container, while a removed limit replaces it. Names, networks and volumes of somebody else are refused as `DockerError::Conflict` before anything changes.

Read `Plan::steps` before you apply them. `Change::Remove` names what goes, and an `Install` lists for each member its predecessor and the settings that differ.

- `Docker::converge` plans one container and leaves the others alone. `Observation::retain_others` does so for a whole plan
- Containers under a new name are new, and the old one is stopped at once. State its name in `ContainerSpec::replaces` to hand over
- Members of a set, the third argument, start in their order. In a project without an owner, a replaced one replaces those after it
- `Provenance` records labels and variables, such as a commit, and their change replaces nothing
- `Plan::select` keeps the steps of chosen resources, and refuses a selection that needs a change outside it
- `Plan::separate` splits a plan into parts that share nothing, to give each its own deadline
- `Plan::without_removals` leaves out what your list omits, to remove it once the new versions serve

Steps run as soon as what they need is done. After a failure, independent steps still finish. `apply_plan` then returns the failures, and `advance_plan` also what completed and what each remaining step waited for. Observe and plan again to continue. A container that somebody replaced after you observed it is refused as `DockerError::InputChanged`.

Nothing locks a project. A second caller takes a running replacement for an interrupted one and can undo it, so let one caller at a time change a project.

## [02]-[REPLACEMENT]

New versions start beside a running old one, unless both need the same fixed host port, writable volume or folder, stated address or device. Volumes that an image declares count as well. `AutoRemove`, `volumes_from`, the network of the host or of another container, and a set with more than one changed member also rule it out. Then the versions run in turn:

| [INDEX] | [STEP]        | [BESIDE]                                           | [IN_TURN]                                    |
| :-----: | :------------ | :------------------------------------------------- | :------------------------------------------- |
|  [01]   | Start         | New container starts under a temporary name        | Old one is stopped first, without a drain    |
|  [02]   | Ready         | It gets its aliases, then the name of the old one  | It gets the name. Until then, nothing serves |
|  [03]   | Leave         | Old one gives up its aliases and drains            | Nothing left to drain                        |
|  [04]   | End           | Old one gets its stop signal and is removed        | Old one is removed                           |
|  [05]   | New one fails | It is removed, and the old one served all the time | It is removed, and the old one starts again  |

Draining keeps connections that the old container accepted, for up to its own `ContainerSpec::drain`, 10 seconds by default. A changed `drain` therefore counts from the next replacement on. After its stop signal, a container has the `stop_timeout` of its request before the engine kills it.

Give clients the alias, the container's name or `<container>.<network>`. Beside each other, both versions answer to the alias from the moment the new one is ready until the old one drains. In turn, the alias leads to the new one as soon as it starts. Between the renames that move the name, it resolves to neither, so clients have to retry a failed lookup.

### [02.1]-[WHAT_IS_LOST]

- Files outside volumes go with the old container
- Volumes your request names stay, whatever happens to the container
- Volumes an image declares move to the new version if it declares the same path. Otherwise they stay, and a warning names them
- Old containers with `AutoRemove` are deleted when they stop. If the new one fails, neither is left

### [02.2]-[INTERRUPTION]

| [INDEX] | [CUT_OFF]                              | [RESULT]                                                                  |
| :-----: | :------------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | Caller drops the future                | Goes back by itself if the new container is not ready, or completes       |
|  [02]   | Process killed before the name moved   | Next plan goes back. Nothing serves until then if the old one had to stop |
|  [03]   | Process killed after the name moved    | Next plan completes if the new one is still ready, or goes back           |
|  [04]   | Process killed with an old one removed | Next plan removes the others                                              |
|  [05]   | Reply to a request lost                | State of the container decides whether the request took effect            |

Await `Docker::finished` before your process ends or plans again, as a dropped replacement goes on in a task of the runtime. `recover_replacements` does what the next plan would do, for a program that changes nothing else at that moment. First versions have nothing to go back to: a container that fails its probe is stopped and stays under its name for its logs, or is removed if it has `uploads`.

### [02.3]-[KEEP_THE_OLD_VERSION]

`Retention::Keep` leaves the old container until you decide, for example after you moved the traffic of a proxy. `KeepRunning` refuses a replacement that would have to stop it. While both run, aliases resolve to both.

- `Docker::settle` with `Complete` drains and removes the old container
- `Archive` drains and stops it, and renames it to `<namespace>.retained.<id>`. `Docker::launch` starts it again, with its aliases
- `RollBack` returns to it and removes the new one

Settle before you plan the next version. A plan that finds both goes by `Observation::serving`, the IDs that clients use. With the new one alone in it, the plan archives the old one and continues. With neither, it returns to the old version first, and with both it refuses. Archived containers are not in your list, so the next plan removes them unless `serving` names them or `retain_others` is set.

## [03]-[READINESS]

| [INDEX] | [PROBE]         | [READY_WHEN]                                  | [AFTERWARDS]                     |
| :-----: | :-------------- | :-------------------------------------------- | :------------------------------- |
|  [01]   | None            | Running, and healthy if the image has a check | Engine repeats the image's check |
|  [02]   | `Command`       | Command exits with status 0                   | Engine repeats the command       |
|  [03]   | `Http` or `Tcp` | Status below 400, or an accepted connection   | Next plan asks, unless recorded  |

HTTP and TCP probes dial the container's network address, so its program has to listen on more than `127.0.0.1`. `Probe::within` bounds the wait, one minute by default. Failures hold the last answer, or the exit status and the last lines the program printed. Set `healthcheck` in the request to change interval, timeout or retries, or to add a command beside an HTTP probe.

Each plan asks the HTTP or TCP probe of a running container again, `converge` included, and starts a helper container for it. To spare that, record the ID of a container you saw ready and state it in `Observation::ready`. Plans then ask only after a restart within the last `Probe::within`, and do not notice that a recorded container stopped answering. Use a command as probe, or watch the container from outside.

When a running container fails its probe, the plan reports it and leaves the container as it is.

## [04]-[REMOVAL]

| [INDEX] | [OPERATION]              | [REMOVES]                                                 | [NEVER_TOUCHES]                          |
| :-----: | :----------------------- | :-------------------------------------------------------- | :--------------------------------------- |
|  [01]   | `Plan` of the project    | Its containers and networks outside your list             | Named volumes, containers with a session |
|  [02]   | `remove_owned`           | One container of the project                              | Named volumes, containers with a session |
|  [03]   | `stop_and_remove`        | Any container you name                                    | Named volumes                            |
|  [04]   | `remove_scope`, `reaper` | Containers, networks and volumes of sessions, with data   | Objects without a session label          |
|  [05]   | `remove_expired`         | Containers past their deadline, and ended helpers         | Named volumes                            |
|  [06]   | `prune_images`           | Every image of the engine that `keep` answers `false` for | Images of running or stopped containers  |

Removing a container for good also deletes its anonymous volumes, those of its image included, unless another container uses them. Only a replacement keeps them. Each removal sends the stop signal without a drain first. Repeat one that was cut off: what is gone counts as removed.

Plans never delete a named volume, not even an empty list, which removes everything else of the project. Delete it with `remove_volume`.

### [04.1]-[SESSIONS]

`Project::owned_by` labels all objects of a project with a home, an engine and a session, volumes included. `Docker::reaper` starts a container that removes such a `Scope` once your process ends, also when it is killed. It does the same when you drop the `Reaper`. Await `Reaper::lost` to learn that it ended early. After a restart of Docker, call `remove_scope`, as the reaper is gone. Each scope has one reaper at a time, which holds the engine's socket as root and has no network.

### [04.2]-[DEADLINES]

Add `Lifetime::labels` to a request to give a container a deadline. Nothing happens at that time by itself: `remove_expired` ends what is due when you call it. A lifetime that renews on activity counts accepted connections at each call, and records them in the folder `Sweep::deadlines`. Without that record, a container past its deadline gets its whole time again.

### [04.3]-[IMAGES]

`prune_images` looks at all images of the engine, also those that other programs pulled. Return `true` from `keep` for each image without a label of yours. It is asked twice, and `Image::tagged` holds a time only in the second call.

## [05]-[FILES_AND_IMAGES]

- `ContainerSpec::uploads` are written before the start. New content replaces the container, unless `UploadChange::Keep` leaves it to you
- Uploads into storage that the old version still uses are refused as `DockerError::SharedUpload`
- `replace_file` exchanges one file of a running container at once, so that a reader sees the old or the new content whole
- `export_image` returns an image as an OCI layout, and `import_image` gives it to another engine with its names
- Engines behind SSH pull the layers they lack through that connection. Where the server refuses to forward a port, they get the whole image
- `HelperContainer` runs commands in a container of its own, which the engine removes once its owner drops it or is killed

`Docker::api` returns the Bollard client for everything else.

## [06]-[REQUIREMENTS]

- Engine API 1.57 or later. An older engine is refused as `DockerError::Outdated`
- Images in the containerd store. `Docker::daemon` refuses the older graph drivers and names the setting to change
- Access to the engine's socket, which equals root on that machine
- Over SSH, socket `/var/run/docker.sock`, or the `docker` program where the server forwards no socket
- Engine access to `quay.io` for the helper image of HTTP and TCP probes, drains and reapers
- Engine access to `registry.k8s.io` for lifetimes that renew on activity

When the helper of a drain cannot start, a warning says so and the old container stops at once. Requests have no time limit. Drop the future at your own deadline, or bound every request with `Docker::with_request_timeout`. `Docker::connect` sends nothing, while `Host::answer` also proves that an engine listens.

| [INDEX] | [FEATURE]       | [ADDS]                                                 |
| :-----: | :-------------- | :----------------------------------------------------- |
|  [01]   | `ssh`           | `Host::Ssh` over an open SSH connection. On by default |
|  [02]   | `opentelemetry` | Container statistics as OpenTelemetry metrics          |

[Processes](../../../docs/design/processes.md) describes what a Zirbana deployment does with these operations.
