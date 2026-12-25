# [DOCKER]

`zirbana-docker` brings the containers, networks and volumes of a project on one Docker Engine to the state you describe. It reaches the engine over a Unix socket, a Linux virtual machine's socket or SSH.

```rust,no_run
use core::num::NonZero;
use std::path::Path;

use nonempty_collections::NEVec;
use zirbana_docker::projects::Namespace;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Project};

async fn converge(containers: Vec<ContainerSpec>) -> Result<(), NEVec<DockerError>> {
    let bound = const { NonZero::new(4).unwrap() };
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let observed = docker.observe_project(&project, bound).await?;
    let plan = Plan::new(&project, &containers, &[], &observed)?;
    docker.apply_plan(&project, plan, bound).await.map(drop)
}
```

`Docker::converge` does the same for a single container and leaves the rest of the project alone.

## [01]-[PLANS]

`Plan` holds steps in dependency order. Each step names its change and the resources it needs. A container waits for its image, its new networks and volumes, the member before it in a set, and any departing container that holds a port, volume, device or address it takes. Containers that wait on each other, as when they exchange ports, become one replacement. `Plan::execute` runs ready steps within a bound and returns the native ID of each resource. After a failure, independent steps still finish, and `Progress::withheld` names what each remaining one needed.

`Plan::select` keeps the steps of chosen resources, and refuses a selection that needs a change outside it. `Plan::separate` splits a plan into parts that share nothing.

`ContainerSpec` holds a native Engine request with an image pinned by digest. The plan compares it with the container's recorded fields and live settings, and updates resource limits and the restart policy in place. `Provenance` records labels and variables that never replace a container. `ContainerSpec::service` fills the network, alias, loopback ports, restart policy and rotated logs of a container that keeps running.

## [02]-[REPLACEMENT]

Candidates start beside their predecessor when their ports, storage, devices and addresses allow it. Once ready, a candidate takes over the container's name. Give clients that name, or `<container>.<network>`, as Docker DNS moves it to the new container within milliseconds. Between the renames the name resolves to neither, so a client retries a failed lookup.

Leaving predecessors first give up their aliases and keep their addresses. New connections through an alias reach the candidate, and accepted ones go on for up to `ContainerSpec::drain`. The predecessor then receives its stop signal. `Retention` keeps a predecessor instead, until `Docker::settle` completes, archives or rolls back the handover. Until then an alias resolves to both. An archived container has its aliases back for a later start.

Container names record each step. A caller that stops waiting, as at a deadline, leaves the replacement to itself: it returns to the predecessors, or goes forward once the first of them leaves. `Docker::finished` returns when that has ended. After a killed process, the next plan or `recover_replacements` settles what was interrupted. It finishes when the candidates have their names and are still ready, and brings the predecessors back otherwise.

Plans, `converge` and `replace` give a container that stays a named volume for each path its image or request declares as a volume and nothing else is mounted on. The volume belongs to the `identity` in the project. It outlives the container, and serves it again when it returns, also under another name. Containers that end with their session, at their deadline or through `auto_remove` get anonymous volumes, which go with them, and so does each container of `Docker::create`.

The next version takes over the volume at a path it declares too, or mounts there without a source. When it has no use for a volume, the volume stays and a warning names it. An anonymous one that was passed on is still removed with its last container. `Observation::storage` says which volumes a removal keeps and which go.

## [03]-[HEALTH]

| [INDEX] | [PROBE]         | [READY_WHEN]                                 | [AFTERWARDS]                     |
| :-----: | :-------------- | :------------------------------------------- | :------------------------------- |
|  [01]   | None            | Running, and healthy if the image has checks | Engine repeats the image's check |
|  [02]   | `Command`       | Command exits with status 0                  | Engine repeats the command       |
|  [03]   | `Http` or `Tcp` | Helper container in its network reaches it   | Next plan asks, unless recorded  |

Results the engine recorded before the wait do not count. A failure names the command, its status and the first and last lines it printed.

Each plan of a running container with an HTTP or TCP probe asks it again, `converge` included. A caller that saw it ready can record its ID and state it in `Observation::ready`. The plan then asks only if the container restarted and could still be starting. State a command as probe, or watch the server from outside, to learn that it stopped answering.

Set `healthcheck` in the request to change the interval, timeout or retries, or to add a command beside an HTTP probe.

## [04]-[OTHER_OPERATIONS]

Requests wait for the engine to answer. A deadline of the caller ends them, or `Docker::with_request_timeout` where each request has its own.

Images live in the containerd store. `Docker::daemon` refuses an engine that still uses a graph driver and names the setting that moves it.

`export_image` returns an image as an OCI layout that holds its name. `import_image` gives another engine the content it lacks and that name. An engine reached over SSH pulls the layers it lacks through that connection. Where its server forwards no port, it receives the whole image. `prune_images` removes each name its caller does not keep from the images no container uses, and the image with its last name. It asks the caller by what the list of images says, and again by the image itself before it removes a name.

- `usage` samples a container at an interval, with its state and limits. `statistics` takes one sample, at once if given the previous one
- `UploadChange::Keep` lets a caller update file contents in place. The destination, mode and ownership still take effect through replacement
- `remove_expired` ends containers past their deadline and helpers that no longer run
- Homes without a record of a container that renews start their own count. Records of another engine stay until their time has passed
- Bounded commands, exec streams, files, logs and expiring containers have operations of their own
- `remove_scope` removes the containers, networks and volumes labelled with one home, engine and session, except those still in use
- `reaper` starts one container per scope. It holds the engine's socket and removes the scope once the engine closes its caller's connection
- `Reaper::lost` returns the failure that ended the reaper. Dropping a `Reaper` removes its scope
- `HelperContainer` runs commands in a container of its own. The engine removes it once its owner ends, drops it or is killed
- `Docker::api` returns the Bollard client for any other Engine operation

| [INDEX] | [FEATURE]       | [ADDS]                                                 |
| :-----: | :-------------- | :----------------------------------------------------- |
|  [01]   | `ssh`           | `Host::Ssh` over an open SSH connection. On by default |
|  [02]   | `opentelemetry` | Container statistics as OpenTelemetry metrics          |
