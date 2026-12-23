# Docker projects from Rust

`zirbana-docker` plans and applies the containers, networks and volumes of a project on one Docker Engine, reached over a Unix socket, a Linux virtual machine's socket or SSH.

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
    docker.recover_replacements(&project, None).await?;
    let observed = docker.observe_project(&project, bound).await?;
    let plan = Plan::new(&project, &containers, &[], &observed)?;
    docker.apply_plan(&project, plan, Vec::new(), &Default::default(), bound).await
}
```

`ContainerSpec` holds a native Engine request beside its image, readiness probe and uploaded files. Each container's labels record a digest of every field it was created from, so a plan names the fields a change touches, and the fields another tool changed by recreating the container.

Replacement starts the new container beside the old one when their ports, storage, devices and addresses allow it, and stops the old one first otherwise. `Docker::replace` accepts one container or a set that changes together. `Retention` states whether the old containers go at once or stay until `complete_handover` or `roll_back_handover`. Each step is recorded in container names, and `recover_replacements` finishes or reverses whatever a stopped process left.

Requests wait for the engine to answer. A deadline of the caller ends them, or `Docker::with_request_timeout` where each request has its own.

`Docker::api` returns the Bollard client for any Engine operation this package leaves out. The rest covers bounded commands, interactive exec streams, files, logs, readiness, image transfer between engines and expiring containers.

| [INDEX] | [FEATURE]       | [ADDS]                                                 |
| :-----: | :-------------- | :----------------------------------------------------- |
|  [01]   | `ssh`           | `Host::Ssh` over an open SSH connection. On by default |
|  [02]   | `opentelemetry` | Container statistics as OpenTelemetry metrics          |
