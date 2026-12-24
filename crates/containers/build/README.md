# [APPLICATION_IMAGES]

`zirbana-build` builds images of Node, Python, Rust and .NET applications and of static files from a working tree. It reads what an application needs from its lock files, runs the build on BuildKit and publishes one index for every platform.

```rust,no_run
use std::path::Path;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Build, BuildError, Builder, Content, Destination, Image, WorkingTree};
use zirbana_docker::{Docker, Namespace};
use zirbana_registry::{Client, PinnedImage};

async fn publish(docker: &Docker, registry: &Client, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let platform = docker.daemon().await.map_err(BuildError::from)?.platform;
    let evaluator = Evaluator::new(".cache/evaluations".into(), Namespace::new("site"), registry.credentials().clone());
    let working = WorkingTree::read(Path::new(".cache/snapshots"), Path::new(".")).await?;
    let image = Image { content: Content::Files { folder: "public".into(), from: None }, platforms: NEVec::new(platform.clone()), .. };
    let capture = working.capture(&image, async |evaluation| evaluator.run(docker, &platform, evaluation).await).await?;
    let builders = [Builder::docker(docker).await?];
    capture.build(&Build { registry, repository, destination: Destination::Registry(&builders), .. }).await
}
```

Runners without a checkout or a builder start the result with `Docker::acquire`. `Capture::fetch` gives them the capture of an image they hold.

## [01]-[CAPTURE]

`WorkingTree::read` takes a Git or Jujutsu checkout, including uncommitted changes, submodule files and the content of Git LFS files, and leaves its index alone. A folder outside version control follows its ignore files. Reading reports each path that is unmerged, holds an LFS pointer or belongs to a submodule with uncommitted work.

`WorkingTree::capture` selects the files a build reads and adds generated files to them. Python, .NET and Rust ask uv, MSBuild and Cargo through an `Evaluator`, which reuses results. The `Capture` holds those files and this definition, which serializes as JSON:

| [INDEX] | [FIELD]      | [CONTENT]                                                        |
| :-----: | :----------- | :--------------------------------------------------------------- |
|  [01]   | `tree`       | Git tree of the selected and generated files                     |
|  [02]   | `dockerfile` | Steps derived from the application and its base images by digest |
|  [03]   | `arguments`  | Values the build embeds                                          |
|  [04]   | `secrets`    | Names of the secrets its steps read                              |
|  [05]   | `labels`     | Labels of the image                                              |
|  [06]   | `cross`      | Whether any builder can produce every platform                   |
|  [07]   | `platforms`  | Target platforms                                                 |

`ImageDefinition::digest` covers every field. Captures with equal inputs share it across checkouts, commits and folders of a repository. Environments that embed different `arguments` have different digests and cannot share an image. `ImageDefinition::published_in` gives the tag of that digest in a repository.

## [02]-[BUILD]

`Builder::docker` uses the BuildKit inside a Docker Engine, local or over SSH. `Builder::connect` takes a stream to a standalone BuildKit. `Build` states what one build varies in: its registry account, repository and destination, `secrets` for package registries, a registry `cache` and an `observer` of BuildKit's status events.

- `Destination::Engine` keeps the image in a Docker Engine
- `Destination::Registry` builds each platform on a builder that runs it, publishes one index with provenance and refers the capture to it

In the registry, the tag names the capture until every platform is built, and the image afterwards. `Capture::fetch` reads either one, so a runner without the checkout can build the platform it runs. Repeating a build finds the platforms the registry holds. A runner without a builder for a platform publishes the others and reports it. The runner that finds every platform writes the index. `Capture::publish` stores a capture before any build.

`Application.secrets` names variables that the build steps read from `Build.secrets`. The image, its definition and its provenance hold the names alone. `Application.images` replaces the pinned builder and runtime images where a project states a toolchain outside the catalog.

`Application.project` scopes writable build output caches along with workspace, build command, arguments and platform. Builds on a daemon share package stores within each toolchain and platform pair.

Use `Builder::solve` to submit a native `SolveRequest` with an LLB definition, frontend, exporter or external cache.
