# [BUILDS]

`zirbana up` builds apps on the [local Docker engine](development.md#06-docker) that runs them. For a named environment, `zirbana plan production` selects inputs and `zirbana apply production` builds on machines that run the apps. Use `image(...)` with a digest to run an image built elsewhere.

```ts
import { app, backend, dockerfile, environment, files, machine, node, ssh } from 'zirbana';

const api = app('api', dockerfile('api/Dockerfile', { context: '.', target: 'server' }));
const docs = app('docs', files('dist', node('apps/docs')));
const web = app('web', node('apps/web', { includeWorkspaceRoot: true, secrets: ['NPM_TOKEN'] }));
const production = environment('production', machine('one', ssh({ host: '203.0.113.7' })));

export default backend('shop', api, docs, web, production, { registry: 'ghcr.io/acme/shop' });
```

[zirbana-build](../../crates/containers/build/README.md) and [zirbana-registry](../../crates/containers/registry/README.md) expose capture, build and publication to Rust callers without a project definition.

## [01]-[SOURCES]

Paths start at the definition's folder. For a generated recipe, name a project folder or, for .NET, a project file. Workspace discovery walks up from that project to the nearest marker. Keep markers inside the definition's tree. Competing lockfiles for one language in the same folder make its package manager ambiguous.

If an app imports a Zirbana SDK, keep its packages from the [private bundle](../../README.md#01-start) in the captured project. The [TypeScript](../../sdks/typescript/zirbana/README.md), [Python](../../sdks/python/zirbana/README.md) and [.NET](../../sdks/dotnet/Zirbana.Engine/README.md) guides use local tarballs, wheels and NuGet packages. Include the Linux packages for each deployment architecture even when developing on macOS.

| [INDEX] | [SOURCE] | [WORKSPACE_MARKER]                                               | [DEFAULT_BUILD]                  |
| :-----: | :------- | :--------------------------------------------------------------- | :------------------------------- |
|  [01]   | `node`   | `pnpm-lock.yaml`, `bun.lock`, `yarn.lock` or `package-lock.json` | Run available `build` scripts    |
|  [02]   | `python` | `uv.lock`, `poetry.lock`, `pylock.toml` or `requirements.txt`    | Install in a virtual environment |
|  [03]   | `dotnet` | `global.json`, optional                                          | Self-contained `dotnet publish`  |
|  [04]   | `rust`   | `Cargo.lock`                                                     | `cargo install --locked`         |

Node and .NET select from the engine's [pinned images](../../crates/containers/build/images.toml). With no version requirement they take the newest available release, which can be a prerelease. If none satisfies a request, change it or supply your own images.

Node reads `engines.node` or `devEngines.runtime` from the app and falls back to the workspace root. Pin pnpm, Bun or Yarn in the root's `packageManager`. When present, `devEngines.packageManager` takes precedence and needs an exact version or a matching release recorded by pnpm in its lockfile. npm can use the builder's version. Use Bun 1.4 or later for `bun prune --production`. The engine refuses Yarn 1 lockfiles and uses `node_modules` even for Plug'n'Play projects.

Node builds run available `build` scripts in the app and local dependencies. For a pnpm member, set `includeWorkspaceRoot: true` when a build uses tools declared at the root, such as `tsc`. This installs root dependencies and builds their local packages before the app. An app at the root already includes them. npm, Bun and Yarn install root dependencies by default.

Keep the app and local dependencies in the workspace lockfile. Node follows local links and workspace references from the app and any root dependencies it installs. Relative paths such as `../ui` start at the folder of the declaring `package.json`. An `npm:` alias can select a registry package even when a workspace member has the same name. Missing or malformed member manifests block discovery for apps that need them. Other members can still build if the root manifest is usable.

Python recipes use uv to select and install an interpreter. State the version in `.python-version` or a project requirement in `pyproject.toml`. A `pylock.toml` can also supply `requires-python`. In each folder, discovery considers `requirements.txt` only when no recognized Python lockfile is there. Supply hashes for those requirements.

`uv.lock` selects the app and its local dependencies for `uv sync`. Capture includes their local wheels and the contents of local `find-links` directories. At the workspace root, the engine reads `find-links` from `uv.toml`. Without `uv.toml`, it reads `[tool.uv]` in `pyproject.toml`.

Poetry syncs the main group. pip installs from `pylock.toml` or hashed requirements, then installs the app itself if `pyproject.toml` declares `[build-system]`. Both recipes capture the folder that contains the lockfile or requirements. Capture also follows local paths in `poetry.lock` and `pylock.toml`. Keep local packages named in `requirements.txt` inside that file's folder.

.NET reads `sdk.version` and `rollForward` from `global.json`. A version without a policy allows patches in its feature band. Without `global.json`, the build runs from the definition's folder. MSBuild evaluates the project graph in `Release` to identify referenced projects, imports, linked files and Native AOT builds.

Keep local NuGet feeds inside the definition's tree. MSBuild evaluation receives the working tree's `.nupkg` files before the engine selects packages for the default recipe. For each project in the graph, the engine includes packages from its local restore sources and applies `packageSourceMapping` by package ID when enabled. Capture also keeps `.nupkg` files that the project declares as MSBuild items or copies to the build or publish output, even outside those feeds. Use `packages.lock.json` to record dependency versions. Capture can include other versions and unused packages from the same feed.

Rust uses the builder's toolchain unless `rust-toolchain.toml` or `rust-toolchain` selects one. Cargo metadata and the lockfile identify workspace members and local dependencies. Set `bin` to install a single executable. Omit it to install all binaries and state an `entry` for each process.

### [01.1]-[IMAGE_CONTENTS]

| [INDEX] | [SOURCE]                   | [FILES_IN_THE_IMAGE]                                           | [DEFAULT_PROCESS_ENTRY]  |
| :-----: | :------------------------- | :------------------------------------------------------------- | :----------------------- |
|  [01]   | Node with pnpm             | Package and production dependencies in its folder under `/app` | `npm start`              |
|  [02]   | Node with npm, Bun or Yarn | Workspace files and production dependencies under `/app`       | `npm start`              |
|  [03]   | Python with uv             | Python and `/venv`, plus an unpackaged project in `/app`       | Supply `entry`           |
|  [04]   | Poetry or pip              | Python, `/venv` and sources under `/repo`                      | Supply `entry`           |
|  [05]   | .NET                       | Published program with its runtime in `/app`                   | `./Api` for `Api.csproj` |
|  [06]   | Rust                       | Installed executables in `/usr/local/bin`                      | Selected `bin`           |
|  [07]   | `files`                    | Served folder in `/public`                                     | File server              |

`files('public')` serves every captured file in `public`. Keep the definition and private packages outside that folder. [`zirbana init --app public`](development.md#031-initialization) discovers it when it contains `index.html` and no Dockerfile.

`files('dist', node('apps/docs'))` builds first and serves `apps/docs/dist`. Output paths start at the source project, or at the publish output for a default .NET build. File servers use their image command and serve on port 8787 by default. See [app access](definition.md#06-app_access) for values they publish at runtime.

### [01.2]-[BUILD_OPTIONS]

`build` replaces the build command and runs at the workspace root. Supply an argument list, such as `build: ['pnpm', 'run', 'bundle']`. Use `['sh', '-c', '<script>']` for shell syntax. The recipe keeps its dependency discovery, install and packaging steps.

For a custom Rust or .NET command, leave output in the crate or project folder, which becomes `/app`, and set each process's `entry`. Use `dotnet publish --self-contained` when the runtime image supplies only native dependencies.

Use `images: { builder, runtime }` to replace both base images with images pinned by digest. Supply tools the recipe invokes in the builder and libraries the program needs in its runtime. For `files`, a custom runtime must itself serve `/public`.

`packages.builder` and `packages.runtime` install Debian packages in their respective stages. For example, `packages: { runtime: ['ffmpeg'] }` adds `ffmpeg` to the app image. Each selected base needs `apt-get` and permission to install packages. A static site with runtime packages needs a custom Debian-based file server.

### [01.3]-[DOCKERFILE]

`dockerfile(path, { context, target, env, secrets })` uses an existing recipe. Context defaults to the Dockerfile's folder and target to its final stage. In the opening example, `COPY` sees the project root and BuildKit builds the `server` stage. `env` supplies values for declared `ARG` instructions. Without a process `entry`, the image command runs. Apps from a Dockerfile or an existing image read connection variables directly.

## [02]-[CAPTURE]

Capture selects build inputs from a snapshot of the working tree. In Git, the snapshot includes staged changes, unstaged changes and untracked files allowed by ignore rules. Capture leaves the branch and index alone. Tracked or unignored `.env` files can enter both the capture and the image. Jujutsu checkouts use `jj` and its Git store. Folders outside version control work too.

[Named runs](releases.md#03-interruption) archive the readable working tree in state at submission. Selecting one app or excluding files with `.dockerignore` leaves the archive scope unchanged. Archive metadata records unavailable paths and the reason for each refusal. Workers use that archive even after you edit the checkout. After fixing a missing input, submit a new run.

Generated recipes take project files, reachable workspace sources, manifests and build configuration. Node, uv and Cargo can omit source files of unrelated members even when the app occupies the workspace root. Member manifests can still affect the build. A custom `build` captures the whole project so a script can read shared assets outside inferred inputs. Every change in that tree can then cause a rebuild. The engine adds [generated readers](definition.md#06-app_access) even when Git ignores them.

Dockerfile builds read the recipe and any applicable ignore file. An adjacent `<Dockerfile>.dockerignore` replaces `.dockerignore` in the context root. Capture applies these rules before hashing and publication. Unreadable files excluded from the context do not block capture. Ignore rules cannot restore files absent from the working tree selection.

Resolve conflicts, fetch Git LFS contents and initialize submodules the capture needs. Uncommitted edits inside a selected submodule can prevent capture. Unreadable inputs block capture for each app that selects them. Failure to open the working tree can block all captures.

### [02.1]-[IDENTITY]

[Capture digests](../../crates/containers/build/README.md#011-digest) identify inputs across commits and checkouts. The digest covers selected files, generated recipe or Dockerfile, target stage, public arguments, secret names, labels and platforms. New resource or setting keys can change a generated reader. Changing a runtime value alone leaves that reader unchanged. Different engine releases can select different base images or steps.

One capture can produce different image digests when a build downloads unpinned packages, uses mutable base tags or invokes a frontend by tag in `# syntax`. To keep a particular result, retain its published image.

### [02.2]-[PLANNING]

For Node apps with a TypeScript or JavaScript project configuration, install TypeScript 7.1 or later in the app or its workspace on the runner. [Reader discovery](../typescript/TypeScript.md#053-app_discovery) runs before the image installs dependencies.

For archived runs, the worker can link its installed `node_modules` into the temporary discovery folder. From the app folder up to the definition folder, each link requires a byte-for-byte match between that folder's local and archived `package.json`. These links stay outside the build context.

Cargo and MSBuild read projects in temporary containers during planning. The engine chooses an available Docker on an environment machine or uses local Docker. It warns after 30 seconds and allows 10 minutes by default. If Docker is stopped or a target platform is unknown, a plan can bind an app to the whole working tree. Another runner then needs those same files, and an unrelated edit can invalidate that plan.

## [03]-[BUILD]

Deployment uses BuildKit in Docker on machines that run the app. Builds share CPU and memory with serving processes. For each target platform, the engine prefers a builder that offers it. Plain static files and .NET builds without Native AOT also allow a builder on another platform. Use `-v` to follow build output.

`env` in a generated recipe supplies public arguments from the build command onward. Any earlier dependency steps run without them. Use app settings for values that vary by environment. The build receives no other variables from your shell unless you declare them.

Name private inputs in `secrets`. The engine reads their values from the [application secret source](security.md#01-secrets). Generated recipes mount them as environment variables for dependency and build steps. A Dockerfile can use `RUN --mount=type=secret,id=NPM_TOKEN` to read `/run/secrets/NPM_TOKEN`.

In the example, `web` receives `NPM_TOKEN`. The pnpm recipe designates the workspace root's `.npmrc` as its authentication file.

```ini
@acme:registry=https://npm.acme.dev/
//npm.acme.dev/:_authToken=${NPM_TOKEN}
```

MSBuild receives the named secrets during C# reader discovery and .NET project graph evaluation so it can obtain a project SDK from a private feed. The graph evaluator skips its persistent cache when the app declares secrets. `generate` and [`exec`](development.md#04-commands) read build secrets only for MSBuild project discovery.

Capture refuses a name used in both `env` and `secrets`. The digest includes the names of secret mounts and excludes their values. Changing a value alone leaves an existing image eligible for reuse when the selected inputs stay the same. The engine reserves `BUILDPLATFORM`, `TARGETARCH`, `TARGETPLATFORM` and `SOURCE_DATE_EPOCH`.

Keep credentials out of command output, cached files and image contents. In BuildKit logs, the engine masks literal values of declared build secrets but can miss encoded values. Capture preserves literal values in source files such as `.npmrc` and `NuGet.Config`.

`cache` names folders relative to the definition, such as `apps/web/.next/cache`. On one Docker engine, matching builds of the same backend can share them across checkouts and environments. One build writes each folder at a time. Contents stay outside the image, so keep outputs elsewhere. Docker controls eviction.

## [04]-[DELIVERY]

`registry` names one repository for app images. An environment can override the backend's repository. Machines must reach the same registry name as the runner.

[Registry reads](../../crates/containers/registry/README.md#03-sign_in) start anonymously. The client looks for a login when the registry denies or rate-limits a read, and before publishing. A registry can hide a private repository behind a 404 response and make an image appear absent.

With inherited credentials, use `docker login` or supply Docker's `config.json` as `DOCKER_AUTH_CONFIG`. A declared supplier secret source can provide `DOCKER_AUTH_CONFIG`. Machines use the runner's credentials for private pulls.

Registry connections use HTTPS by default except on localhost and IPv4 loopback. Configure `registries` on the backend by host, including a port when the image name uses one. State `'http'` for plain HTTP or `{ authority: pem }` for a private authority on that host. `plan` names affected machines and `apply` [configures their Docker](machines.md#03-host_changes). Removing a declaration leaves the machine setting in place. Configure local Docker separately.

| [INDEX] | [TAG]                  | [CONTENT]                          |
| :-----: | :--------------------- | :--------------------------------- |
|  [01]   | `<digest>-capture`     | Source files, recipe and arguments |
|  [02]   | `<digest>-linux-amd64` | Image for the indicated platform   |
|  [03]   | `<digest>`             | App image index with provenance    |

Anyone who can pull from the repository can read captured source and public arguments. Saving a [plan](releases.md#01-plans) with `--out` can publish a capture before any build. Another runner can use `apply --plan` without the author's app files when the registry holds that capture or its image. It still needs the reviewed definition, schema inputs, engine version, state and credentials.

Platform tags use the digest for that platform alone. In one repository, production on amd64 can reuse the amd64 image from staging on amd64 and arm64. The engine publishes the final index after all platforms succeed. Retry an interrupted build to reuse completed platforms. To republish unchanged inputs, remove the index and relevant platform tags. Docker can still reuse cached steps.

Zirbana leaves registry retention to you. Keep images needed for [rollback](releases.md#05-rollback) and captures for outstanding plans.

Without a registry, Docker retains the image on its builder. Other machines receive it through a temporary archive on the runner. SSH forwarding lets them fetch only missing layers. Otherwise they receive the full archive. Local `up` keeps builds in Docker under the [session lifecycle](development.md#02-what_stays).

Rust callers can connect an independent BuildKit with `Builder::connect` and set `Build.cache` to share completed steps through a registry. That cache can contain source files too.

## [05]-[NOT_BUILT]

- Select builders independently of serving machines to reserve capacity for apps. Keep builder identity out of the digest to preserve reuse
- Let hosted compute pull from a separately selected registry so changing suppliers leaves image storage with its owner
- Promote a tested image by digest with its provenance so another registry can serve it through rollback regardless of cache eviction
- Record external inputs in saved plans so replay can identify changes in remote files, base tags and Dockerfile frontends
- Bind additional contexts by declared input identity so a build that consumes another app's output can replay the same files
