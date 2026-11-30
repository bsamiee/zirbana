# [BUILDS]

How an app's source becomes an image: its base, the build input, an app's paths, the typed build plan written as LLB, the solve, the rebuild rule, how an image reaches a machine, and an app's tests in CI.

## [01]-[BASES]

Every app's source is its project folder on a named base, never a build output. The engine builds that folder into an image inside a container, from a typed build plan per base written as LLB, and no consumer writes a build file, an ignore file for builds, or a Dockerfile.

Source values:

| [INDEX] | [SOURCE]                | [NAMES]                            | [WORKSPACE_ROOT]         | [DEFAULT_BUILD]                       |
| :-----: | :---------------------- | :--------------------------------- | :----------------------- | :------------------------------------ |
|  [01]   | `node(folder)`          | Package folder of a pnpm workspace | Nearest `pnpm-lock.yaml` | `pnpm --filter ./<app> run build`     |
|  [02]   | `python(folder)`        | Project folder of a uv workspace   | Nearest `uv.lock`        | None                                  |
|  [03]   | `dotnet(project)`       | .NET project file                  | Nearest `global.json`    | `dotnet publish --self-contained`     |
|  [04]   | `rust(folder, { bin })` | Crate folder and its binary        | Nearest `Cargo.lock`     | `cargo build --release --locked`      |
|  [05]   | `files(folder)`         | Folder that needs no build         | None                     | None, copied onto the file server     |
|  [06]   | `files(folder, base)`   | Output folder of a base's build    | That base's              | That base's, its output folder served |
|  [07]   | `image(reference)`      | Image pinned by a `sha256:` digest | None                     | None, built by a consumer's own means |

How each base installs, packages, and runs, by its package manager's published recipe:

| [INDEX] | [BASE]   | [INSTALL]                                                | [PACKAGE]                                 | [RUN_IMAGE]         |
| :-----: | :------- | :------------------------------------------------------- | :---------------------------------------- | :------------------ |
|  [01]   | `node`   | `pnpm fetch`, `pnpm install --offline --frozen-lockfile` | `pnpm --filter ./<app> --prod deploy`     | Node slim, as built |
|  [02]   | `python` | `uv sync --frozen --no-install-local`                    | `uv sync --locked --no-editable --no-dev` | Debian slim         |
|  [03]   | `dotnet` | `dotnet restore -a $TARGETARCH`                          | Self-contained publish output             | .NET `runtime-deps` |
|  [04]   | `rust`   | None, Cargo fetches in its build                         | Cargo's binary in `/usr/local/bin`        | Debian slim         |

- Node apps at their workspace root package by `pnpm prune --prod` in place of `pnpm deploy`
- Python images take uv's managed Python and the app's virtual environment from the build stage, its `bin` first on `PATH`
- Virtual project, one no `[build-system]` builds, joins its closure's sources, since uv installs none of its source
- Its folder is copied whole to `/app`, its run image's working folder, and each of its processes states its `entry`
- .NET restores and publishes on the building daemon's platform for the target's architecture, since its output is portable

Toolchains come from each ecosystem's own files, else the newest image a base pins:

| [INDEX] | [BASE]   | [READ_FROM]                                         | [REFUSED_WHERE]                                |
| :-----: | :------- | :-------------------------------------------------- | :--------------------------------------------- |
|  [01]   | `node`   | Root's pnpm pin and lockfile, manifests' `engines`  | No pinned Node meets the range, or no pnpm pin |
|  [02]   | `python` | `.python-version` and `requires-python`, through uv | No managed Python uv finds satisfies them      |
|  [03]   | `dotnet` | SDK `version` and `rollForward` of `global.json`    | No pinned SDK satisfies the version and roll   |
|  [04]   | `rust`   | `rust-toolchain.toml`, through rustup in the image  | No such toolchain is installed by rustup       |

- Node takes the newest pinned image `engines.node` allows
- Build stage unpacks pnpm's release tarball for its platform, of the release pnpm itself switches to for the workspace
- No pnpm of the product's own stands in
- Node 26 images hold no Corepack, and `npm install --global pnpm` once crashed with exit 139 in `node:26.13.1-slim`
- That pin is the workspace root's `devEngines.packageManager`, its `pnpm` entry where it lists more than one, else `packageManager`
- Where both are stated `devEngines.packageManager` governs and `packageManager` is not read, as pnpm reads them
- Entry pnpm ignores, by `onFail: 'ignore'` or by its place in a list, is no pin
- Exact version is installed as written, with corepack's `+<algorithm>.<hash>` build dropped
- Range takes the version the lockfile's first document records under `packageManagerDependencies`, where it satisfies the range
- Range no recorded version satisfies is refused, since pnpm then records the running pnpm or the range's newest past `minimumReleaseAge`, by computer and day
- Root pinning no pnpm version, or a package manager other than pnpm, is refused at that field
- Member's manifest names no pnpm, since pnpm reads the workspace root's alone
- Base images are typed constants of each base's module, pinned by digest as catalog members are
- `files` serves through a pinned `static-web-server` image, at `/public`

What the product knows of a build:
- Product knows bases and nothing else of a consumer's build: it detects no workspace tool, reads no file of one, and asks none for its inputs
- No build tool, tool manager, or orchestrator of a consumer is assumed, and each base knows its own ecosystem's package manager
- Nothing is built on the deploying computer's own toolchain
- Node or Python installs made on a Mac hold Mac-only native code and are wrong in a Linux image, since a virtual environment is platform specific
- Which files reach an image is each base's packaging rule: `pnpm deploy` takes a package's `files`, else its ignore files
- Project is installed by uv as its build backend packages it, `dotnet publish` takes its items, and a Rust image takes the binary
- No install setting exists: an install comes from the lockfile
- `image(reference)` is the one escape, and no Dockerfile field exists
- Build caches are cache mounts inside Docker, never a host's caches

Settings of a source value are plain configuration a project states:
- `build` is an argument list run at the workspace root in place of the base's own build, and the engine runs it and never reads it
- `build` runs after the install for Node and Python, after the restore for .NET, and after manifests and source are copied for Rust
- Rust's build keeps cache mounts for Cargo's registry, its Git checkouts, and `target`
- `cache` lists folders kept between builds as cache mounts of that step, for whatever a project's own build writes there
- `env` maps each variable a build reads to a setting value of its app, since a bundler bakes such values into its output
- `app` builder prints, in place of that value, the `settings` key whose value is the same object (`===`, `is`, `ReferenceEquals`)
- Values under no key or under more than one key are printed as passed, and the document refuses them at their path
- Secrets are refused in a build's `env`, by name: what a bundler bakes in is public
- Each `env` variable joins the environment of the build step alone, its setting's value in that environment
- `env` names meet the variable name rule, an ASCII letter or `_` then ASCII letters, digits, and `_`, the names a shell reads
- `SOURCE_DATE_EPOCH`, which the engine sets, is refused as an `env` name as `Duplicate` by the backend and the setting
- That refusal reads the base of `files(folder, base)` too, so a definition never replaces a build's release epoch
- `folder`, `project`, `bin`, `build`, and `cache` refuse a NUL at decode, since each reaches an argument of a build step, which the kernel ends at a NUL
- `folder`, `project`, and `cache` refuse an absolute path and a `..` component at decode, so no build reads a path outside the repository

Routes refused as the main way to build:

| [INDEX] | [ROUTE]                           | [PEERS]                         | [REFUSED_BECAUSE]                                           |
| :-----: | :-------------------------------- | :------------------------------ | :---------------------------------------------------------- |
|  [01]   | Detection by an outside builder   | Railpack                        | Outside project's detection and images, one root per run    |
|  [02]   | Buildpacks                        | Cloud Native Buildpacks, Paketo | Second toolchain, and Paketo's Node buildpack lists no pnpm |
|  [03]   | Dockerfile a consumer owns        | Kamal, SST, Fly.io              | Build file a consumer writes and keeps                      |
|  [04]   | Host build with layer assembly    | .NET SDK, ko, Jib, Encore       | Sound only where output is portable                         |
|  [05]   | Host install patched per package  | SST, Alchemy                    | Hand-kept list of native packages                           |
|  [06]   | Dockerfile text the engine writes | None                            | Text a frontend parses again, where a plan is a typed value |

## [02]-[INPUT]

Every build's input is the working tree as Git would commit it: tracked files as they sit on disk, and untracked files that no ignore rule matches. A person builds what they see, an ignored file enters no build, and a laptop and CI agree by construction:
- Nothing is refused for being uncommitted or for its size, and nothing is left out in silence
- `plan` and `apply` state the revision and each uncommitted and untracked file that enters a build, with its size
- That statement reads `HEAD <rev> and 3 changed files`, each file listed

Before a build the engine writes that input as one Git tree object, the snapshot, touching no index, branch, or stash of a user:
- `gix` writes it in process: status, the filter pipeline that cleans a disk file into a blob, and the tree editor, and no `git` program runs
- `git2` is not used, since it runs no external filter and stores a large-file-storage path wrongly
- `ignore` crate is not used for a Git repository, since it drops tracked files that an ignore pattern matches
- Snapshot is `HEAD`'s tree with every change between it and the index whatever the pathspecs, then each index-to-disk change inside them
- That tree equals the one `git add -A -- <pathspec>` writes from a copied index
- Without `core.fileMode` the executable bit follows the index entry, off for a new file, since gix's filter pipeline reads it from the disk
- Without `core.symlinks` a regular file keeps a tracked link's mode, since gix's filter pipeline reads the mode from the disk
- Submodules inside the paths enter as the tree of their checkout, uncommitted work included, written by the same pipeline in place of their gitlink
- Their blobs are written into the snapshot's repository, so a builder fetches no submodule remote and a submodule asks no credential
- Large-file storage paths inside the paths enter as their content on disk, a plain blob past the `lfs` filter, so no builder checks out a pointer
- Unmerged paths outside the pathspecs are refused, since Git writes no tree of an index holding one
- Tree id names the input and is content-addressed, a Merkle hash over sorted names, modes, and normalized blobs holding no time, owner, or read order
- In a clean CI checkout that id equals the tree of `HEAD`, shallow or not, where no submodule or large-file path lies inside the paths
- Generated workflows check out with `lfs: true` and `submodules: recursive`, so CI's disk holds what a laptop's does
- Line-ending and clean-filter conversion can change the bytes on disk under one tree id, and a clean filter set on one computer alone changes the id
- Definition folder below a repository's root is snapshotted in that repository, as a monorepo holds its definition
- Its paths are taken under its prefix by `:(top)` pathspecs, so the folder a command runs from changes no snapshot
- In a Jujutsu workspace the snapshot is the tree of its working-copy commit, which keeps that user's own tracking settings
- Nearest folder above the definition holding `.jj` is its Jujutsu workspace, read by `jj log` of `@` and `jj git root`
- Git pathspecs limit the snapshot to the paths builds need: one status pass over root files and workspace manifests, then one over each app's paths
- Files outside every app's paths are never read, hashed, or stored
- Folders that are no Git repository are walked under their ignore files into a repository the engine keeps, and their image holds no revision
- That repository is `snapshots/<digest>` of the engine folder, keyed by the folder's path, its `core.worktree` naming the folder
- Repository with no work tree, or one whose work tree holds no definition folder, is walked the same way, since Git commits nothing of it

Refused inside an app's paths, by name: paths a Jujutsu working-copy commit holds as a conflict, which jj stores as folders a builder would check out as files, since no content of them is the one a person sees. Every refusal of one snapshot is reported together, and a refused snapshot writes no ref and no commit.

Ref and commit of a snapshot:
- Engine writes the ref `refs/zirbana/snapshots/<tree>`, which for a clean tree points at `HEAD`
- For a tree with uncommitted work the ref points at a snapshot commit `zirbana snapshot`, parent `HEAD`, this computer's Git author and time
- Snapshot commits already under that ref with parent `HEAD` are kept, so one tree takes one commit
- `git show` of that ref gives back exactly what was built

Inputs refused:

| [INDEX] | [INPUT]                               | [PEERS]                | [REFUSED_BECAUSE]                                                      |
| :-----: | :------------------------------------ | :--------------------- | :--------------------------------------------------------------------- |
|  [01]   | Tree of `HEAD` alone                  | Kamal                  | It drops the edit a person sees, which its users report as a bug       |
|  [02]   | Tracked files alone                   | Nix                    | New files seem not to exist                                            |
|  [03]   | Refusing a tree with uncommitted work | GoReleaser, werf, pnpm | Pipelines that write files trip it, and werf adds `--dev` to escape it |
|  [04]   | `-dirty` suffix on a revision         | Skaffold, buildx       | Every such state looks alike                                           |
|  [05]   | Hash of an archive                    | None                   | It changes with a file's time, owner, and order                        |
|  [06]   | `git stash create`                    | None                   | Its tree leaves out untracked files                                    |

## [03]-[PATHS]

Paths of an app are every manifest of its workspace, its ecosystem's root files, and the source of the app and of each workspace package it depends on, its closure. A consumer keeps no list of them:
- Every manifest is among them, since a workspace is valid only with each member's manifest present, and uv checks no lockfile without them
- Root files are the lockfile, the workspace file, toolchain files, and shared configuration, per base below
- Where an app states `build`, the engine cannot know what that command reads, so its paths are the workspace

Root files and closures per base:

| [INDEX] | [BASE]   | [ROOT_FILES]                                                                 | [CLOSURE_FROM]                              |
| :-----: | :------- | :--------------------------------------------------------------------------- | :------------------------------------------ |
|  [01]   | `node`   | `package.json`, `pnpm-lock.yaml`, `pnpm-workspace.yaml`, `.npmrc`, `patches` | `link:` and `file:` entries of the lockfile |
|  [02]   | `python` | `pyproject.toml`, `uv.lock`, `.python-version`, `uv.toml`                    | `uv export --only-emit-local`               |
|  [03]   | `dotnet` | `global.json`, NuGet configuration, `Directory.Build.rsp`, imported MSBuild  | Restore graph of `dotnet msbuild`           |
|  [04]   | `rust`   | `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/config.toml`      | Path dependencies, members of `Cargo.lock`  |

- Node's root files include `.pnpmfile.cjs`, `.pnpmfile.mjs`, `tsconfig.json`, and `tsconfig.base.json`
- Rust's root files include `rust-toolchain` and `.cargo/config`, read in the workspace root and every folder above it, as Cargo and rustup read them
- Python's version comes from the nearest `.python-version` or `.python-versions` from the app up to its root, as uv reads it
- .NET's root files are those of each project folder of the closure and every folder above it, and each MSBuild file a project imports
- Closures of pnpm and Cargo are read from the snapshot's manifests and lockfile, where they are stated literally, and no program runs
- `link:` entry names a folder relative to its importer under `importers`, and relative to the workspace root under `snapshots`
- Any other entry is looked up by key in `packages`, its `(peer@version)` suffix dropped, and its `resolution` decides it
- `directory` resolution is a folder relative to the workspace root, and its own entries under `snapshots` are followed
- `tarball` resolution under `file:` is a file relative to the workspace root
- Injected workspace package is such a folder, written `file:<path>`, or `<name>@file:<path>` where an alias renames it
- Injected packages are recorded as `link:` where pnpm dedupes the copy, and the closure follows either form
- Closures of uv and .NET are exact only as their own tool evaluates them, so the engine runs that tool in a container of that base's build image
- `uv workspace list --paths` runs for every member, virtual ones among them, then `uv export --package <app> --only-emit-local`
- .NET runs `dotnet msbuild` with `-target:GenerateRestoreGraphFile` for project references, then `-preprocess` for imported files
- That container holds the snapshot's manifests and root files alone, its reading kept under a hash of its image, command, and files' bytes
- Reading is kept at `readings/<key>` of the engine folder, and a held one is served with no container
- Evaluation runs as a helper container labelled `zirbana.project=helper` with `zirbana.time` of 10 minutes, its upload, run, and wait bounded by them
- Its files go under `repo/` of a tar uploaded at `/`, and its container is removed on every path out of its create
- No tool of an app is needed on the deploying computer or on a CI runner, which hold Docker and Git alone
- One reading per base serves every computer, so a laptop and CI name the same paths
- Cargo members outside the closure take an empty file at each target their manifest infers, so Cargo loads the workspace without their source
- Files a project reads from outside its closure are absent from a default build, which fails inside the builder, and such an app states `build`
- Such files are read through `tsconfig` `paths` alone, `include_str!`, `<Compile Include>`, or a relative path

## [04]-[PLAN]

Each app's image is one typed build plan, a value `image` holds, written as one LLB `pb::Definition` and never as text a frontend parses:
- Each base's recipe in `image` turns a decoded app into its plan, as Railpack turns a detected source into a plan it writes as LLB
- PostgreSQL's and Traefik's member images are this product's own, each built from the Dockerfile beside its module, and no app's build reads one
- Plan holds the build stage and the run stage, each a list of typed steps, the image's config, and the build's platform
- Plan holds no snapshot commit, since one tree takes another commit on another computer, and the commit enters only as the LLB is written

Steps of a build stage, in order, each its LLB operation:

| [INDEX] | [STEP]                                                   | [LLB]                                                                   |
| :-----: | :------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | Snapshot                                                 | `SourceOp` `git://<host>:<port>/<digest>#refs/zirbana/snapshots/<tree>` |
|  [02]   | Build image                                              | `SourceOp` `docker-image://<image>@sha256:<pin>`                        |
|  [03]   | Prelude (pnpm's tarball, its link)                       | `SourceOp` `https://` with `http.checksum`, `FileOp` copy               |
|  [04]   | Root files, Node's `file:` tarballs and folder manifests | `FileOp` copy from the snapshot, one action per path                    |
|  [05]   | Node's `pnpm fetch`                                      | `ExecOp` with a cache mount                                             |
|  [06]   | Member manifests, `file:` folders, empty targets         | `FileOp` copy and mkfile                                                |
|  [07]   | Install                                                  | `ExecOp` with its cache mounts                                          |
|  [08]   | Closure's source                                         | `FileOp` copy, one action per workspace package of the closure          |
|  [09]   | App file the app reads its resources through             | `FileOp` mkfile                                                         |
|  [10]   | Build, its `env` and cache mounts                        | `ExecOp`                                                                |
|  [11]   | Package                                                  | `ExecOp` with its cache mounts                                          |

- Run stage is the base's run image with the packaged output copied by a `FileOp`, or the file server with the served folder of `files(folder, base)`
- Steps copy manifests and root files, install, then copy the closure's source, and never copy everything before the install
- `pnpm fetch` reads each `file:` tarball and each `file:` folder's manifest, and fails where one is absent
- Each `file:` folder is copied whole before the install, whether or not an app states `build`, since pnpm copies it into `node_modules` there
- For a default build the closure chooses the copy actions, so an unrelated change keeps an app's layers
- Where an app states `build`, one action copies the whole snapshot after the install, and its command stands where the default build does
- App file is written by a mkfile action, since Git ignores it and no snapshot holds it
- Arguments are argument lists of each `ExecOp`, so a folder holding a space builds with no quoting

Writing the LLB:
- `image` writes each `pb::Op` over `bollard-buildkit-proto`'s `pb` types, digests each marshalled op by SHA-256, and lists them in dependency order in the `Definition`
- `bollard-llb` 0.2.0 holds no Git source and no generic source, so it writes no plan
- Each op's metadata lists the capabilities it uses, which BuildKit checks before solving: `source.git.fullurl`, `source.git.checksum`, `source.image.resolvemode`, `exec.mount.cache`, `exec.mount.cache.sharing`
- Snapshot's op holds `git.fullurl` with the whole URL, `git.checksum` with the commit, and `git.skipsubmodules`, since the snapshot holds no gitlink
- Base image ops hold `image.resolvemode` `local`, so BuildKit takes the image the daemon holds and resolves no registry
- Cache mounts hold an id of the app and the step, at BuildKit's `shared` sharing
- Each `ExecOp`'s environment is its image's `Env` read from the daemon by `GET /images/{id}/json`, then `SOURCE_DATE_EPOCH` and the step's `env`
- Image config is the run image's config with `Entrypoint`, `Cmd`, `WorkingDir`, `Env`, and the image's labels set from the plan

## [05]-[SOLVE]

Each image build is one solve of BuildKit's client-side gateway over gRPC on the building daemon's own socket, opening no session:
- Solve call runs here and on a machine through `docker system dial-stdio`, h2c with prior knowledge on the transport the Docker driver holds
- `Control.Solve` under a fresh ref holds neither a definition nor a frontend, so BuildKit registers a gateway forwarder for that build
- Beside it on the same connection, `LLBBridge.Solve` takes the plan's `Definition`, and `LLBBridge.Return` returns its ref with `containerimage.config` holding the image config
- Both gateway calls carry header `buildkit-controlapi-buildid` naming the ref, which BuildKit's forwarder keys each build by
- BuildKit's controller registers that forwarder on the gRPC server Docker serves, so Docker's embedded BuildKit answers it
- `Control.Solve` holding a `Definition` yields a result with no image config, so the gateway carries it
- `moby` exporter writes the image into the daemon's store with `source-date-epoch`, `rewrite-timestamp`, `oci-mediatypes`, and `unpack=false`
- `containerimage.digest` of the answer names the built image
- Each solve builds one platform, and the driver fails it after 30 minutes with no status of its `Control.Status`
- `SOURCE_DATE_EPOCH` is the committer time of `HEAD`, or of the snapshot commit where no `HEAD` exists
- No helper program runs a build, since one solve serves every build route Docker's `/build` endpoint and `docker buildx` offer

Builds open no session:
- `type=gha` caches take none, since BuildKit's `gha` cache reads its token from attributes and never calls the session
- Driver pulls base images before the solve, and the tunnelled registry and K3s's images ask no credential, so no build meets a registry asking one

Builder fetches the snapshot with Git, which BuildKit does natively, so what is built is exactly what is named and no file is read again:
- URL is `git://<host>:<port>/<digest>`, `<digest>` the SHA-256 of the repository's path in hex, fetched at ref `refs/zirbana/snapshots/<tree>`
- Named refs with their commit as checksum, never a bare commit, let the builder's kept repository offer what it has
- BuildKit fetches a named ref as `fetch --depth=1 --no-tags origin --force -- <ref>:tags/<ref>`, storing it, and a bare commit stores no ref, so each later build fetches the whole tree again
- Engine serves the repository by `git daemon --inetd --export-all --strict-paths`, one process per connection, since `gix` has no server side
- Its `--interpolated-path` names the repository, so the daemon serves it whatever path a fetch asks
- Its loopback port is drawn from the repository's path within the system's ephemeral port range, so one repository keeps one port across commands
- That range is the one the system hands out for a bind that names no port, read at each command: `net.inet.ip.portrange.first` and `last` on a Mac, `net.ipv4.ip_local_port_range` on Linux
- Each command binds its drawn port alone under `SO_REUSEADDR` and never `SO_REUSEPORT`, so no listeners share a port
- Connection left in `TIME_WAIT` keeps no repository off its own port, since `SO_REUSEADDR` binds past it
- Drawn port that a bind or listen finds held passes to the next port, wrapping at the range's last port
- On a Mac `SO_REUSEADDR` binds `127.0.0.1` beside another program's `0.0.0.0` or `[::]` listener, taking its loopback connections
- So a Mac passes to the next port where a bind of `0.0.0.0` under `SO_REUSEADDR` is then refused
- Linux refuses the loopback bind itself beside such a listener
- Second command of one repository at once serves on the next port, since a command's daemon ends with that command
- BuildKit then keeps a second repository for that URL, whose first fetch starts empty
- BuildKit finds its kept repository by the remote URL, port included, so a port drawn per command would force a full fetch at every build
- Machine daemons reach that port through an SSH remote forward of the same port, on the connection that carries the tunnelled registry
- Local daemons reach it on loopback on Linux and at `host.lima.internal` from the engine's guest on a Mac
- Git is on the deploying computer and in a machine's baseline
- Builder's checkout fixes modes from Git and owner root, so equal trees give equal copy keys on any client under any commit id
- BuildKit keys the Git source by commit and each copy by content, so a laptop's snapshot commit and CI's commit of one tree share every cache
- Differing commit ids of one tree cost a builder only the fetch
- BuildKit's copy keys hash a file's name, mode, owner, size, and contents, never its modification time, so cache hits need no rule of the engine

Platform:
- Images are built for their machine's architecture, and emulation is never chosen
- Steps with portable output (a Node bundle, .NET) run on the building daemon's own platform
- Steps that produce architecture-specific files run on a daemon of the target's architecture, this computer's where it matches
- Else under `'machine'` they run on the target machine's own daemon, over the SSH connection the engine holds, as Kamal's `remote` builder does
- Else under `'cluster'`, where a node's Docker serves sandboxes alone, they run on a BuildKit pod of the pinned `moby/buildkit` image on a node of that architecture
- That pod takes the host's network, so the node's SSH remote forward serves it the snapshot, and the engine reaches its gRPC by a `kubernetes` port forward
- Its containerd worker writes the image into K3s's own containerd store, `/run/k3s/containerd/containerd.sock` in namespace `k8s.io`, under the embedded registry's mirrored name
- K3s's embedded registry serves every image a node's containerd holds under a mirrored name to the other nodes, so no node takes an archive of it
- Its kept archive is exported from that node's containerd, as no Docker daemon holds it
- Each platform an environment's nodes hold is built before the release, and placement puts no pod on a node whose platform its artifact lacks
- Before a solve the driver pulls each base image the daemon lacks, for its own platform and then the build's, with no credential
- Each base is checked for one exact platform: the platform manifests a containerd store lists available, else a graph store's image `os/architecture`
- Inspect with no platform answers any platform the daemon holds, so a cross build would otherwise pull its base again at every build
- BuildKit with no session resolves no image from any registry, ECR Public among them, and refuses it with `no active sessions`
- Generated workflows pick a runner of the machine's architecture

Cache of a build in CI:
- Builds in a GitHub job export and import their cache by the solve's `type=gha` entry, `version=2`, `scope` the app's name, and `mode=max`
- Its `token` and `url_v2` come from `ACTIONS_RUNTIME_TOKEN` and `ACTIONS_RESULTS_URL`, which the job's `github-script` step exports, since no `run` step receives them
- GitHub's cache holds the repository's configured size, 10 GB by default, evicting the least recently used past it
- Runner daemons whose image store is a graph driver are refused by name from `/info`'s `driver-type`, since Moby registers `gha` under the containerd image store alone

## [06]-[REBUILD]

Rebuilds are decided by a hash over an app's typed build plan, which holds each pin, each path's tree id, and each value its `env` names. The hash is SHA-256 of the canonical JSON (RFC 8785) of that plan, so a changed pin rebuilds:
- That one rule holds with no knowledge of any build tool
- Git hashed every file, so no file is read again
- Image digests decide no rebuild, since identical builds can differ in digest
- For a base's default build an app's paths are its closure, so a change in them rebuilds it and a change outside them rebuilds nothing of it
- Where an app states `build`, any change in the snapshot runs its build, and its `cache` folders keep an unaffected build short
- Releases follow only where the built image's layer digests or the config fields its plan sets differ from those of the one running
- `plan` compares the hash with the `zirbana.build` label of the current image and states for each app which case rebuilds it
- Only `apply` builds, and `up` runs apps through `exec` with no image

Labels of an app image:

| [INDEX] | [LABEL]                             | [HOLDS]                                                                    |
| :-----: | :---------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `org.opencontainers.image.revision` | Commit of `HEAD`, absent where the input has no revision                   |
|  [02]   | `zirbana.tree`                      | Snapshot's tree id, so uncommitted work shows where it differs from `HEAD` |
|  [03]   | `zirbana.build`                     | Rebuild hash                                                               |

## [07]-[TRANSPORT]

Every app image a machine runs is one its own daemon built, or a registry reference by digest:
- Under `'machine'` the registry is tunnelled, Kamal's mechanism: a registry on the deploying computer, reached by each machine's SSH remote forward
- Tunnelled registry needs no vendor resource
- Tunnelled registry is container `zirbana.registry.distribution` of project `registry`, a pinned `distribution` image, its volume of the same name holding its store
- It is a container object of `docker`, planned as every container, its labels deciding a recreate
- Its port 5000 is published on the deploying computer's loopback alone, and its start is gated by `{ http: '/v2/' }`
- Pushes tag an image `<registry>/<backend>/<app>:<digest>`, push it, remove the tag, and read its manifest back for both digests
- Tag is removed whether or not the push passed, and a failed push and a failed removal are reported together
- Machines pull `127.0.0.1:<port>/<backend>/<app>@<manifest digest>` through their remote forward, over plain HTTP, which Docker allows on loopback
- Docker of a machine whose `/info` `InsecureRegistryCIDRs` lacks `127.0.0.0/8` is refused at planning as untunnelled, naming `insecure-registries`
- Image ids are the manifest digest under Docker's containerd image store and the config digest under a graph driver
- Images a machine's own daemon built are created there by the id `containerimage.digest` and that daemon report
- Solve that built it exports that image to the tunnelled registry through that machine's remote forward, and every other machine pulls it by digest

Under `'cluster'` no registry is stated, since a node's Docker serves sandboxes alone and K3s's containerd loads no image from it:
- K3s runs `--embedded-registry`, with a mirror of a name no registry holds
- Engine writes each image as an archive into `agent/images/` of up to 2 nodes
- Every image a kept release names is kept as an archive by digest in the backup bucket
- Engine writes that archive to a node whenever no node holds the image

## [08]-[TESTS]

Each source value takes `test`, an argument list defaulting to its base's convention:

| [INDEX] | [BASE]   | [DEFAULT_TEST]                                           |
| :-----: | :------- | :------------------------------------------------------- |
|  [01]   | `node`   | Package's `test` script                                  |
|  [02]   | `rust`   | `cargo test -p <crate>`                                  |
|  [03]   | `dotnet` | `dotnet test` over each test project referencing the app |
|  [04]   | `python` | None                                                     |

- `zirbana ci check` runs it in a container of the app's build stage, with the host's network and the session socket, so fixtures start as on a laptop
- It mounts one `roots/` entry naming `/repo` into the container's engine folder beside the socket, since that tree's app files are written from root `/repo`
- It runs for each app whose paths a change touched, by the rebuild hash

## [09]-[TRIALS]

| [INDEX] | [RISK]                                   | [TRIAL]                                                                                       |
| :-----: | :--------------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | Gateway solve fails on Docker's BuildKit | One node app solved by `LLBBridge.Solve` and `Return` with no session: image config read back |
|  [02]   | Capabilities missing refuse a definition | Each op kind of a plan solved on Docker 29 and on `moby/buildkit` of the pinned release       |
|  [03]   | Plan loses a layer hit                   | Unrelated change: every copy and exec step `CACHED`, as the snapshot's commit alone changes   |
|  [04]   | Remote daemon misses the snapshot        | One build on a machine through its remote forward, and a second fetching new objects alone    |
|  [05]   | Cluster node of another platform         | BuildKit pod on an arm64 node builds its image, and another node pulls it from that peer      |
|  [06]   | Snapshot drops a submodule or large file | Uncommitted submodule edit and an LFS file inside the paths: the built image holds both bytes |
