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

`Plan` holds steps in dependency order. Each step names its change and the resources it needs. A container waits for its image, its new networks and volumes, the member before it in a set, and any departing container that holds a port, volume, device or address it takes. Containers that wait on each other, as when they exchange ports, become one replacement. `Plan::execute` runs ready steps within a bound and returns the native ID of each resource. After a failure, independent steps still finish.

`ContainerSpec` holds a native Engine request with an image pinned by digest. The plan compares it with the container's recorded fields and live settings, and updates resource limits and the restart policy in place. `Provenance` records labels and variables that never replace a container.

## [02]-[REPLACEMENT]

Candidates start beside their predecessor when their ports, storage, devices and addresses allow it. Once ready, a candidate takes over the container's name. Give clients that name, or `<container>.<network>`, as Docker DNS moves it to the new container within milliseconds. Between the renames the name resolves to neither, so a client retries a failed lookup. An alias resolves to both containers until the predecessor exits.

Predecessors keep the connections they accepted for up to `ContainerSpec::drain`, and then receive their stop signal. `Retention` keeps a predecessor instead, until `Docker::settle` completes, archives or rolls back the handover. Container names record each step, so an interrupted replacement resumes in the next plan or through `recover_replacements`.

## [03]-[HEALTH]

| [INDEX] | [PROBE]         | [READY_WHEN]                                 | [AFTERWARDS]                     |
| :-----: | :-------------- | :------------------------------------------- | :------------------------------- |
|  [01]   | None            | Running, and healthy if the image has checks | Engine repeats the image's check |
|  [02]   | `Command`       | Command exits with status 0                  | Engine repeats the command       |
|  [03]   | `Http` or `Tcp` | Helper container in its network reaches it   | No further checks, unless stated |

Set `healthcheck` in the request to change the interval, timeout or retries, or to add a command beside an HTTP probe.

## [04]-[OTHER_OPERATIONS]

Requests wait for the engine to answer. A deadline of the caller ends them, or `Docker::with_request_timeout` where each request has its own.

- `usage` streams a container's measurements. `statistics` takes one sample, in milliseconds when given the previous one
- `UploadChange::Keep` lets a caller update file contents in place. The destination, mode and ownership still take effect through replacement
- Bounded commands, exec streams, files, logs, image transfer between engines and expiring containers have operations of their own
- `Docker::api` returns the Bollard client for any other Engine operation

| [INDEX] | [FEATURE]       | [ADDS]                                                 |
| :-----: | :-------------- | :----------------------------------------------------- |
|  [01]   | `ssh`           | `Host::Ssh` over an open SSH connection. On by default |
|  [02]   | `opentelemetry` | Container statistics as OpenTelemetry metrics          |
