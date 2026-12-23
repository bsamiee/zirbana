# [APPLICATION_IMAGES]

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

`WorkingTree` captures a Git or Jujutsu checkout, including uncommitted changes and submodules, without touching its index. Git capture takes the content of Git LFS files present in the checkout and reports paths that still contain pointers. `Application::inputs` lists the files its build reads. Python and .NET use an `Evaluator` to run their package managers in a pinned image and reuse results. `ImageDefinition::identity` lets callers reuse images built from the same inputs.

`Application.project` scopes writable build output caches along with workspace, build command, arguments and platform. Builds on a daemon share package stores within each toolchain and platform pair.

Source files use the BuildKit connection. Use `solve` over a connected Docker Engine or standalone BuildKit stream to submit a native `SolveRequest` with an LLB definition, frontend, exporter or external cache.
