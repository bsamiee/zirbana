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

Examples need the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). `Capture` holds the files of a Node application with the way to build them:

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::path::Path;

use zirbana_build::{Application, BuildError, Capture, Content, Ecosystem, Evaluator, Image, WorkingTree};
use zirbana_docker::{Docker, Namespace};
use zirbana_filesystem::Cache;

async fn capture(docker: &Docker, home: &Path, checkout: &Path) -> Result<Capture, BuildError> {
    let machine = docker.daemon().await?.platform;
    let evaluator = Evaluator { cache: Cache::new(home.join(".cache/shop"), checkout.to_owned()), namespace: Namespace::new("shop"), .. };
    let web = Application { project: "shop".to_owned(), ecosystem: Ecosystem::Node { folder: "apps/web".into(), .. }, .. };
    let image = Image { content: Content::Application(web), .. };
    WorkingTree::read(checkout, None).await?.capture(&image, async |evaluation| evaluator.run(docker, &machine, evaluation, &BTreeMap::new()).await).await
}
```

One capture serves every platform. Publish it for amd64 and arm64 with a builder for each, here the local Docker Engine and a BuildKit on an arm64 machine:

```rust
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os};
use zirbana_build::{Build, BuildError, Builder, Capture, ClientTlsConfig, Destination};
use zirbana_docker::Docker;
use zirbana_registry::{Client, PinnedImage, platforms};

async fn publish(docker: &Docker, registry: &Client, capture: &Capture, repository: &Reference) -> Result<PinnedImage, BuildError> {
    let platforms = nev![platforms::new(Os::Linux, Arch::Amd64, None), platforms::new(Os::Linux, Arch::ARM64, None)];
    let builders = [Builder::docker(docker).await?, Builder::buildkit("tcp://arm.example.com:1234", Some(ClientTlsConfig::new().with_native_roots())).await?];
    capture.build(Destination::Registry(repository, &platforms), &Build { builders: &builders, registry, .. }).await
}
```

It returns the reference with its digest, which [zirbana-docker](../docker/README.md) starts. An image that exists is returned without a build. Each platform goes to the builder that runs it best: one of that platform, then one that compiles for it, then one that emulates it. `capture.select` answers the same from `builder.offer` alone.

Engines take an image without a registry, each for the platform it runs:

```rust
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use zirbana_build::{Build, BuildError, Builder, Capture, Destination};
use zirbana_docker::Docker;
use zirbana_registry::{Client, PinnedImage};

async fn load(docker: &Docker, registry: &Client, capture: &Capture, name: &Reference) -> Result<PinnedImage, BuildError> {
    let builders = [Builder::docker(docker).await?];
    capture.build(Destination::Engines(name, &nev![docker]), &Build { builders: &builders, registry, .. }).await
}
```

Whichever engine built the image keeps it, and the others import the platform they run. The digest is the same everywhere, also when a BuildKit outside these engines built it. When one of them has the image already, the others get it from there, and nothing is built.

Dockerfiles can name an image by tag, a file of a server or a Git repository, which change without an edit of yours. `Capture::sources` says what they are now, and `Build.sources` builds from exactly these:

```rust
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use zirbana_build::{Build, BuildError, BuildInputs, Capture, Destination};
use zirbana_registry::PinnedImage;

async fn publish_recorded(capture: &Capture, repository: &Reference, platforms: &NEVec<Platform>, build: Build<'_>) -> Result<(BuildInputs, PinnedImage), BuildError> {
    let sources = capture.sources(platforms, &build).await?;
    for (input, pin) in &sources {
        println!("{input} is {pin}");
    }
    let image = capture.build(Destination::Registry(repository, platforms), &Build { sources: Some(&sources), ..build }).await?;
    Ok((BuildInputs { capture: capture.digest(), sources }, image))
}
```

One input is `docker-image://docker.io/library/node:24`, and its `Pin` the digest of that image. Files have a checksum and Git repositories a commit. BuildKit then refuses every other input that is not pinned by a digest. That includes the scanner of a software bill of materials, so state `BUILDKIT_ATTEST_SBOM` with a `generator` by digest. `BuildInputs` are the digest of the capture with its sources. Each published image carries them, and `BuildInputs::recorded` reads them back. They are a Serde value, so a plan can keep them for a build weeks later. Without a builder, the registry answers when each input is an image named in full, where `$NAME` and `${NAME:-default}` can stand for an `ARG` before the first `FROM`. Otherwise `BuildError::Unresolved` names the input that needs one.

`WorkingTree::read` includes uncommitted changes and untracked files allowed by ignore rules. It reads submodules and other repositories inside the folder the same way, each by its own ignore rules and Git settings, whatever commit the outer repository names. An untracked `.env` can enter the capture. Later edits do not reach the build. Keep the checkout until the capture is built or published, as committed files are read from it.

After an edit, pass the last capture to `WorkingTree::read(checkout, Some(&earlier))`. It returns what a first capture would. It reads only files whose size, times or inode changed, and once more those written right before the last capture. New `.gitattributes` rules or Git settings make it read all uncommitted files again. `later.changes(&earlier)` compares `later` with any other capture and returns an `Edit` for each path that was created, modified or removed. A refused path is missing from its capture, so `changes` reports it as removed. Captures made from one another share a temporary folder, which gains the content of each edited file and is deleted with the last of them.

[Builds](../../../docs/design/builds.md#01-sources) lists the lockfiles, default build commands and image contents of each ecosystem, which are the same here.

`WorkingTree::discover(None)` returns app candidates by path with their build source and optional entry point. Automatic discovery skips `node_modules` and `.venv`. Each candidate has its own result, so an unreadable or malformed manifest can fail alongside valid candidates. Selecting a folder favors its Dockerfile. Pass `Some(Path::new("./api/pyproject.toml"))` to select a manifest beside it. For a static site, select a subfolder containing `index.html` or the file itself.

`WorkingTree::archive` returns an `ArchivedTree`, which any Serde format can store. It holds the entire readable tree, including files an app's capture omits, with the tree ID and the paths and reasons of refused reads. On another runner, call `archive.materialize().await` and keep the returned `TempDir` alive while using that checkout. Calling `WorkingTree::read` there restores the recorded failures relative to the folder you read.

`WorkingTree::checkout(projects)` writes what the compilers of these projects read into a temporary folder: the files of each project and those directly in the folders above it, the sources and settings of its language elsewhere, and every link. It returns the tree with the folder. That tree refuses a file that could not be written, such as a name that differs from another one in case alone, on a file system that ignores case. `Watcher` tells when files of a tree were edited. It follows the folders the last capture read, and files Git ignores there stay unnoticed unless you name them in `watch`.

`Application::recipe` returns the `Recipe` of an app for a `Purpose`, a release or development. It has a `Step` each for `dependencies`, which installs third-party packages, for the `installation` of the local Python packages that development and a `command` start from, and for the `build`. `Step.inputs` says what a step reads: `paths` and `texts` that take the place of a file, such as a `package.json` without its `scripts`. A file belongs to the nearest folder around it that `paths` or `omitted` names, and those in `omitted` are left out, such as unrelated workspace members or local NuGet packages. `inputs.select(working.paths())` returns the files and the largest whole folders to capture. `toolchain` has the base images and the release of the package manager.

`FileRole::of(path)` says what a file is to package managers and compilers: a dependency declaration, a compiler setting or a source.

`PackageManager::of(folder)` tells from the lockfile in a folder which package manager installs its Node packages, and `frozen_install()` returns the arguments that install exactly that lockfile. To follow installs on this computer, pass the folders from a project up to the root of its repository. `install_state(&folders)` returns the paths that change when an install ends, and `install_locks(&folders)` those that Bun and Yarn 6 hold locked during one.

`WorkingTree::paths` includes refused entries. When a refused path contains a selected input or falls under one, `WorkingTree::scope` returns `SourceError::Refused` with the affected paths and their `Refusal` reasons. Discovery or evaluation can fail earlier on an unavailable manifest. Dockerfile capture applies ignore rules before reporting unavailable context files. The recipe and its applicable ignore file must remain readable.

### [01.1]-[DEVELOPMENT]

`WorkingTree::develop` splits an app into an image of its toolchain and dependencies and the files of one revision. An edit of a source file changes the files alone.

```rust
use std::collections::BTreeSet;

use oci_spec::image::Platform;
use zirbana_build::{Archives, Build, BuildError, Capture, Destination, Development, Evaluation, Image, LockedRevision, Reaction, WorkingTree};
use zirbana_registry::PinnedImage;

async fn follow(
    (working, image, platform): (&WorkingTree, &Image, &Platform),
    evaluate: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, BuildError>,
    paths: impl AsyncFn(&Capture) -> Result<BTreeSet<String>, BuildError>,
    (destination, build): (Destination<'_>, &Build<'_>),
    archives: &Archives,
) -> Result<(Development, PinnedImage, LockedRevision), BuildError> {
    let development = working.develop(image, platform, Reaction::Restart, evaluate, paths).await?;
    let base = development.image.build(destination, build).await?;
    let locked = development.revision(archives, build).await?;
    Ok((development, base, locked))
}
```

Pass the image and `locked.revision` on as `ContainerSpec::image` and `ContainerSpec::revision` of [zirbana-docker](../docker/README.md), which starts a container with them beside the one that serves. `evaluate` is the closure over an `Evaluator` of the first example, and `Archives` has the folder for the files of all revisions. `paths` runs for a Dockerfile that synchronizes files, and `Evaluator::paths` answers it: BuildKit says which files the steps read, without running one. The `cache` of the evaluator keeps that answer for all checkouts until the text, the arguments, the target or the contexts change. `Evaluator::retain` takes the projects and the names of the Dockerfile apps whose answers you still need.

Files take one of four ways into the container:

| [INDEX] | [APP]                                                                | [WORK_FOR_AN_EDIT]                                        |
| :-----: | :------------------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Sources run as they are, a folder is served or a Dockerfile syncs it | Pack the files, without a builder                         |
|  [02]   | Python with local packages                                           | Pack the files and copy what the installation wrote       |
|  [03]   | Python with a `command` and local packages                           | Run the command on the installation, which stays a layer  |
|  [04]   | Any other build                                                      | Run the build, and take the files it added or the program |

- `development.image` is a capture like any other, and its digest covers no source file
- `development.digest` names image, files and platform together, without building any of them
- `revision` returns at once when the archive of these files exists
- BuildKit starts only for a project with something to run, such as a `build` script. A failed build leaves no archive
- Local Python packages are installed once, into an archive of their own, and again after an edit of a file that their installation reads
- Archives are on the disk in full before they have their name, so a power loss leaves a whole one or none
- `Archives::retain` deletes the `.tar` files of its folder except those of the digests you name, such as the revisions that containers run
- `Archives::hold_image` builds an image while nobody else builds the same one, and keeps it for as long as you hold its lock
- Remove an image from Docker only with the lock of `Archives::release_image`, which has none while another process holds the image
- `development.archives()` names what the next edit can take, the archive of the installation included
- No archive is deleted while a `LockedRevision` of it lives, in this process or another one
- Pass the last tree to `WorkingTree::read`. While manifests and the list of files are the same, the project is not read again
- `Reaction::Reload` is for a process with a reloader of its own, such as `vite` or `dotnet watch`
- `Reaction::Reload` gives that process the sources and leaves the app's own `build` to it
- Builders keep what Cargo and MSBuild compiled for an app, and the next build compiles what an edit reaches
- Crates from a registry or Git are compiled into a layer of their own. With `Build.cache`, a new builder takes them from there
- `Dockerfile.develop` names a stage and the folders or files that go into its container instead of the image
- `sync` places a file once for each folder around it that it names
- What a step names itself stays in the image's context, and so does what a package manager reads to install
- Paths of steps hold for each variable and expression, and with the `ENV` and `ONBUILD` of a base image
- Change the Dockerfile when a base image under the same tag gets another `ONBUILD` that copies files, as the kept answer misses them

### [01.2]-[DIGEST]

`Capture::digest` covers captured files, Dockerfile text, context path, stage, contexts, build arguments, names of secrets and labels. It leaves out platforms, so a registry holds one capture for all of them. Generated Dockerfiles include their base image digests and system package arguments. Another commit or checkout with the same inputs has the same digest. `Capture::context` holds the files the build reads, so `git ls-tree` lists `capture.context().tree()` in `capture.context().repository()`.

`BuildInputs::reference` returns the name of an image in a repository, for the platforms it runs on:

| [INDEX] | [TAG]                                   | [CONTENT]                                                                       |
| :-----: | :-------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | `<digest>-linux-amd64`                  | Image for one platform, or the promoted one that has it                         |
|  [02]   | `<digest of the capture and platforms>` | Image for more than one platform, which joins theirs                            |
|  [03]   | 01 or 02 with the digest of the inputs  | Image that was built from exactly these `Build.sources`                         |
|  [04]   | `<digest of the image>`                 | Image that was built without `Build.sources`, or that `Capture::promote` copied |
|  [05]   | `<digest>-capture`                      | Capture                                                                         |

- Another set of platforms has another name, so nobody moves or narrows the image of somebody else
- Whoever builds these files first takes 01 or 02, and each later build with `Build.sources` takes it over
- All other names stay where they are, so each image keeps one

Without `Build.sources`, builds of one capture can differ, as they take what a tag names at the time. To build the same inputs again, delete the tags of the platforms and of the set first.

## [02]-[CHOICES]

- `Destination::Registry` publishes to a repository for the platforms you list
- `Destination::Engines` leaves the image in the Docker Engines you name
- Plain static files and .NET projects without a `command` or Native AOT compile for a platform on a builder of another one
- Images of both destinations have the provenance of their build
- New layers are packed with zstd, which Docker unpacks since release 23 and containerd since 1.5
- `Image.labels` are labels of the image and annotations of its manifests and its capture, so a cleanup can tell whose they are
- `Content::Files` makes an image that serves a folder of the checkout
- `Application.static_files` names a folder of what the app's build writes, which a file server serves in place of the app
- `Content::Dockerfile` reads the stated file and captures the folder given by `context`, which defaults to the Dockerfile's parent
- `<Dockerfile>.dockerignore` beside the recipe takes precedence over the context root's `.dockerignore`
- Ignore patterns match context paths, including `Image.generated` files, before hashing and publication
- `Dockerfile.target` selects a build stage, and a `Variable::Argument` in `Dockerfile.variables` is the value of an `ARG`
- `Dockerfile.contexts` gives names to what `FROM` and `COPY --from` read, and one capture holds the files of all of them
- `BuildContext::Folder` is a folder of the checkout with a `.dockerignore` of its own, `BuildContext::Image` an image by digest
- `BuildContext::App` is the `Image` of another app, which is built first for the platform that reads it and brings its labels along
- `Application.command` replaces the default command and selects the entire working tree. `Application.images` replaces the pinned base images
- `Application.inputs` names what the build reads besides the app and its local packages. A `command` with `inputs` selects these alone
- `Application.packages` adds Debian packages to the builder and runtime. A static file server needs its own Debian-based runtime to install packages
- `Ecosystem::Node.include_workspace_root` installs the pnpm root's tools and builds their local packages before the app
- `Application.cache` keeps folders between builds with the same `project`. Their content is not part of the image
- `Build.cache` has the references where builders share finished steps, `export` for what a build adds and `imports` for what it can take
- Each platform has its own cache, whose tag the library derives from the one you state

`Capture::publish` stores a capture without building it. Another runner without the checkout passes its digest to `Capture::fetch` and builds what it returns, whose `arguments` say what it is built with. `BuildInputs::built` asks a repository for an image, by its sources first and then by the newest build of the capture, and returns it with what it was built from. `Capture::promote` copies an image with its capture to another repository. There it has the name for all its platforms and for each of them alone, so an environment with fewer platforms finds the image that was tested.

No index names a capture, and one capture belongs to the images of every platform. Before you clean up a repository with [`Client::removal`](../registry/README.md#04-remove), pass the images you need to `Capture::retained`. It returns what has to stay, with the captures and the images for one platform each.

`Capture::files` runs a build for one platform and writes its files as one tar archive into an open file or another writer, in place of an image. `Files::Stage` takes the last stage. `Files::Difference` takes what is new or changed in one stage since another, and leaves out what the later one removed. After a failure, the writer can hold a part of the archive.

Images have the time 0, so equal inputs give equal layers. Your Dockerfile reads that `0` from `ARG SOURCE_DATE_EPOCH`. Files in an archive keep the times of their build, and the argument is empty there.

## [03]-[WHAT_READERS_SEE]

`Destination::Registry` publishes the source files with their build steps under the tag `<digest>-capture`. Whoever can pull the image can read that source, so keep the repository private for closed code. `Build.cache` holds files with the source too.

Name a secret as `Variable::Secret` in the `variables` of an `Application` or a `Dockerfile`, and state the bytes of its value in `Build.secrets`. Generated steps get it as an environment variable, so they refuse a value that is not text with `VariableError::Encoding`. In a Dockerfile, `RUN --mount=type=secret` with its name as the ID mounts a file, which can be binary, such as a keystore. Capture stores the names. The value of a `Variable::Argument` is public to readers of a capture.

For .NET, pass a value for every secret of the `Application` to `Evaluator::run`, even when only the build command uses them. The evaluator sends them over standard input to a temporary container and skips its cache for that reading. MSBuild evaluation receives local `.nupkg` files before the default recipe selects packages by restore source and any configured package source mapping.

uv installs `pylock.toml` and `requirements.txt`. State package indexes in `uv.toml` or `[tool.uv]`, as uv reads nothing that is for pip. A `pip.conf` that names an index and a variable such as `PIP_INDEX_URL` fail with `EcosystemError::PipSetting`. Supply credentials through mounted variables of uv, such as `UV_INDEX_ACME_USERNAME` and `UV_INDEX_ACME_PASSWORD` for the index `acme`.

`Capture::build` masks literal values of declared secrets in BuildKit log output before it reaches `Build.observer` or a step error. This includes values split across messages from the same step and stream. For `NuGetPackageSourceCredentials_<feed>` in the form `Username=<user>;Password=<password>`, masking also covers the username and password separately. Keep credentials out of source files and build outputs. Masking does not cover transformed values or files a command writes.

## [04]-[FAILURES]

Repeat a call that failed or was interrupted. It continues from what exists.

- `BuildError::Independent` holds each failure of a call that works on more than one platform, engine or image
- `BuildError::Unoffered` names a platform without a builder
- `BuildError::Variable` names a secret that is missing or no text. Both come before the first write
- `BuildError::Solve` is a failed build with its `step`, the `line` of the Dockerfile and the `reason` BuildKit gives
- Failed commands have their exit `code` and both ends of their `output`. Other platforms finish first and are kept
- `InvalidInput` is the `kind` of a mistake in the files: a failed command, an unknown instruction or a missing file of a `COPY`
- It also is the `kind` for an input that `Build.sources` does not have
- `StorageFull` is the `kind` for a builder without disk space, memory or open files
- `Other` is the `kind` of every other failure of BuildKit, such as a base image or URL that nobody could read
- `image` is the one whose settings BuildKit could not read
- `BuildError::Registry` is a base image that is missing, private or limited by rate, which its `kind()` tells apart
- `BuildError::Connection` is a lost builder
- `BuildError::Unread` ends the reading of a .NET project that MSBuild does not finish within `Evaluator.within`, 10 minutes by default
- Images get their name last, after the capture, so no name leads to an incomplete image or to one without its files
- Builds in an engine name their image once it is complete, so an interrupted one leaves that image or none

Builds have no time limit. After the solve ends, status collection stops when the stream closes or stays idle for five seconds. Dropping the build future closes the local session and its outstanding requests. A file read already running on a blocking thread can finish. Nothing is deleted from the registry.

## [05]-[REQUIREMENTS]

- `Builder::docker` needs a Docker Engine with the containerd image store, local or over SSH
- `Builder::buildkit` reaches a standalone BuildKit under an address of `buildctl`, such as `unix:///run/buildkit/buildkitd.sock`
- `ClientTlsConfig` of tonic has the authorities you trust in a `tcp://` server and your certificate
- Standalone BuildKit servers connect to registries by themselves
- State a registry or token service with an authority of your own in the `buildkitd.toml` of such a server
- `Builder::connect` takes a function that opens a stream of yours, such as one through `docker exec`
- Each builder opens its connection again when it was lost
- `with_slots` states how many builds run on a builder at a time. Clones of a builder share its slots
- Without it, a Docker Engine runs one for each of its processors, as it has no limit of its own
- BuildKit servers run them all, and `max-parallelism` of a server limits their steps
- Credentials of `Build.registry` need push and pull rights for the repository. BuildKit uses them too
- `Evaluator` runs MSBuild in a temporary container and caches results for evaluations without secrets

`Build.observer` hears each step of a build as `zirbana_docker::progress::Progress`: its start, transfers, printed lines, warnings and end.
