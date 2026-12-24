# [APPLICATION_IMAGES]

`zirbana-build` builds images of Node, Python, Rust and .NET applications and of static files from a working tree. It reads what an application needs from its lock files, runs the build on BuildKit and publishes one index for every platform.

```rust,no_run
use std::collections::BTreeMap;
use std::path::Path;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{BuildError, Builder, Content, Image, WorkingTree};
use zirbana_docker::{Docker, Namespace};
use zirbana_registry::{Client, InspectedImage};

async fn publish(docker: &Docker, registry: &Client, repository: &Reference) -> Result<InspectedImage, NEVec<BuildError>> {
    let daemon = docker.daemon().await.map_err(BuildError::from)?;
    let evaluator = Evaluator::new(".cache/evaluations".into(), Namespace::new("site"));
    let working = WorkingTree::read(Path::new(".cache/snapshots"), Path::new(".")).await?;
    let content = Content::Files { folder: "public".into(), from: None };
    let image = Image { content, platforms: NEVec::new(daemon.platform.clone()), generated: BTreeMap::new(), labels: BTreeMap::new() };
    let capture = working.capture(&image, async |evaluation| evaluator.run(docker, &daemon.platform, evaluation).await).await?;
    capture.publish(&[Builder::docker(docker, &daemon).await?], registry, repository).await
}
```

Runners without a checkout or a builder read the result by digest with `Client::inspect` and start it with `Docker::acquire`.

## [01]-[CAPTURE]

`WorkingTree::read` takes a Git or Jujutsu checkout, including uncommitted changes, submodule files and the content of Git LFS files, and leaves its index alone. A folder outside version control follows its ignore files. Reading reports each path that is unmerged, holds an LFS pointer or belongs to a submodule with uncommitted work.

`WorkingTree::capture` selects the files a build reads and adds generated files to them. Python and .NET run their package managers through an `Evaluator`, which reuses results. The `Capture` holds those files and this definition, which serializes as JSON:

| [INDEX] | [FIELD]      | [CONTENT]                                             |
| :-----: | :----------- | :---------------------------------------------------- |
|  [01]   | `tree`       | Git tree of the selected and generated files          |
|  [02]   | `dockerfile` | Steps derived from the application and its lock files |
|  [03]   | `images`     | Builder and runtime images by digest                  |
|  [04]   | `arguments`  | Values the build embeds                               |
|  [05]   | `secrets`    | Names of the secrets its steps read                   |
|  [06]   | `labels`     | Labels of the image                                   |
|  [07]   | `cross`      | Whether any builder can produce every platform        |
|  [08]   | `platforms`  | Target platforms                                      |

`ImageDefinition::digest` covers every field. Captures with equal inputs share it across checkouts, commits and folders of a repository. Environments that embed different `arguments` have different digests and cannot share an image. `ImageDefinition::published_in` names the published image in a repository, which a runner holding the JSON alone can read.

## [02]-[BUILD]

`Builder::docker` uses the BuildKit inside a Docker Engine, local or over SSH. `Builder::connect` takes a stream to a standalone BuildKit. Set `credentials` for private base images, `secrets` for package registries, `cache` for a registry cache and `observer` for BuildKit's status events.

- `Capture::publish` builds each platform on a builder that runs it and returns one index of them by digest, with their provenance
- `Capture::load` keeps the image in the builder's own Docker Engine
- `Capture::pack` returns the capture as an OCI layout, and `Capture::fetch` reads it from a registry on a runner without the checkout

Each platform is pushed under the digest of its own definition. Publishing again finds the platforms the registry holds and builds the rest. A runner without a builder for a platform pushes the others and reports it. The runner that adds the last platform writes the index.

`Application.secrets` names variables that the build steps read from `Builder.secrets`. The image, its definition and its provenance hold the names alone. `Application.images` replaces the pinned builder and runtime images where a project states a toolchain outside the catalog.

`Application.project` scopes writable build output caches along with workspace, build command, arguments and platform. Builds on a daemon share package stores within each toolchain and platform pair.

Use `Builder::solve` to submit a native `SolveRequest` with an LLB definition, frontend, exporter or external cache.
