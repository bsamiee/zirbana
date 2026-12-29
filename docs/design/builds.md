# [BUILDS]

`zirbana up` builds apps on the [local Docker engine](development.md#06-docker) that runs them. For a named environment, `zirbana plan production` selects inputs and `zirbana apply production` builds on machines that run the apps. Use `image(...)` with a digest to run an image built elsewhere.

```ts
import { acme, app, backend, dockerfile, environment, files, ingress, machine, node, route, secret, ssh } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';

const api = app('api', dockerfile('api/Dockerfile', { context: '.', target: 'server' }), { processes: { web: { port: 8080 } } });
const docs = app('docs', files('dist', node('apps/docs')));
const web = app(
    'web',
    node('apps/web', {
        includeWorkspaceRoot: true,
        env: { PUBLIC_API: api.processes.web.publicUrl },
        secrets: { NPM_TOKEN: secret(), DATABASE_URL: secret('STAGING_DB') },
    }),
);
const one = machine('one', ssh({ host: '203.0.113.7' }));
const production = environment('production', one, ingress(one, acme('ops@example.com')), route(api, { subdomain: 'api' }), {
    zone: cloudflare.zone('example.com'),
});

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

Node and .NET select from the engine's [pinned images](../../crates/containers/build/images.toml). With no version requirement, Node takes the newest release, which can be a prerelease, and .NET the SDK of the project's target framework. Without a pinned SDK for that framework, .NET takes the newest. If none satisfies a request, change it or supply your own images.

Node reads `engines.node` or `devEngines.runtime` from the app and falls back to the workspace root. Pin pnpm, Bun or Yarn in the root's `packageManager`. When present, `devEngines.packageManager` takes precedence and needs an exact version or a matching release recorded by pnpm in its lockfile. npm can use the builder's version. The engine installs the pinned pnpm itself, so its lockfile need not record it. Use Bun 1.4 or later for `bun prune --production`. The engine refuses Yarn 1 lockfiles and uses `node_modules` even for Plug'n'Play projects.

Node builds run available `build` scripts in the app and local dependencies. For a pnpm member, set `includeWorkspaceRoot: true` when a build uses tools declared at the root, such as `tsc`. This installs root dependencies and builds their local packages before the app. An app at the root already includes them. npm, Bun and Yarn install root dependencies by default.

Keep the app and local dependencies in the workspace lockfile. Node follows local links and workspace references from the app and any root dependencies it installs. Third-party packages are installed once, from the lockfile and manifests without their `scripts`, before any source is there. A second step links local packages and runs the install scripts of your own ones. A package whose own install script reads your project finds nothing, as with `@prisma/client` up to version 6. Run such a generator in a script of the project, such as `"postinstall": "prisma generate"`. Relative paths such as `../ui` start at the folder of the declaring `package.json`. An `npm:` alias can select a registry package even when a workspace member has the same name. Missing or malformed member manifests block discovery for apps that need them. Other members can still build if the root manifest is usable.

Python recipes use uv to select and install an interpreter. State the version in `.python-version`, at the project or a member of a uv workspace, or as a requirement in `pyproject.toml`. A `pylock.toml` can also supply `requires-python`. In each folder, discovery considers `requirements.txt` only when no recognized Python lockfile is there. Supply hashes for those requirements.

`uv.lock` selects the app and its local dependencies for `uv sync`. Capture includes their local wheels and the contents of local `find-links` directories. At the workspace root, the engine reads `find-links` from `uv.toml`. Without `uv.toml`, it reads `[tool.uv]` in `pyproject.toml`.

Poetry syncs the main group. pip installs from `pylock.toml` or hashed requirements. Then it installs the local folders `pylock.toml` names, and the app itself if `pyproject.toml` declares `[build-system]`. Both recipes capture the folder that contains the lockfile or requirements. Capture also follows local paths in `poetry.lock` and `pylock.toml`. `requirements.txt` can name other files of requirements or constraints, archives and `--find-links` folders in the definition's tree. pip accepts no local folder beside hashes, so use a lockfile for those.

.NET reads `sdk.version` and `rollForward` from `global.json`. A version without a policy allows patches in its feature band. Where they allow more than one SDK, the build takes the one of the project's target framework. Without `global.json`, the build runs from the definition's folder. MSBuild evaluates the project graph in the configuration it builds to identify referenced projects, imports, linked files and Native AOT builds. Capture leaves out `Properties/launchSettings.json` and the folders NuGet restores into, such as `obj`.

Keep local NuGet feeds inside the definition's tree. MSBuild evaluation receives the working tree's `.nupkg` files before the engine selects packages for the default recipe. For each project in the graph, the engine includes packages from its local restore sources and applies `packageSourceMapping` by package ID when enabled. Capture also keeps `.nupkg` files that the project declares as MSBuild items or copies to the build or publish output, even outside those feeds. Use `packages.lock.json` to record dependency versions. Capture can include other versions and unused packages from the same feed.

Rust uses the builder's toolchain unless `rust-toolchain.toml` or `rust-toolchain` selects one. Cargo metadata and the lockfile identify workspace members and local dependencies. Set `bin` to install a single executable. Omit it to install all binaries and state an `entry` for each process.

### [01.1]-[IMAGE_CONTENTS]

| [INDEX] | [SOURCE]                   | [FILES_IN_THE_IMAGE]                                         | [DEFAULT_PROCESS_ENTRY]  |
| :-----: | :------------------------- | :----------------------------------------------------------- | :----------------------- |
|  [01]   | Node with pnpm             | Package and production dependencies in the project folder    | `npm start`              |
|  [02]   | Node with npm, Bun or Yarn | Workspace files and production dependencies                  | `npm start`              |
|  [03]   | Python with uv             | Python and `/venv`, plus an unpackaged project in its folder | Supply `entry`           |
|  [04]   | Poetry or pip              | Python, `/venv` and sources                                  | Supply `entry`           |
|  [05]   | .NET                       | Published program with its runtime in the project folder     | `./Api` for `Api.csproj` |
|  [06]   | Rust                       | Installed executables in `/usr/local/bin`                    | Selected `bin`           |
|  [07]   | `files`                    | Served folder in `/public`                                   | File server              |

`/app` stands for the definition's folder, and a process starts in its project's folder there, such as `/app/apps/web`. Paths of volumes and entries therefore mean the same in a release and under `up`.

`files('public')` serves every captured file in `public`. Keep the definition and private packages outside that folder. [`zirbana init --app public`](development.md#031-initialization) discovers it when it contains `index.html` and no Dockerfile.

`files('dist', node('apps/docs'))` builds first and serves `apps/docs/dist`. Output paths start at the source project, or at the publish output for a default .NET build. File servers use their image command and serve on port 8787 by default. See [app access](definition.md#06-app_access) for values they publish at runtime.

### [01.2]-[BUILD_OPTIONS]

`build` replaces the build command and runs at the workspace root. Supply an argument list, such as `build: ['pnpm', 'run', 'bundle']`. Use `['sh', '-c', '<script>']` for shell syntax. The recipe keeps its dependency discovery, install and packaging steps.

For a custom Rust or .NET command, leave output in the crate or project folder, which the image takes, and set each process's `entry`. Use `dotnet publish --self-contained` when the runtime image supplies only native dependencies.

Use `images: { builder, runtime }` to replace both base images with images pinned by digest. Supply tools the recipe invokes in the builder and libraries the program needs in its runtime. For `files`, a custom runtime must itself serve `/public`.

`packages.builder` and `packages.runtime` install Debian packages in their respective stages. For example, `packages: { runtime: ['ffmpeg'] }` adds `ffmpeg` to the app image. Each selected base needs `apt-get` and permission to install packages. A static site with runtime packages needs a custom Debian-based file server.

### [01.3]-[DOCKERFILE]

`dockerfile(path, { context, target, env, secrets })` uses an existing recipe. Context defaults to the Dockerfile's folder and target to its final stage. In the opening example, `COPY` sees the project root and BuildKit builds the `server` stage. `env` supplies values for declared `ARG` instructions and `secrets` the mounts of `RUN --mount=type=secret`, as [below](#03-build). Without a process `entry`, the image command runs. Apps from a Dockerfile or an existing image read connection variables directly.

### [01.4]-[DEVELOPMENT]

Under `up`, the image of an app holds its toolchain and dependencies. The files of the app come into the container beside them, so an edit of a source file builds no image.

- Node runs from the workspace with its development dependencies, and an edit packs the sources
- BuildKit first runs what the project has of `build` and install scripts, `file:` dependencies and local packages with a `bin`. A step that fails leaves the running version alone
- With a `develop` command, the app's own `build` is left to it, and those of the local packages it uses still run
- Python has third-party packages in the image, with the group `dev`. Local ones are editable, so an edit of a module packs the sources alone
- Edited manifests, new packages beside the others and C, Cython or Rust source install local packages again
- State what else their install reads in [`tool.uv.cache-keys`](https://docs.astral.sh/uv/reference/settings/#cache-keys), also for Poetry or pip
- `requirements.txt` has no groups, so list there what a `develop` command needs
- `['uvicorn', 'shop.main:app', '--reload']` works as it is, also behind `uv run` or `poetry run`
- Give uvicorn a `--reload-dir` for each local package outside the project's folder
- .NET publishes a `Debug` build without Native AOT, trimming or a single file. MSBuild compiles the projects an edit reaches
- Analyzers wait for the release, unless the project treats warnings as errors
- The image has the runtime of the target framework, so an edit moves the app's own files alone. Without it in the SDK, the app brings its own
- Rust installs with Cargo's `dev` profile and compiles the crates an edit reaches. Backtraces name files and lines
- For variables in a debugger, state `debug = "full"` in the `[profile.dev]` of the project
- The app's local crates come along, as libraries such as `rust-embed` read their folders at run time in this profile
- With a `develop` command, .NET and Rust get the toolchain, the downloaded packages and the sources
- `['dotnet', 'watch']` works as it is. It runs a web app in the `Development` environment
- Supply a watcher for Cargo, such as `bacon`, with `images.builder`
- `files` keeps one file server and exchanges the folder
- Edits of a lockfile, a setting of the package manager or a dependency in a manifest build the image again. Edits of `scripts` leave it alone

For a Dockerfile, `develop` states which folders or files go into the container, by their place there, and the stage to run them in. Without it each edit builds the image.

```ts
const api = app('api', dockerfile('api/Dockerfile', { context: '.', target: 'server', develop: { target: 'dev', sync: { api: '/srv/api' } } }));
```

Docker builds that image without those files, so its `COPY api /srv/api` copies an empty folder. What a step of the needed stages names itself inside such a folder stays in the build, such as `COPY api/go.mod api/go.sum ./`, a `prisma` folder or the source of a bind mount. So does whatever a known package manager reads to install. An edit of those builds the image again.

## [02]-[CAPTURE]

Capture selects build inputs from a snapshot of the working tree. In Git, the snapshot includes staged changes, unstaged changes and untracked files allowed by ignore rules. Capture leaves the branch and index alone. Tracked or unignored `.env` files can enter both the capture and the image. Jujutsu checkouts use `jj` and its Git store. Folders outside version control work too.

[Named runs](releases.md#03-interruption) archive the readable working tree in state at submission. Selecting one app or excluding files with `.dockerignore` leaves the archive scope unchanged. Archive metadata records unavailable paths and the reason for each refusal. Workers use that archive even after you edit the checkout. After fixing a missing input, submit a new run.

Generated recipes take project files, reachable workspace sources, manifests and build configuration. Node, uv and Cargo can omit source files of unrelated members even when the app occupies the workspace root. Member manifests can still affect the build. A custom `build` captures the whole project so a script can read shared assets outside inferred inputs. Every change in that tree can then cause a rebuild. The engine adds [generated readers](definition.md#06-app_access) even when Git ignores them.

Dockerfile builds read the recipe and any applicable ignore file. An adjacent `<Dockerfile>.dockerignore` replaces `.dockerignore` in the context root. Capture applies these rules before hashing and publication. Unreadable files excluded from the context do not block capture. Ignore rules cannot restore files absent from the working tree selection.

Resolve conflicts, fetch Git LFS contents and initialize submodules the capture needs. Uncommitted edits inside a selected submodule can prevent capture. Unreadable inputs block capture for each app that selects them. Failure to open the working tree can block all captures.

### [02.1]-[IDENTITY]

[Capture digests](../../crates/containers/build/README.md#012-digest) identify inputs across commits and checkouts. The digest covers selected files, generated recipe or Dockerfile, target stage, resolved arguments, IDs of secret mounts, labels and platforms. New resource or setting keys can change a generated reader. Changing a runtime value alone leaves that reader unchanged. Different engine releases can select different base images or steps.

One capture can produce different image digests when a build downloads unpinned packages, uses mutable base tags or invokes a frontend by tag in `# syntax`. To keep a particular result, retain its published image.

### [02.2]-[PLANNING]

For Node apps with a TypeScript or JavaScript project configuration, install TypeScript 7.1 or later in the app or its workspace on the runner. [Reader discovery](../typescript/TypeScript.md#09-compiler_api) runs before the image installs dependencies.

For archived runs, the worker can link its installed `node_modules` into the temporary discovery folder. From the app folder up to the definition folder, each link requires a byte-for-byte match between that folder's local and archived `package.json`. These links stay outside the build context.

Cargo and MSBuild read projects in temporary containers during planning. The engine chooses an available Docker on an environment machine or uses local Docker. It warns after 30 seconds and allows 10 minutes by default. If Docker is stopped or a target platform is unknown, a plan can bind an app to the whole working tree. Another runner then needs those same files, and an unrelated edit can invalidate that plan.

## [03]-[BUILD]

Deployment uses BuildKit in Docker on machines that run the app. Builds share CPU and memory with serving processes. For each target platform, the engine prefers a builder that offers it. Plain static files and .NET builds without Native AOT also allow a builder on another platform. Use `-v` to follow build output.

`env` supplies build arguments and `secrets` private values. Both take the same [values](definition.md#041-program_values) as the `env` of a program. The build receives no other variables from your shell.

Generated recipes set arguments from the build command onward, so earlier dependency steps run without them. Everyone who can read an image can read its arguments. Compilation therefore refuses a private value in `env`, also as part of a join, and points to `secrets`.

`secrets` maps the ID of a mount to its value. `secret()` without a name reads the entry named like the mount from the [application secret source](security.md#01-secrets). Generated recipes mount each value as an environment variable of its ID for dependency and build steps. A Dockerfile can use `RUN --mount=type=secret,id=NPM_TOKEN` to read `/run/secrets/NPM_TOKEN`. That file can hold any bytes, such as those of `KEYSTORE: base64(secret('KEYSTORE'))`. A variable holds text, so the plan refuses other bytes for a generated recipe.

Builds run apart from the network of services and programs, and a plan names each image before any of them starts. Compilation refuses what no build can know, and the plan what is still unknown, each at its place in the definition.

| [INDEX] | [VALUE]                                                 | [IN_A_BUILD]                                          |
| :-----: | :------------------------------------------------------ | :---------------------------------------------------- |
|  [01]   | Literal, setting or secret                              | Value for this environment                            |
|  [02]   | `publicUrl` of a process or container, or a route       | Public URL, or the address in the checkout under `up` |
|  [03]   | Address of a machine                                    | Known once the machine exists                         |
|  [04]   | Login or address of a database, cache or other resource | Refused, as its server issues it later                |
|  [05]   | `host`, `port` or `url` of a process or container       | Refused, as no build reaches it                       |

To check queries against a database during a build, mount the URL of one that already runs, as `web` does with `STAGING_DB`.

Environments share an image while their arguments resolve to the same text. A public URL that differs between staging and production gives each its own image. To deploy one image to both, let the app read the URL as a setting.

In the example, `web` receives `NPM_TOKEN` for its private packages. The pnpm recipe designates the workspace root's `.npmrc` as its authentication file.

```ini
@acme:registry=https://npm.acme.dev/
//npm.acme.dev/:_authToken=${NPM_TOKEN}
```

MSBuild receives the secrets by the ID of their mount during C# reader discovery and .NET project graph evaluation so it can obtain a project SDK from a private feed. The graph evaluator skips its persistent cache when the app declares secrets. `generate` and [`exec`](development.md#04-commands) read build secrets only for MSBuild project discovery.

Compilation refuses a name used in both `env` and `secrets`. The digest includes the IDs of secret mounts and excludes their values. Changing a private value alone leaves an existing image eligible for reuse when the selected inputs stay the same. The engine reserves `BUILDPLATFORM`, `TARGETARCH`, `TARGETPLATFORM` and `SOURCE_DATE_EPOCH`.

Keep credentials out of command output, cached files and image contents. In BuildKit logs, the engine masks literal values of declared build secrets but can miss encoded values. Capture preserves literal values in source files such as `.npmrc` and `NuGet.Config`.

`cache` names folders relative to the definition, such as `apps/web/.next/cache`. On one Docker engine, matching builds of the same backend can share them across checkouts and environments. One build writes each folder at a time. Contents stay outside the image, so keep outputs elsewhere. Docker controls eviction.

## [04]-[DELIVERY]

`registry` names one repository for app images. An environment can override the backend's repository. Machines must reach the same registry name as the runner.

[Registry reads](../../crates/containers/registry/README.md#03-sign_in) start anonymously. The client looks for a login when the registry denies or rate-limits a read, and before publishing. A registry can hide a private repository behind a 404 response and make an image appear absent.

With inherited credentials, use `docker login` or supply Docker's `config.json` as `DOCKER_AUTH_CONFIG`. A declared supplier secret source can provide `DOCKER_AUTH_CONFIG`. Machines use the runner's credentials for private pulls.

Registry connections use HTTPS by default except on localhost and IPv4 loopback. Configure `registries` on the backend by host, including a port when the image name uses one. State `'http'` for plain HTTP or `{ authority: pem }` for a private authority on that host. A token service at another address than its registry has to answer over HTTPS. `plan` names affected machines and `apply` [configures their Docker](machines.md#03-host_changes). Removing a declaration leaves the machine setting in place. Configure local Docker separately.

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
- An edit that removes the last file of a folder leaves the folder in the container when the program wrote files of its own there. A file in its place then fails until the container is replaced
- When a program ends because of a file an edit added, it is started again with that file still in place, so that start fails too
- Under a `develop` command, `cargo check --workspace` fails, as crates the app does not use are placeholders in the image
- A Python app with a `build` command of its own installs its local packages again on every edit that restarts it
- A `prune` at the moment `up` reads the second archive of a Python app can fail that `up`. Starting it again makes the archive anew
