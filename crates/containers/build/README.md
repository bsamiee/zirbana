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
    let working = WorkingTree::read(checkout, None).await.map_err(BuildError::from)?;
    let capture = working.capture(&image, async |evaluation| evaluator.run(&docker, &platform, evaluation, &Default::default()).await).await?;

    let builders = [Builder::docker(&docker).await?];
    capture.build(&Build { registry: &registry, repository, destination: Destination::Registry(&builders), .. }).await
}
```

It returns the reference with its digest, which [zirbana-docker](../docker/README.md) starts. An image that exists is returned without a build.

`WorkingTree::read` includes uncommitted changes and untracked files allowed by ignore rules. An untracked `.env` can enter the capture. Later edits do not reach the build. Keep the checkout until the capture is built or published, as committed files are read from it.

After an edit, pass the last capture to `WorkingTree::read(checkout, Some(&earlier))`. It returns what a first capture would. It reads only files whose size, times or inode changed, and once more those written right before the last capture. New `.gitattributes` rules or Git settings make it read all uncommitted files again. `later.changes(&earlier)` compares `later` with any other capture and returns an `Edit` for each path that was created, modified or removed. A refused path is missing from its capture, so `changes` reports it as removed. Captures made from one another share a temporary folder, which gains the content of each edited file and is deleted with the last of them.

[Builds](../../../docs/design/builds.md#01-sources) lists the lockfiles, default build commands and image contents of each ecosystem, which are the same here.

`WorkingTree::discover(None)` consumes the tree and returns app candidates by path with their build source and optional entry point. Automatic discovery skips `node_modules` and `.venv`. Each candidate has its own result, so an unreadable or malformed manifest can fail alongside valid candidates. Selecting a folder favors its Dockerfile. Pass `Some(Path::new("./api/pyproject.toml"))` to select a manifest beside it. For a static site, select a subfolder containing `index.html` or the file itself.

`WorkingTree::archive` returns an `ArchivedTree` and tar bytes. The tar holds the entire readable tree, including files an app's capture omits. The metadata records the tree ID and the paths and reasons for refused reads. Keep both parts. On another runner, call `archive.materialize(bytes).await` and keep the returned `TempDir` alive while using that checkout. Calling `WorkingTree::read` there restores the recorded failures relative to the folder you read.

`Application::inputs` returns `BuildInputs` for a `Purpose`, a release or development. `dependencies` is what the install of third-party packages reads: `paths` as they are in the tree, and `texts` that take the place of a file, such as a `package.json` without its `scripts`. `sources` lists logical source roots and `build` what the build needs beside them. `installation` has what decides whether local Python packages are installed again. Use `inputs.source_paths(working.paths())` to see which files and directories the default recipe selects from the roots. It can split a root to omit unrelated workspace members or local NuGet packages. `toolchain` has the base images and the release of the package manager.

`WorkingTree::paths` includes refused entries. When a refused path contains a selected input or falls under one, `WorkingTree::scope` returns `SourceError::Refused` with the affected paths and their `Refusal` reasons. Discovery or evaluation can fail earlier on an unavailable manifest. Dockerfile capture applies ignore rules before reporting unavailable context files. The recipe and its applicable ignore file must remain readable.

### [01.1]-[DEVELOPMENT]

`WorkingTree::develop` splits an app into an image of its toolchain and dependencies and the files of one revision. An edit of a source file changes the files alone.

```rust
use std::path::Path;

use nonempty_collections::NEVec;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Build, BuildError, Development, Image, Reaction, WorkingTree};
use zirbana_docker::containers::Revision;
use zirbana_registry::PinnedImage;

async fn follow(working: &WorkingTree, image: &Image, earlier: Option<&Development>, archives: &Path, build: &Build<'_>) -> Result<(Development, PinnedImage, Revision), NEVec<BuildError>> {
    let development = working.develop(image, Reaction::Restart, earlier, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await?;
    let base = development.image().build(build).await?;
    let revision = development.revision(archives, build).await?;
    Ok((development, base, revision))
}
```

Pass both on as `ContainerSpec::image` and `ContainerSpec::revision` of [zirbana-docker](../docker/README.md), which starts a container with them beside the one that serves. For .NET and Rust, use an `Evaluator` in place of the closure, as in the example above.

- `development.image()` is a capture like any other, and its digest covers no source file. `development.digest()` names image and files together, without building either
- `revision` leaves `<archives>/<digest>.tar` and returns at once when it is there. It starts BuildKit only for a project with something to run, such as a `build` script. `BuildError::Command` is a failed build, which leaves no archive
- Local Python packages are installed once, into an archive of their own. `development.archives()` names it after the one of the revision
- Pass the last `Development` of the app as `earlier`. While manifests and the list of files are the same, the project is not read again
- `Reaction::Reload` is for a process with a reloader of its own, such as `vite` or `dotnet watch`. It gets the sources and leaves the app's own `build` to that process
- The builder keeps what Cargo and MSBuild compiled for an app, and the next build compiles what an edit reaches
- `Dockerfile.develop` names a stage and the folders or files that go into its container instead of the image. What a step names itself stays in the image's context, and so does what a package manager reads to install
- You own the folder of the archives and remove those that no container needs

### [01.2]-[DIGEST]

`ImageDefinition::digest` covers captured files, Dockerfile text, context path, stage, `arguments`, secret names, labels and platforms. Generated Dockerfiles include their base image digests and system package arguments. Another commit or checkout with the same inputs has the same digest.

Nothing in a digest describes what comes out: builds that download unpinned packages can differ each time. Each platform is built under the digest of the definition for it alone, as `<digest>-<platform>`, so images with other sets of platforms share it. To build the same inputs again, delete that tag and `<digest>` first.

## [02]-[CHOICES]

- `Image.platforms` lists target platforms. Plain static files and .NET builds without Native AOT can use a builder on another platform
- `Destination::Registry` publishes to `Build.repository`. `Destination::Engines` builds in the Docker Engines you name, without provenance
- `Content::Files` makes an image of static files, which an application can build first
- `Content::Dockerfile` reads the stated file and captures the folder given by `context`, which defaults to the Dockerfile's parent
- `<Dockerfile>.dockerignore` beside the recipe takes precedence over the context root's `.dockerignore`
- Ignore patterns match context paths, including `Image.generated` files, before hashing and publication
- `Dockerfile.target` selects a build stage and `Dockerfile.arguments` supplies its `ARG` values
- `Application.command` replaces the default command and selects the entire working tree. `Application.images` replaces the pinned base images
- `Application.packages` adds Debian packages to the builder and runtime. A static file server needs its own Debian-based runtime to install packages
- `Ecosystem::Node.include_workspace_root` installs the pnpm root's tools and builds their local packages before the app
- `Application.cache` keeps folders between builds with the same `project`. Their content is not part of the image
- `Build.cache` names a repository in which builders share finished steps

`Capture::publish` stores a capture without building it. Another runner without the checkout passes the digest to `Capture::find`, which returns the image if it exists, or else the capture to build.

`Capture::files` runs a build and writes its files into one tar archive in place of an image. `Files::Stage` takes the last stage. `Files::Difference` takes what is new or changed in one stage since another, and leaves out what the later one removed. The archive appears under its path once it is complete.

Images have the time 0, so equal inputs give equal layers. Your Dockerfile reads that `0` from `ARG SOURCE_DATE_EPOCH`. Files in an archive keep the times of their build, and the argument is empty there.

## [03]-[WHAT_READERS_SEE]

`Destination::Registry` publishes the source files with their build steps under the tag `<digest>-capture`. Whoever can pull the image can read that source, so keep the repository private for closed code. `Build.cache` holds files with the source too.

State the name of a secret in `Application.secrets` or `Dockerfile.secrets` and the bytes of its value in `Build.secrets`. Generated steps get it as an environment variable, so they refuse a value that is not text with `BuildError::SecretEncoding`. In a Dockerfile, `RUN --mount=type=secret` with its name as the ID mounts a file, which can be binary, such as a keystore. Capture stores the names. Build arguments are public to readers of a capture. Reusing a secret name in `arguments` fails capture with `EcosystemError::PublicSecret`.

For .NET, pass values for every name in `Application.secrets` to `Evaluator::run`, even when only the build command uses them. The evaluator sends them over standard input to a temporary container and skips its cache for that reading. MSBuild evaluation receives local `.nupkg` files before the default recipe selects packages by restore source and any configured package source mapping.

Python builds with pip use the nearest `pip.conf` at or above the project. Supply private index credentials through a mounted variable such as `PIP_INDEX_URL`.

`Capture::build` masks literal values of declared secrets in BuildKit log output before it reaches `Build.observer` or a step error. This includes values split across messages from the same step and stream. For `NuGetPackageSourceCredentials_<feed>` in the form `Username=<user>;Password=<password>`, masking also covers the username and password separately. Keep credentials out of source files and build outputs. Masking does not cover transformed values or files a command writes.

## [04]-[FAILURES]

Repeat a call that failed or was interrupted. It continues from what exists.

- `BuildError::Command` has the exit code of a build step, its name and the end of its output. Other platforms finish first and are kept
- `BuildError::Solve` is every other failure of BuildKit, such as a base image it could not pull
- `BuildError::Unoffered` names a platform without a builder. The others are published, and a runner that has a builder completes the image
- `BuildError::Unread` ends the reading of a .NET or Rust project whose own tool takes longer than `Evaluator.within`, 10 minutes by default
- `<digest>` is written last, so it never names an incomplete image
- A build in an engine names its image once it is complete, so an interrupted one leaves that image or none

Builds have no time limit. After the solve ends, status collection stops when the stream closes or stays idle for five seconds. Dropping the build future closes the local session and its outstanding requests. A file read already running on a blocking thread can finish. Nothing is deleted from the registry.

## [05]-[REQUIREMENTS]

- `Builder::docker` needs a Docker Engine with the containerd image store, local or over SSH
- `Builder::connect` takes a stream to a standalone BuildKit, which can publish to a registry alone
- Credentials of `Build.registry` need push and pull rights for the repository. BuildKit uses them too
- `Evaluator` runs MSBuild or Cargo in a temporary container and caches results for evaluations without secrets

`Build.observer` hears each step of a build as `zirbana_docker::progress::Progress`: its start, transfers, printed lines, warnings and end. `Builder::solve` submits a `SolveRequest` of your own and reports the same way.
