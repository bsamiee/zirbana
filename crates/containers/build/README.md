# [APPLICATION_IMAGES]

`zirbana-build` builds images of Node, Python, Rust and .NET applications and of static files from a working tree. It reads what an application needs from its lock files, runs the build on BuildKit and publishes one index for every platform.

```rust,no_run
use std::path::Path;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Build, BuildError, Builder, Content, Destination, Image, WorkingTree};
use zirbana_docker::{Docker, Namespace};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage};

async fn publish(docker: &Docker, registry: &Client, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let platform = docker.daemon().await.map_err(BuildError::from)?.platform;
    let evaluator = Evaluator { cache: Cache::new(".cache/evaluations".into(), ".".into()), namespace: Namespace::new("site") };
    let working = WorkingTree::read(Path::new(".")).await.map_err(BuildError::from)?;
    let image = Image { content: Content::Files { folder: "public".into(), from: None }, platforms: NEVec::new(platform.clone()), .. };
    let capture = working.capture(&image, async |evaluation| evaluator.run(docker, &platform, evaluation).await).await?;
    let builders = [Builder::docker(docker).await?];
    capture.build(&Build { registry, repository, destination: Destination::Registry(&builders), .. }).await
}
```

Runners without a checkout or a builder start the result with `Docker::acquire`. Give them `definition().digest()`, and `Capture::find` returns what the repository holds for it: the image, or the capture to build.

## [01]-[CAPTURE]

`WorkingTree::read` takes a Git or Jujutsu checkout, including uncommitted changes, submodule files and the content of Git LFS files, and leaves its index alone. A folder outside version control follows its ignore files. Reading reports each path that is unmerged, holds an LFS pointer or lies in a nested repository with uncommitted work.

`WorkingTree::capture` selects the files a build reads and adds generated files to them. .NET and Rust ask MSBuild and Cargo through an `Evaluator`, which reuses results. Its cache keeps the latest result of each question for as long as the checkout exists, and `Cache::prune` removes the others. The `Capture` holds those files and this definition, which serializes as JSON:

| [INDEX] | [FIELD]      | [CONTENT]                                                        |
| :-----: | :----------- | :--------------------------------------------------------------- |
|  [01]   | `tree`       | Git tree of the selected and generated files                     |
|  [02]   | `dockerfile` | Steps derived from the application and its base images by digest |
|  [03]   | `arguments`  | Values the build embeds                                          |
|  [04]   | `secrets`    | Names of the secrets its steps read                              |
|  [05]   | `labels`     | Labels of the image                                              |
|  [06]   | `cross`      | Whether any builder can produce every platform                   |
|  [07]   | `platforms`  | Target platforms                                                 |

`ImageDefinition::digest` covers every field. Captures with equal inputs share it across checkouts, commits and folders of a repository. Environments that embed different `arguments` have different digests and cannot share an image. `ImageDefinition::published_in` gives the tag of that digest in a repository, and `Capture::on` the same capture for other platforms.

## [02]-[BUILD]

`Builder::docker` uses the BuildKit inside a Docker Engine, local or over SSH. After an edit it receives the changed files alone. `Builder::connect` takes a stream to a standalone BuildKit. `Build` states what one build varies in: its registry account, repository and destination, `secrets` for package registries, a registry `cache` and an `observer` of BuildKit's status events.

- `Destination::Engines` leaves the image in every engine it names. An engine that holds it supplies the others. Otherwise each platform is built on the first engine that runs it, and all are joined
- `Destination::Registry` builds each platform on the builder that lists it first, publishes one index with provenance and refers the capture to it

Both destinations return an image that exists without building it. In a repository, the digest of the capture tags the index, and `<digest>-capture` and `<digest>-<platform>` tag its parts. `Capture::publish` stores a capture before any build. Repeating a build finds the parts the registry holds, and a runner without the checkout continues from the capture. Runners that build one capture together end with the same image, through [`Client::claim`](../registry/README.md#02-write). A runner without a builder for a platform publishes the others and reports it. The runner that finds every platform writes the index. `Capture::fetch` returns the capture an image was built from, or nothing where the registry holds none.

`Application.secrets` names variables that the build steps read from `Build.secrets`. The image, its definition and its provenance hold the names alone. `Application.images` replaces the pinned builder and runtime images where a project states a toolchain outside the catalog.

`Application.project` scopes writable build output caches along with workspace, build command, arguments and platform, and is part of the digest where an application has one. Give it the name of the source, as an image built under another name is another image. Builds on a daemon share package stores within each toolchain and target platform.

Use `Builder::solve` to submit a native `SolveRequest` with an LLB definition, frontend, exporter or external cache.
