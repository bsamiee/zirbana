# [DOCKER]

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

`ContainerSpec` holds a native Engine request, image, readiness probe and uploaded files. The plan compares the requested configuration with the container's recorded fields and live settings. Creation uses the daemon's image ID and the network IDs from the plan.

`UploadChange::Keep` lets a caller update file contents in place. The destination, mode and ownership still take effect through replacement.

Replacement can start one candidate beside its predecessor when their ports, storage, devices and addresses allow it. `Docker::replace` also accepts a set that changes together. `Retention` keeps predecessors for `complete_handover`, `archive_handover` or `roll_back_handover`. Container names record each step so `recover_replacements` can resume after interruption.

Requests wait for the engine to answer. A deadline of the caller ends them, or `Docker::with_request_timeout` where each request has its own.

Images live in the containerd store. `Docker::daemon` refuses an engine that still uses a graph driver and names the setting that moves it.

`export_image` returns an image as an OCI layout and `import_image` gives it to another engine under its digest and name. An engine reached over SSH pulls the layers it lacks through that connection. Where its server forwards no port, it receives the whole image. `prune_images` removes images with a label once no container uses them, except digests its caller keeps and images tagged since a given time.

`Docker::api` returns the Bollard client for any Engine operation this package leaves out. The rest covers bounded commands, interactive exec streams, files, logs, readiness and expiring containers.

| [INDEX] | [FEATURE]       | [ADDS]                                                 |
| :-----: | :-------------- | :----------------------------------------------------- |
|  [01]   | `ssh`           | `Host::Ssh` over an open SSH connection. On by default |
|  [02]   | `opentelemetry` | Container statistics as OpenTelemetry metrics          |
