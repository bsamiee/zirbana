# [APPLICATION_IMAGES]

`zirbana-build` captures, builds and publishes container images through BuildKit. `Content` takes an existing Dockerfile, a project with a supported lockfile, or a directory of static files. The capture digest identifies the inputs across builders and registries.

## [01]-[BUILD_AND_PUBLISH]

```toml
[dependencies]
nonempty-collections = "1.5"
oci-spec = "0.10"
zirbana-build = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-filesystem = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["cache"] }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function builds a Node application for the platform of the local Docker Engine and publishes it. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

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
    let evaluator = Evaluator { cache: Cache::new(home.join(".cache/shop"), checkout.to_owned()), namespace: Namespace::new("shop"), .. };

    let web = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "apps/web".into(), .. }, .. };
    let image = Image { content: Content::Application(web), platforms: NEVec::new(platform.clone()), .. };
    let working = WorkingTree::read(checkout).await.map_err(BuildError::from)?;
    let capture = working.capture(&image, async |evaluation| evaluator.run(&docker, &platform, evaluation, &Default::default()).await).await?;

    let builders = [Builder::docker(&docker).await?];
    capture.build(&Build { registry: &registry, repository, destination: Destination::Registry(&builders), .. }).await
}
```

It returns the reference with its digest, which [zirbana-docker](../docker/README.md) starts. An image that exists is returned without a build.

`WorkingTree::read` takes the files as they are, uncommitted and untracked ones included. An untracked `.env` ends in the capture unless an ignore rule names it. Later edits do not reach the build. Keep the checkout until the capture is built or published, as committed files are read from it.

[Builds](../../../docs/design/builds.md#01-sources) lists the lockfiles, default build commands and image contents of each ecosystem, which are the same here.

`WorkingTree::discover` lists apps with their build source and entry point. Each result names the declaring manifest or Dockerfile. A malformed manifest returns its own error and leaves other candidates available.

`WorkingTree::archive` returns the metadata and tar bytes of the working tree. Keep both for `ArchivedTree::materialize` to restore the same sources on another runner. A missing Git object or unreadable submodule prevents capture of the apps that need that path.

### [01.1]-[DIGEST]

`ImageDefinition::digest` covers captured files, Dockerfile text, context path, stage, `arguments`, secret names, labels and platforms. Generated Dockerfiles include their base image digests and system package arguments. Another commit or checkout with the same inputs has the same digest.

Nothing in a digest describes what comes out: builds that download unpinned packages can differ each time. Each platform is built under the digest of the definition for it alone, as `<digest>-<platform>`, so images with other sets of platforms share it. To build the same inputs again, delete that tag and `<digest>` first.

## [02]-[CHOICES]

- `Image.platforms` lists the platforms of the image. Each needs a builder that offers it
- `Destination::Registry` publishes to `Build.repository`. `Destination::Engines` builds in the Docker Engines you name, without provenance
- `Content::Files` makes an image of static files, which an application can build first
- `Content::Dockerfile` reads the stated file and captures the folder given by `context`, which defaults to the Dockerfile's parent
- `<Dockerfile>.dockerignore` beside the recipe takes precedence over the context root's `.dockerignore`
- Ignore patterns match context paths, including `Image.generated` files, before hashing and publication
- `Dockerfile.target` selects a build stage and `Dockerfile.arguments` supplies its `ARG` values
- `Application.command` and `Application.images` replace the default build command and the pinned base images
- `Application.packages` adds Debian packages to the builder and runtime. A static file server needs its own Debian-based runtime to install packages
- `Ecosystem::Node.include_workspace_root` installs the pnpm root's tools and builds their local packages before the app
- `Application.cache` keeps folders between builds with the same `project`. Their content is not part of the image
- `Build.cache` names a repository in which builders share finished steps

`Capture::publish` stores a capture without building it. Another runner without the checkout passes the digest to `Capture::find`, which returns the image if it exists, or else the capture to build.

## [03]-[WHAT_READERS_SEE]

`Destination::Registry` publishes the source files with their build steps under the tag `<digest>-capture`. Whoever can pull the image can read that source, so keep the repository private for closed code. `Build.cache` holds files with the source too.

State the name of a token in `Application.secrets` or `Dockerfile.secrets` and its value in `Build.secrets`. Generated steps get it as an environment variable. In a Dockerfile, give its ID to `RUN --mount=type=secret`. The capture and BuildKit provenance hold the names alone. A command can add a token to the image by writing it into a file. Build arguments are public to readers of a capture.

Pass the same values to `Evaluator::run` when .NET uses a private project SDK. The evaluator sends the variables over standard input to a temporary container and keeps no cached result for that reading. Python builds with pip use the nearest `pip.conf` at or above the project. Supply private index credentials through a mounted variable such as `PIP_INDEX_URL`.

## [04]-[FAILURES]

Repeat a call that failed or was interrupted. It continues from what exists.

- `BuildError::Command` has the exit code of a build step, its name and the end of its output. Other platforms finish first and are kept
- `BuildError::Solve` is every other failure of BuildKit, such as a base image it could not pull
- `BuildError::Unoffered` names a platform without a builder. The others are published, and a runner that has a builder completes the image
- `BuildError::Unread` ends the reading of a .NET or Rust project whose own tool takes longer than `Evaluator.within`, 10 minutes by default
- `<digest>` is written last, so it never names an incomplete image
- Interrupted builds in an engine can leave an image under `<digest>-` and a random name, which you remove yourself

Builds have no time limit. After the solve ends, status collection stops when the stream closes or stays idle for five seconds. Dropping the build future closes the local session and its outstanding requests. A file read already running on a blocking thread can finish. Nothing is deleted from the registry.

## [05]-[REQUIREMENTS]

- `Builder::docker` needs a Docker Engine with the containerd image store, local or over SSH
- `Builder::connect` takes a stream to a standalone BuildKit, which can publish to a registry alone
- Credentials of `Build.registry` need push and pull rights for the repository. BuildKit uses them too
- .NET and Rust projects are read by their own tools in a container, which the `Evaluator` starts and whose answers it keeps in its `Cache`

`Build.observer` receives the status events of BuildKit. `Builder::solve` submits a `SolveRequest` of your own.
