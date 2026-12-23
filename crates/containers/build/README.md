# Application images without a Dockerfile

`zirbana-build` builds images of Node, Python, Rust and .NET applications from a working tree. It reads what an application needs from its lock files and submits the build to the BuildKit inside a Docker Engine, local or remote.

```rust,no_run
use std::collections::BTreeMap;
use std::path::Path;

use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use zirbana_build::{BuildError, ImageBuild, ImageContent, ImageDefinition, WorkingTree, build};
use zirbana_docker::Docker;

async fn publish(docker: &Docker) -> Result<Digest, NEVec<BuildError>> {
    let platform = docker.daemon().await.map_err(BuildError::from)?.platform;
    let working = WorkingTree::capture(Path::new(".cache/snapshots"), Path::new(".")).await?;
    let content = ImageContent::Files { folder: Path::new("public"), generated: None };
    let source = working.scope(content.paths()).await?;
    let definition = ImageDefinition::try_from(&content)?;
    let image = ImageBuild { name: "site:latest", definition: &definition, source: &source, builder: &platform, platform: &platform, labels: &BTreeMap::new() };
    Ok(build(docker, &image).await?)
}
```

`WorkingTree` captures a Git or Jujutsu checkout, uncommitted changes and submodules included, without touching its index. For an application, `Application::inputs` lists the files its build reads. Python and .NET ask their own package managers, which an `Evaluator` runs in a pinned image and caches by input. `ImageDefinition::identity` is equal for equal inputs, so a caller can skip a build whose image exists.

`Application::cache_namespace` names the project whose builds share compiled output between runs. Builds of one project take turns writing it, and projects never read each other's.

Source files travel over the same connection as the build, so a remote engine needs no Git, registry or route back.
