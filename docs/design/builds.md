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
const one = machine('one', ssh('203.0.113.7'));
const production = environment('production', one, ingress(one, acme('ops@example.com')), route(api, { subdomain: 'api' }), {
    zone: cloudflare.zone('example.com'),
});

export default backend('shop', api, docs, web, production, { registry: 'ghcr.io/acme/shop' });
```

[zirbana-build](../../crates/containers/build/README.md) and [zirbana-registry](../../crates/containers/registry/README.md) expose capture, build and publication to Rust callers without a project definition.

## [01]-[SOURCES]

Paths start at the definition's folder. For a generated recipe, name a project folder or, for .NET, a project file. Workspace discovery walks up from that project to the nearest marker. Keep markers inside the definition's tree. Competing lockfiles for one language in the same folder make its package manager ambiguous.

If an app imports a Zirbana SDK, keep its packages from the [private bundle](../../README.md#01-start) in the captured project. The [TypeScript](../../sdks/typescript/zirbana/README.md), [Python](../../sdks/python/zirbana/README.md) and [.NET](../../sdks/dotnet/Zirbana.Engine/README.md) guides use local tarballs, wheels and NuGet packages. Include the Linux packages for each deployment architecture even when developing on macOS. Git must not ignore them, as `dotnet new gitignore` does with `*.nupkg`: [capture](#02-capture) leaves out ignored files.

| [INDEX] | [SOURCE] | [WORKSPACE_MARKER]                                               | [DEFAULT_BUILD]                  |
| :-----: | :------- | :--------------------------------------------------------------- | :------------------------------- |
|  [01]   | `node`   | `pnpm-lock.yaml`, `bun.lock`, `yarn.lock` or `package-lock.json` | Run available `build` scripts    |
|  [02]   | `python` | `uv.lock`, `poetry.lock`, `pylock.toml` or `requirements.txt`    | Install in a virtual environment |
|  [03]   | `dotnet` | `global.json`, optional                                          | Self-contained `dotnet publish`  |
|  [04]   | `rust`   | `Cargo.lock`                                                     | `cargo install --locked`         |

Node and .NET select from the engine's [pinned images](../../crates/containers/build/images.toml). With no version requirement, Node takes the newest release, which can be a prerelease, and .NET the SDK of the project's target framework. Without a pinned SDK for that framework, .NET takes the newest. If none satisfies a request, change it or supply your own images.

Node reads `engines.node` or `devEngines.runtime` from the app and falls back to the workspace root. Pin pnpm, Bun or Yarn in the root's `packageManager`. When present, `devEngines.packageManager` takes precedence and needs an exact version or a matching release recorded by pnpm in its lockfile. npm can use the builder's version. The engine installs the pinned pnpm itself, so its lockfile need not record it. The engine uses `node_modules` even for Plug'n'Play projects.

Both formats of `pnpm-lock.yaml` lead to the same build, the one of pnpm 9 to 12 and the one of pnpm 13. Some releases of a package manager lack what a build needs from them:
- For pnpm 10 to 12.1, set `injectWorkspacePackages: true` in `pnpm-workspace.yaml`, or they refuse to package a workspace member
- Bun before 1.4 has neither `bun prune` nor a selection of packages by their dependencies
- Bun before 1.4.4 leaves a folder that an app names with `file:` as the install found it, without its sources
- Lockfiles of Yarn 1 and [Yarn 6](#05-not_built) are refused

Node builds run the `build` scripts of local dependencies, each after those it depends on, and then the one of the app. The order comes from the lockfile, also through a package without such a script, and packages that do not need each other build at the same time. With npm, folders named with `file:` count as well, as npm installs their dependencies too. A script that fails ends the build before the app's own. For a pnpm member, set `includeWorkspaceRoot: true` when a build uses tools declared at the root, such as `tsc`. This installs root dependencies and builds their local packages before the app. An app at the root already includes them. npm, Bun and Yarn install root dependencies by default.

Keep the app and local dependencies in the workspace lockfile. The build follows the lockfile from the app and the root dependencies it installs, also through packages of a registry. A local package that an override puts below one of those comes with it. Yarn writes dependencies into its lockfile as each package states them, so the build also reads `resolutions` of the root and the catalogs of `.yarnrc.yml`. A folder that a Yarn app names with `file:` belongs to the install, as the lockfile has a hash of its content. Third-party packages are installed once, from the lockfile and manifests without their `scripts`, before any source is there. A second step links local packages and runs the install scripts of your own ones. A package whose own install script reads your project finds nothing, as with `@prisma/client` up to version 6. Run such a generator in a script of the project, such as `"postinstall": "prisma generate"`. Relative paths such as `../ui` start at the folder of the declaring `package.json`. Missing or malformed member manifests block discovery for apps that need them. Other members can still build if the root manifest is usable.

Python recipes use uv to select and install an interpreter. State the version in `.python-version`, at the project or above it, or as a requirement in `pyproject.toml`. A `pylock.toml` can also supply `requires-python`. In each folder, discovery considers `requirements.txt` only when no recognized Python lockfile is there. Supply hashes for those requirements.

`uv.lock` selects the app and its local dependencies for `uv sync`. Capture includes their local wheels and the local folders that `find-links` names in `uv.toml` or in `[tool.uv]` of a `pyproject.toml`, at the lockfile or above it.

uv also installs from `pylock.toml` and hashed requirements. Then it installs the local folders `pylock.toml` names, and the app itself if `pyproject.toml` declares `[build-system]`. uv reads no settings of pip, so the engine refuses a `pip.conf` that names an index and a variable such as `PIP_INDEX_URL`. State the index in `uv.toml`, and its login as the [secrets](#03-build) `UV_INDEX_ACME_USERNAME` and `UV_INDEX_ACME_PASSWORD` for an index `acme`. A `poetry.lock` is synced by Poetry, with the main group alone. It installs the project and the folders it names editable, as the image has their sources. These recipes capture the folder that contains the lockfile or requirements. Capture also follows local paths in `poetry.lock` and `pylock.toml`. `requirements.txt` can name other files of requirements or constraints, archives and `--find-links` folders in the definition's tree. A local folder has no hash, so use a lockfile for those.

.NET reads `sdk.version` and `rollForward` from `global.json`. A version without a policy allows patches in its feature band. Where they allow more than one SDK, the build takes the one of the project's target framework. Without `global.json`, the build runs from the definition's folder. MSBuild evaluates the project graph in the configuration it builds to identify referenced projects, imports, linked files and Native AOT builds. Capture leaves out `Properties/launchSettings.json` and the folders NuGet restores into, such as `obj`.

Keep local NuGet feeds inside the definition's tree. MSBuild evaluation receives the working tree's `.nupkg` files before the engine selects packages for the default recipe. For each project in the graph, the engine includes packages from its local restore sources and applies `packageSourceMapping` by package ID when enabled. Capture also keeps `.nupkg` files that the project declares as MSBuild items or copies to the build or publish output, even outside those feeds. Capture can include other versions and unused packages from the same feed.

Use `packages.lock.json` to record dependency versions. The restore then takes these and no others, and fails when a project no longer matches its file. Images need packages for their platform, so state `linux-x64` and `linux-arm64` in the `RuntimeIdentifiers` of these projects before you write the file. NuGet otherwise refuses the release with `NU1004` and names the platforms of the project and of the file. With Native AOT, trimming, ReadyToRun or a single file, state the platform of each computer that writes the file too, such as `osx-arm64`, as the SDK adds it there. `packages.<project>.lock.json` and the file that `NuGetLockFilePath` names count as well. Restored packages are a layer, so a builder that never built the app takes them from a [shared cache](#04-delivery) until a project file or a setting changes.

Rust uses the builder's toolchain unless `rust-toolchain.toml` or `rust-toolchain` selects one. The manifests and the lockfile identify workspace members and local dependencies, also those that a `[patch]` of the workspace or of a `.cargo/config.toml` names by their path. A local package of the lockfile that no manifest leads to is refused. Set `bin` to install a single executable. Omit it to install all binaries and state an `entry` for each process.

Crates from a registry or Git are compiled in a step of their own, which reads manifests, `Cargo.lock` and an empty program for each target. Its result is a layer with these crates alone, so a builder that never built the app takes it from a [shared cache](#04-delivery) and compiles the app's own crates. Edits of source leave the layer alone. Edits of a manifest or lockfile, and new programs or libraries, make a new one. It then compiles only what changed on a builder that has the former crates, while the app's own crates are compiled again.

Variables from [`env`](#03-build) that start with `CARGO_` or `RUST`, such as `RUSTFLAGS`, hold for that step too. It runs without the others, as one that names the commit would compile every crate again. A crate that needs one of them, or a local crate that `[patch]` puts in the place of its dependency, is compiled with the app's own crates. So a crate that does not compile fails the build of the app, whose output says why. A `build` of your own has no such step and compiles all crates on a new builder.

### [01.1]-[IMAGE_CONTENTS]

| [INDEX] | [SOURCE]                   | [FILES_IN_THE_IMAGE]                                         | [DEFAULT_PROCESS_ENTRY]  |
| :-----: | :------------------------- | :----------------------------------------------------------- | :----------------------- |
|  [01]   | Node with pnpm             | Package and production dependencies in the project folder    | `npm start`              |
|  [02]   | Node with npm, Bun or Yarn | Workspace files and production dependencies                  | `npm start`              |
|  [03]   | Python with uv             | Python and `/venv`, plus the folder of an unpackaged project | Supply `entry`           |
|  [04]   | Python, other lockfiles    | Python, `/venv` and sources                                  | Supply `entry`           |
|  [05]   | .NET                       | Published program with its runtime in the project folder     | `./Api` for `Api.csproj` |
|  [06]   | Rust                       | Installed executables in `/usr/local/bin`                    | Selected `bin`           |
|  [07]   | `files`                    | Served folder in `/public`                                   | File server              |

`/app` stands for the definition's folder, and a process starts in its project's folder there, such as `/app/apps/web`. Paths of volumes and entries therefore mean the same in a release and under `up`.

`files('public')` serves every captured file in `public`. Keep the definition and private packages outside that folder. [`zirbana init --app public`](development.md#031-initialization) discovers it when it contains `index.html` and no Dockerfile.

`files('dist', node('apps/docs'))` builds first and serves `apps/docs/dist`. Output paths start at the source project, or at the publish output for a default .NET build. File servers use their image command and serve on port 8787 by default. See [app access](definition.md#06-app_access) for values they publish at runtime.

### [01.2]-[BUILD_OPTIONS]

`build` replaces the build command and runs at the workspace root. Supply an argument list, such as `build: ['pnpm', 'run', 'bundle']`. Use `['sh', '-c', '<script>']` for shell syntax. The recipe keeps its dependency discovery, install and packaging steps.

`inputs` names files and folders the build reads besides the app and its local packages, such as `inputs: ['schemas']`. State them where a build script reads outside its package, also with the default build. With them, a `build` of your own reads the app, its local packages and these. Without them, it reads the whole project.

When a Python app has a `build`, the command finds what it finds under [`up`](#014-development): the app's local packages, editable, and the group `dev`. After it, a release packages the local ones with the files the command wrote into them. It also returns to the packages of the lockfile without `dev`, so whatever else the command installed is gone. Files it wrote into an installed package stay, such as those of `prisma generate`.

For a custom Python, Rust or .NET command, leave output in the project folder, which the image takes, and set each process's `entry`. Use `dotnet publish --self-contained` when the runtime image supplies only native dependencies.

Use `images: { builder, runtime }` to replace both base images with images pinned by digest. Supply tools the recipe invokes in the builder and libraries the program needs in its runtime. For `files`, a custom runtime must itself serve `/public`.

`packages.builder` and `packages.runtime` install Debian packages in their respective stages. For example, `packages: { runtime: ['ffmpeg'] }` adds `ffmpeg` to the app image. Each selected base needs `apt-get` and permission to install packages. A static site with runtime packages needs a custom Debian-based file server.

### [01.3]-[DOCKERFILE]

`dockerfile(path, { context, target, env, secrets })` uses an existing recipe. Context defaults to the Dockerfile's folder and target to its final stage. In the opening example, `COPY` sees the project root and BuildKit builds the `server` stage. `env` supplies values for declared `ARG` instructions and `secrets` the mounts of `RUN --mount=type=secret`, as [below](#03-build). `contexts` gives names to more that `FROM` and `COPY --from` read: a folder with a `.dockerignore` of its own, an image by digest, or the image of another app, as in `contexts: { ui: { app: web } }`. That app is built with the one that reads it, from its own files, arguments and secrets, for the same platform. Its files are part of the capture, so an edit of either builds the image again. It need not run in the environment. Apps in one build cannot mount different values under one secret ID. Without a process `entry`, the image command runs. Apps from a Dockerfile or an existing image read connection variables directly.

### [01.4]-[DEVELOPMENT]

Under `up`, the image of an app holds its toolchain and dependencies. The files of the app come into the container beside them, so an edit of a source file builds no image.

- Node runs from the workspace with its development dependencies, and an edit packs the sources
- BuildKit first runs what the project has of `build` and install scripts, `file:` dependencies and local packages with a `bin`
- Steps that fail leave the running version alone
- With a `develop` command, the app's own `build` is left to it, and those of the local packages it uses still run
- Python has third-party packages in the image, with the group `dev`. Local ones are editable, so an edit of a module packs the sources alone
- Edited manifests and build scripts, new packages beside the others and C, Cython or Rust source install local packages again
- `build` commands of a Python app start from these installed packages at each edit
- State what else their install reads in [`tool.uv.cache-keys`](https://docs.astral.sh/uv/reference/settings/#cache-keys), with any lockfile
- Files outside the packages belong into [`inputs`](#012-build_options), which the install reads unless the app has a `build` command
- `requirements.txt` has no groups, so list there what a `develop` command needs
- `['uvicorn', 'shop.main:app', '--reload']` works as it is, also behind `uv run` or `poetry run`
- Give uvicorn a `--reload-dir` for each local package outside the project's folder
- .NET publishes a `Debug` build without Native AOT, trimming or a single file. MSBuild compiles the projects an edit reaches
- Analyzers wait for the release, unless the project treats warnings as errors
- .NET images have the runtime of the target framework, so an edit moves the app's own files alone. Without it in the SDK, the app brings its own
- Rust installs with Cargo's `dev` profile and compiles the crates an edit reaches. Backtraces name files and lines
- For variables in a debugger, state `debug = "full"` in the `[profile.dev]` of the project
- Local crates of a Rust app come along, as libraries such as `rust-embed` read their folders at run time in this profile
- With a `develop` command, .NET and Rust get the toolchain, the downloaded packages and the sources
- For Rust, these are the sources of the whole workspace, so `cargo check --workspace` and `bacon` see each crate
- `['dotnet', 'watch']` works as it is. It runs a web app in the `Development` environment
- Supply a watcher for Cargo, such as `bacon`, with `images.builder`
- `files` keeps one file server and exchanges the folder
- Edits of a lockfile, a setting of the package manager or a dependency in a manifest build the image again. Edits of `scripts` leave it alone

For a Dockerfile, `develop` states which folders or files go into the container, by their place there, and the stage to run them in. Without it each edit builds the image.

```ts
const api = app('api', dockerfile('api/Dockerfile', { context: '.', target: 'server', develop: { target: 'dev', sync: { api: '/srv/api' } } }));
```

Docker builds that image without those files, so its `COPY api /srv/api` copies an empty folder. What a step of the needed stages names itself inside such a folder stays in the build, such as `COPY api/go.mod api/go.sum ./`, a `prisma` folder or the source of a bind mount. So does whatever a known package manager reads to install. An edit of those builds the image again.

Paths can hold variables, as in `COPY $SCHEMA /schema`, and a base image can copy files itself through `ONBUILD`. BuildKit says what the steps read, without running one. `up` asks it once for each state of the Dockerfile, its `env`, target and contexts, and keeps the answer on your computer for all checkouts. While the engine has the image, `up` then starts without a network. If BuildKit cannot answer, `up` says why, and the other apps go on. With `sync` for a folder and one inside it, the files of the inner one go to both places.

Kept answers miss what a base image adds later. When its tag moves to an image with another `ONBUILD` that copies files, the next build of your image can fail at that copy. Any change of the Dockerfile asks BuildKit again.

Each release of the engine asks once more too. Started without a network right after an upgrade, `up` refuses an app whose Dockerfile has `sync` until BuildKit has answered once.

## [02]-[CAPTURE]

Capture selects build inputs from a snapshot of the working tree. In Git, the snapshot includes staged changes, unstaged changes and untracked files allowed by ignore rules. Capture leaves the branch and index alone. Tracked or unignored `.env` files can enter both the capture and the image. Jujutsu checkouts use `jj` and its Git store. Folders outside version control work too.

[Named runs](releases.md#03-interruption) archive the readable working tree in state at submission. Selecting one app or excluding files with `.dockerignore` leaves the archive scope unchanged. Archive metadata records unavailable paths and the reason for each refusal. Workers use that archive even after you edit the checkout. After fixing a missing input, submit a new run.

Generated recipes take project files, reachable workspace sources, manifests and build configuration. Node, uv and Cargo can omit source files of unrelated members even when the app occupies the workspace root. Member manifests can still affect the build. A custom `build` without [`inputs`](#012-build_options) captures the whole project, as nothing says which shared files its script reads. Every edit in that tree then builds the app again, during `up` too. With `inputs`, capture takes the inferred inputs and the files and folders you name, also inside a member the app does not use. The engine adds [generated readers](definition.md#06-app_access) even when Git ignores them.

Dockerfile builds read the recipe and any applicable ignore file. An adjacent `<Dockerfile>.dockerignore` replaces `.dockerignore` in the context root. Capture applies these rules before hashing and publication. Unreadable files excluded from the context do not block capture. Ignore rules cannot restore files absent from the working tree selection.

Submodules and other repositories inside the project are captured as they are on disk, with their uncommitted work and by their own ignore rules, also where `.gitmodules` tells Git to ignore their changes. Resolve conflicts, fetch Git LFS contents and initialize submodules the capture needs. Unreadable inputs block capture for each app that selects them. Failure to open the working tree can block all captures.

### [02.1]-[IDENTITY]

[Capture digests](../../crates/containers/build/README.md#012-digest) identify inputs across commits and checkouts. The digest covers selected files, generated recipe or Dockerfile, target stage, resolved arguments, IDs of secret mounts and labels. Platforms are no part of it, so a release that loses its image is built again from its own files for whatever machines it needs then. New resource or setting keys can change a generated reader. Changing a runtime value alone leaves that reader unchanged. Different engine releases can select different base images or steps.

One capture can produce different image digests when a build downloads unpinned packages. Base images by tag, remote files, Git repositories and the frontend of `# syntax` in a Dockerfile are settled in the plan: it asks a builder what each of them is now, the graph holds the answer with the capture, and the build takes these and no others. The release records them too. While the files of an app stay the same, its next plans keep what the serving release was built from, so a base image that is published again restarts nothing, and a lost image is built from the base images of its release. Without a builder, the registry answers for images named in full. What only a builder can say is decided during `apply`, and the plan names it.

### [02.2]-[PLANNING]

For Node apps with a TypeScript or JavaScript project configuration, install TypeScript 7.1 or later in the app or its workspace on the runner. [Reader discovery](../typescript/TypeScript.md#09-compiler_api) runs before the image installs dependencies.

For archived runs, the worker can link its installed `node_modules` into the temporary discovery folder. From the app folder up to the definition folder, each link requires a byte-for-byte match between that folder's local and archived `package.json`. These links stay outside the build context.

MSBuild reads projects in temporary containers during planning. With declared [builders](#03-build), these run on a machine among them or in local Docker. Otherwise the engine chooses an available Docker on an environment machine or uses local Docker. It warns after 30 seconds and allows 10 minutes by default. If Docker is stopped or a target platform is unknown, a plan can bind an app to the whole working tree. Another runner then needs those same files, and an unrelated edit can invalidate that plan. A new source file starts no container, unless a project file names it or finds it through a pattern outside the project.

## [03]-[BUILD]

`builds` in an environment, or in the backend for all of them, names where images are built:

```ts
const builder = machine('builder', ssh('203.0.113.9'));
const production = environment('production', one, builder, { builds: { builders: ['local', { machine: builder }], cache: 'ghcr.io/acme/shop-cache' } });
```

| [INDEX] | [BUILDER]                                | [WHERE_IT_BUILDS]                                                           |
| :-----: | :--------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | `local`                                  | Docker of the computer that deploys, such as a CI runner                    |
|  [02]   | `machine`                                | Docker of a machine, which runs no workload that `place` does not put there |
|  [03]   | `buildkit: { endpoint: 'tcp://…', tls }` | BuildKit server the computer that deploys reaches                           |

Each platform goes to the first builder that runs it without emulation. Plain static files and .NET builds without Native AOT compile on a builder of another platform when there is none, and any other app takes a builder that emulates the platform. Without `builders`, images are built in Docker on the machines that run the app, where builds share CPU and memory with serving processes.

Builders can also be servers that stand only while images are built. With `const arm = machinePool('arm', capacity, 1)` and `builds: { builders: [{ machine: arm }] }`, `apply` orders the server before it takes its claim on the environment, builds on it and gives it back, also after a build that failed. The plan names the pool and the apps, and `apply` orders nothing when a registry has every image. In an environment with a mesh, the server joins it, so `apply` orders the server first and plans again with it. Without a controller, a saved or approved plan is [refused before the order](#05-not_built), as nobody reviewed that member. With one, the first run of such a plan orders the server and asks for a new plan, which then builds on it. One deployment at a time builds on a server, and another one waits for it or orders the next one up to the limit of the pool. With a [controller](releases.md#041-controllers), the server stays for the `stabilization` of its pool, so that the next deployment finds its layers. When the computer of a deployment dies, the controller gives its server back, and without one the next `apply` does, also when it builds nothing.

Plans look for a finished image first and then ask no builder: in the registry, or without one on the machines that serve the same files already. With a build to do, the plan opens each declared builder and reads what platforms it offers. A builder that does not answer fails the plan, and the next one never takes its place. The same holds when no builder can make a platform. A machine that this deployment orders or prepares builds as soon as its Docker runs. Each builder is opened once for a run. Use `-v` to follow build output.

Under `artifacts`, a plan says for each app where its image comes from:

| [INDEX] | [CASE]     | [IMAGE]                                                                                    |
| :-----: | :--------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `image`    | Finished, in the registry of the environment                                               |
|  [02]   | `build`    | Built from the capture it names, with the declared builder of each platform                |
|  [03]   | `transfer` | Held by machines, of a release that comes back or an unchanged app without a registry      |
|  [04]   | `copy`     | Copied from the repository of the environment that tested it                               |
|  [05]   | `open`     | Decided during `apply`, with the reason, such as a machine whose platform nobody knows yet |

For a `build`, the plan also states each outside input with its digest and the one of the serving release. For a `transfer`, it names the machine that sends the image, where one does.

`tls.credential` is the prefix of the supplier secrets `<prefix>_CERTIFICATE` and `<prefix>_KEY`, with which the engine proves its identity to a BuildKit server. `tls.authority` names the authority that signed the certificate of the server.

`env` supplies build arguments and `secrets` private values. Both take the same [values](definition.md#041-program_values) as the `env` of a program. The build receives no other variables from your shell.

Generated recipes set arguments from the build command onward, so earlier dependency steps run without them. Those that Cargo reads are the exception. Everyone who can read an image can read its arguments. Compilation therefore refuses a private value in `env`, also as part of a join, and points to `secrets`. Builders refuse it earlier where its type shows it, as with `db.password` or a setting that holds a secret. Compilation finds the rest, such as a credential in a Python template or in `Json` of C#.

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

MSBuild receives the secrets by the ID of their mount during C# reader discovery and .NET project graph evaluation so it can obtain a project SDK from a private feed. The graph evaluator skips its persistent cache when the app declares secrets. `generate` and [`exec`](development.md#04-commands) read build secrets for MSBuild alone, to discover the project and to restore the packages of a [gRPC client](definition.md#063-typed_clients).

Compilation refuses a name used in both `env` and `secrets`. The digest includes the IDs of secret mounts and excludes their values. Changing a private value alone leaves an existing image eligible for reuse when the selected inputs stay the same. The engine reserves `BUILDPLATFORM`, `TARGETARCH`, `TARGETPLATFORM` and `SOURCE_DATE_EPOCH`.

Keep credentials out of command output, cached files and image contents. In BuildKit logs, the engine masks literal values of declared build secrets but can miss encoded values. Capture preserves literal values in source files such as `.npmrc` and `NuGet.Config`.

`cache` names folders relative to the definition, such as `apps/web/.next/cache`. On one Docker engine, matching builds of the same backend can share them across checkouts and environments. One build writes each folder at a time. Contents stay outside the image, so keep outputs elsewhere. Docker controls eviction.

## [04]-[DELIVERY]

`registry` names one repository for app images. An environment can override the backend's repository. Machines must reach the same registry name as the runner.

[Requests to a registry](../../crates/containers/registry/README.md#03-sign_in) start anonymously. The client looks for a login when the registry denies or rate-limits one. A registry can hide a private repository behind a 404 response and make an image appear absent.

With inherited credentials, use `docker login` or supply Docker's `config.json` as `DOCKER_AUTH_CONFIG`. For a registry over HTTP, [write the login by hand](../../crates/containers/registry/README.md#03-sign_in), as `docker login` refuses it. A declared supplier secret source can provide `DOCKER_AUTH_CONFIG`. Machines use the runner's credentials for private pulls.

Registry connections use HTTPS by default except on localhost and IPv4 loopback. Configure `registries` on the backend by host, including a port when the image name uses one. State `'http'` for plain HTTP or `{ authority: pem }` for a private authority on that host. A registry over HTTP can name a token service over HTTP at another address, and an encrypted one only an encrypted service. `plan` names affected machines and `apply` [configures their Docker](machines.md#03-host_changes). On your computer, `up`, `exec`, local `apply` and a deployment with the builder `local` [configure Docker](development.md#06-docker) the same way. Removing a declaration leaves the setting in place.

| [INDEX] | [TAG]                                   | [CONTENT]                                                     |
| :-----: | :-------------------------------------- | :------------------------------------------------------------ |
|  [01]   | `<digest>-capture`                      | Source files, recipe and arguments, once for all environments |
|  [02]   | `<digest>-linux-amd64`                  | App image for one platform with provenance                    |
|  [03]   | `<digest of the capture and platforms>` | App image index for more than one platform, with provenance   |

Anyone who can pull from the repository can read captured source and public arguments. Saving a [plan](releases.md#01-plans) with `--out` can publish a capture before any build. Another runner can use `apply --plan` without the author's app files when the registry holds that capture or its image. It still needs the reviewed definition, schema inputs, engine version, state and credentials.

Each set of platforms has a tag of its own. In one repository, production on amd64 reuses the amd64 image from staging on amd64 and arm64, and neither environment moves or narrows the image of the other. The engine names an image once its capture is stored, and an index after all platforms succeed. Retry an interrupted build to reuse completed platforms. To republish unchanged inputs, remove the index and relevant platform tags. Docker can still reuse cached steps.

New layers are packed with zstd. They are a tenth smaller than with gzip and unpack about six times faster, so a machine starts an app sooner. Docker unpacks them since release 23 and containerd since 1.5. Layers of a base image stay as its publisher packed them.

Without a registry, Docker retains the image on its builder. Other machines receive the platforms they run through a temporary archive on the runner, with the same digest and provenance. SSH forwarding lets them fetch only missing layers. Otherwise they receive the full archive. Local `up` keeps builds in Docker under the [session lifecycle](development.md#02-what_stays).

`builds.cache` names a repository in which builders keep finished steps for each other. An empty runner then runs only the steps whose inputs changed. Each app has a tag there for its backend, its environment and each platform, and a build reads those of the other declared environments too. The tag of a preview is read by that preview alone. The cache can contain source files.

[`zirbana promote`](releases.md#021-promotion) copies the image one environment tested into the repository of another, with its capture, provenance and recorded inputs, and builds nothing. It gets the tag for all its platforms there and the one for each of them, so a later `apply` for fewer platforms finds the tested digest. Machines pull it from the repository of their own environment. The plan reads both repositories and writes to none. It refuses an app whose build arguments, or those of an app it reads as a context, differ in the target, by name, one without an image for a platform of the target, and a target without a `registry`.

Rust callers can add a stream of their own to the builders of an image, also of one for Docker without a registry. `Capture::promote` copies an image with its capture to another repository, and `Capture::retained` says what a cleanup has to keep for the images in use.

### [04.1]-[RETENTION]

Images and captures stay in the registry until somebody removes them. `zirbana images` shows for each repository which images are needed, by which environment and why, and what nothing needs. `zirbana images --apply` removes the latter.

| [INDEX] | [NEED]                                                        | [ENDS]                                                       |
| :-----: | :------------------------------------------------------------ | :----------------------------------------------------------- |
|  [01]   | Release that is current, rolls out or has copies that run     | Another release replaced it, and its last copy is gone       |
|  [02]   | Release that a [rollback](releases.md#05-rollback) returns to | Later release took its place                                 |
|  [03]   | Release whose open jobs only its own workers can finish       | Those jobs are done                                          |
|  [04]   | [Plan](releases.md#01-plans) saved with `--out`               | It was applied, or its environment changed and it is refused |
|  [05]   | Definition that names the image by digest or tag              | Declaration names another one                                |
|  [06]   | [Archive](backup-and-movement.md) that was made with it       | Archive is gone                                              |

Each of these images stays with its platforms, its attestations and its capture. A saved plan keeps the captures it was reviewed with, the image a [promotion](releases.md#021-promotion) copies, also in the repository of the other environment, and the releases a rollback returns to. Older releases that `rollback --to` could still reach lose their images with `--apply`.

Images carry the name of their backend in the label `zirbana.backend`. Those without it stay, as somebody else made them, and the report counts them. In an environment with `backup` and a `registry`, `apply` copies the images of its PostgreSQL, Valkey and Redis servers into that registry, under the name of the backend and their digest. Machines pull such an image from its publisher and, when that fails, from the copy. So a server starts on another machine also while its publisher is out of reach or after it removed the image. Archives name the image they were made with, and `backup test` and the loading of sanitized archives find it there too. A copy stays until no archive names it and the engine runs a newer one.

In the repository of `builds.cache`, the steps of apps and environments that no longer exist, or that keep theirs in another repository now, leave too.

`--apply` removes nothing as long as one of these holds, and the report names each:
- Somebody deploys to an environment or saves a plan for it, which can need images that no state names yet
- Nobody can read the state of an environment or preview, or the archives of an environment
- Its state is in files of one computer, and another computer can hold one too. Give the backend a [shared store](definition.md#05-stores)

Repositories with a tag that cannot be read keep everything, while the others are cleaned. During a removal, deployments are refused and `--out` waits. Failovers, drains and scaling go on, as they need no other image than the ones in the state. An `apply` that planned with an image nothing needed, right before it was removed, fails to pull it and builds it when you repeat it. Another backend that runs an image of this one by its digest is not asked, so copy such an image to a repository of its own.

Registries have to [accept deletions](../../crates/containers/registry/README.md#04-remove). Most of them list no image without a tag, and collect those themselves.

## [05]-[NOT_BUILT]

- Declare a single temporary builder in a form of its own. A machine pool already has the limit, the price and the removal of such a server
- Build on an ordered server from a saved or approved plan behind a [mesh](networks.md#042-meshes). Its review must state the member that joins
- Let hosted compute pull from a separately selected registry so changing suppliers leaves image storage with its owner
- Remove images without a person. A declaration must say who reads the state of every environment and deletes from a repository they share
- Build an app of Yarn 6. Its lockfile leaves workspace packages to their manifests, which the build has to find by the patterns in `workspaces`
- Install Yarn 6, which npm offers as a package for each platform, where every other package manager is one for all
