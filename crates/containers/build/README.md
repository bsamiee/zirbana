# [APPLICATION_IMAGES]

`zirbana-build` builds container images of Node, Python, Rust and .NET applications and of static files, without a Dockerfile. It takes the files of a working tree, derives the build steps from lockfile and manifests, runs them on BuildKit and names the result by its inputs, so that nobody builds the same thing twice.

This example builds a Node application for the platform of the local Docker Engine and publishes it:

```rust
#![feature(default_field_values)]

use std::path::Path;

use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Application, Build, BuildError, Builder, Content, Destination, Ecosystem, Image, WorkingTree};
use zirbana_docker::{Docker, Host, Namespace};
use zirbana_filesystem::Cache;
use zirbana_registry::{AuthConfig, Client, PinnedImage};

async fn publish(home: &Path, checkout: &Path, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock"))).map_err(BuildError::from)?;
    let platform = docker.daemon().await.map_err(BuildError::from)?.platform;
    let registry = Client::new(AuthConfig::user(home));
    let evaluator = Evaluator { cache: Cache::new(home.join(".cache/shop"), checkout.to_owned()), namespace: Namespace::new("shop") };

    let web = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "apps/web".into() }, .. };
    let image = Image { content: Content::Application(web), platforms: NEVec::new(platform.clone()), .. };
    let working = WorkingTree::read(checkout).await.map_err(BuildError::from)?;
    let capture = working.capture(&image, async |evaluation| evaluator.run(&docker, &platform, evaluation).await).await?;

    let builders = [Builder::docker(&docker).await?];
    capture.build(&Build { registry: &registry, repository, destination: Destination::Registry(&builders), .. }).await
}
```

It returns the reference with its digest, which [zirbana-docker](../docker/README.md) starts. [Builds](../../../docs/design/builds.md#01-sources) lists the lockfiles, default build commands and image contents of each ecosystem, which are the same here. `Application.images` replaces the pinned base images where a project needs another version.

## [01]-[CAPTURE]

`WorkingTree::read` takes the files as they are at that moment, uncommitted and untracked ones included, and leaves files and index alone. It reads Git, Jujutsu through the `jj` program, and folders outside version control. Later edits do not reach the build. Committed content is read from the object store of the checkout, so keep the checkout until the capture is built or published.

`WorkingTree::capture` selects what the application needs. It refuses unmerged files, Git LFS pointers, submodules without a checkout and nested repositories with uncommitted work, if they are among the files it selects.

.NET and Rust projects are read by MSBuild and Cargo in a container that the `Evaluator` starts. It has no network, except for .NET. Answers are kept in the `Cache` until the files they depend on change. `Cache::prune` removes outdated ones and those of checkouts that no longer exist.

### [01.1]-[DIGEST]

`ImageDefinition::digest` names a build. Captures share it, in any checkout and at any commit, when these are equal:
- Paths, content and executable bit of the selected and generated files
- Build command, values of `arguments`, names of `secrets`, and labels
- Platforms, in any order
- Base images and build steps, which change with releases of this package
- `Application.project` of a Rust application or one with `cache`, as it scopes the folders these keep between builds

Give all environments of a product one `project`, so that they share these folders and the image. Another product on the same BuildKit needs another value. For other applications, `project` changes nothing.

Digests name what goes in, and not what comes out: a build that downloads unpinned packages can give another image each time. An image that exists is returned without a build. To build the same capture again, delete the tags `<digest>` and `<digest>-<platform>` first.

## [02]-[BUILD]

| [INDEX] | [DESTINATION]           | [RESULT]                                                                                  |
| :-----: | :---------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | `Destination::Registry` | One index for all platforms in `Build.repository`, with provenance and its capture        |
|  [02]   | `Destination::Engines`  | Image in each named Docker Engine, without provenance. The repository only gives its name |

Each platform needs a builder that offers it. Only static files without a build and .NET without native compilation come from any builder. Among builders that offer a platform, the one that lists it earliest is used, which prefers a native builder over an emulating one. `Destination::Engines` builds on the engines themselves and copies the image to those that lack it.

`Destination::Registry` publishes the tags `<digest>` for the index, `<digest>-<platform>` for its parts and `<digest>-capture` for the source files with their build steps. Whoever can pull the image can read that source.

### [02.1]-[FAILURE_AND_REPETITION]

No build is retried or ends by a time limit. Repeat the call, which continues from what exists:
- Failed step -> `BuildError::Solve` names it with the last 64 KiB of its output. Builds of other platforms finish first and are kept
- Interrupted publication -> Finished platforms are taken from their tags. `<digest>` is written last, so it never names an incomplete image
- Interrupted build in engines -> The next build takes finished steps from the build cache. An image under `<digest>-` and a random name can stay until you remove it
- No builder for a platform -> The others are published and `BuildError::Unoffered` names it. A runner that has one completes the index
- Runners that build one capture together -> They agree on an image for each platform, as far as [`Client::claim`](../registry/README.md#02-write) can promise. If `<digest>` names an index by then, they return that one

### [02.2]-[OTHER_RUNNERS]

`Capture::publish` stores a capture before any build. A runner without the checkout gives the digest to `Capture::find`, which returns the image if it exists, or else the capture to build. `Capture::fetch` returns the capture an image was built from, or `None` for an image without one.

### [02.3]-[SECRETS_AND_CACHES]

For a token that build steps need, state its name in `Application.secrets` and its value in `Build.secrets`. Each step gets it as an environment variable. Image and capture hold the name alone, unless a command of yours writes the value into a file. A missing value is refused before the build as `BuildError::Secret`. Values of `Application.arguments` are public, as the capture shows them. `VariableName` refuses `BUILDPLATFORM`, `TARGETARCH` and `TARGETPLATFORM`, which BuildKit sets and the steps read.

`Application.cache` keeps folders between builds on one BuildKit, with one build at a time writing to them. Their content is not part of the image. `Build.cache` names a repository that shares finished steps between builders. It holds intermediate files with the source, and a failure to write it fails no build.

## [03]-[REQUIREMENTS]

- `Builder::docker` needs a Docker Engine with the containerd image store, local or over SSH
- `Builder::connect` takes any stream to a standalone BuildKit, which can publish to a registry alone
- BuildKit pulls base images and pushes results itself, with the credentials of `Build.registry`. These need push and pull rights for the repository
- Crates that leave out fields with `..`, as the example does, enable the unstable feature `default_field_values`

`Build.observer` receives the status events of BuildKit. `Builder::solve` submits a `SolveRequest` of your own, with an LLB definition, frontend, exporter or cache.
