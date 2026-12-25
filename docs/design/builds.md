# [BUILDS]

`up`, and `apply` to a named environment, build the image of each app from the files of your checkout. A definition names the project, and the engine derives the build steps from its lockfile and manifests. It reads no Dockerfile.

```ts
import { app, backend, environment, files, image, machine, node, python, ssh } from 'zirbana';

const web = app('web', node('./apps/web', { env: { PUBLIC_API: 'https://api.acme.dev' } }));
const docs = app('docs', files('dist', node('./apps/docs')));
const ingest = app('ingest', python('./services/ingest'), { processes: { serve: { entry: ['ingest'] } } });
const mail = app('mail', image('ghcr.io/acme/mail@sha256:ccf2d666ffe5f8ef2ec96bc40f07757605998c04b78f7d8fdb98a584dd4f5717'));

const production = environment('production', machine('one', ssh({ host: '203.0.113.7' })));

export default backend('shop', web, docs, ingest, mail, production, { registry: 'ghcr.io/acme/shop' });
```

Named environments build on their own machines, and `up` on the Docker of this computer. [zirbana-build](../../crates/containers/build/README.md) and [zirbana-registry](../../crates/containers/registry/README.md) offer the same operations to Rust programs without a Zirbana project.

## [01]-[SOURCES]

Paths start at the folder of the definition, which has to hold the lockfile too. The nearest lockfile at or above the project decides the workspace and the package manager. A project without one is refused, except in .NET.

| [INDEX] | [SOURCE] | [LOCKFILE]                                                       | [VERSION]                            |
| :-----: | :------- | :--------------------------------------------------------------- | :----------------------------------- |
|  [01]   | `node`   | `pnpm-lock.yaml`, `bun.lock`, `yarn.lock` or `package-lock.json` | `engines.node`, `devEngines.runtime` |
|  [02]   | `python` | `uv.lock`                                                        | `.python-version`, `pyproject.toml`  |
|  [03]   | `dotnet` | `packages.lock.json`, optional                                   | `global.json`                        |
|  [04]   | `rust`   | `Cargo.lock`                                                     | `rust-toolchain.toml`                |
|  [05]   | `files`  | None, or that of the project which produces them                 | None                                 |
|  [06]   | `image`  | None                                                             | Digest in the reference              |

Node and .NET SDK versions come from the [images pinned in the engine](../../crates/containers/build/images.toml), and a range that none of them satisfies is refused. Without a range the newest one is taken, which can be a prerelease, so state `engines.node`. The engine installs the Python version and the Rust toolchain a project asks for. pnpm, Bun and Yarn need their exact version in `packageManager`. Yarn 1 is refused.

By default, the build runs the `build` script of a Node project and of each workspace package it uses, `uv sync`, `dotnet publish` or `cargo install`. On top of a pinned base image, the app's image holds:

| [INDEX] | [SOURCE]                 | [IMAGE]                                                              | [DEFAULT_ENTRY]              |
| :-----: | :----------------------- | :------------------------------------------------------------------- | :--------------------------- |
|  [01]   | `node` with pnpm         | Files of the package and its production dependencies in `/app`       | `npm start`                  |
|  [02]   | `node` with npm or other | Captured part of the workspace in `/app`, production dependencies    | `npm start`                  |
|  [03]   | `python`                 | Virtual environment, and the project in `/app` if it is no package   | None, state `entry`          |
|  [04]   | `dotnet`                 | Published output in `/app` with its own runtime                      | None, state `entry`          |
|  [05]   | `rust`                   | Executables of the crate in `/usr/local/bin`, or the one `bin` names | Program that `bin` names     |
|  [06]   | `files`                  | Served folder alone                                                  | File server, with no `entry` |

With `files('dist', node('./apps/docs'))`, `dist` lies in the built project. System packages beyond those of the base image cannot be added. An app that needs some, such as `ffmpeg`, is built elsewhere and named with `image(...)`. Machines pull such an image from its own registry.

`build` replaces the default build command. It is a list of words without a shell, so wrap a script in `['sh', '-c', '...']`. It runs in the folder of the lockfile, for .NET in that of `global.json`. For .NET and Rust, the project folder then becomes `/app`, so leave the result there. The .NET image holds no runtime, so publish with `--self-contained`.

## [02]-[CAPTURE]

Builds read a capture, a copy of the files taken once per command. Edits made while `apply` runs do not reach it, and your branch, index and files stay as they are.

- Uncommitted changes and untracked files are included. An untracked `.env` ends in the capture and often in the image, unless an ignore rule names it
- Ignored files are absent, except the [generated readers](definition.md#06-app_access), which the engine adds
- Submodules contribute the files of their checked-out commit, and Git LFS files their content
- Jujutsu checkouts and folders outside version control work too

Captures hold the project, the workspace packages it depends on, and the manifests and configuration at the workspace root. Another file, such as one in a shared `assets` folder at the root, is missing during the build. State `build` to capture the whole checkout, after which every change in the repository builds the app again.

Each capture has a digest that names its build, and `plan` prints it. It covers the files with their paths and modes, `env`, `build`, `cache` and `bin`, the steps and base images of the engine, and the platforms of its machines. For Rust apps and apps with `cache`, it also covers the name of the backend. Another commit with the same files builds nothing. These changes build again:
- Edits in the project or in a package it uses, and new keys in `resources` or `settings`. New values of settings build nothing
- Machines that add a platform to the app
- Engine releases with other base images or steps

Without `packages.lock.json`, repeated builds of one .NET capture can restore different package versions, as the digest covers the files alone.

.NET and Rust projects are read by their own tools while planning, in a temporary container on a machine of the environment, which downloads the builder image for it. When no machine answers, the Docker of this computer does the work. Without either, the plan binds the app to the whole checkout. Any edit then makes a saved plan stale, and a runner needs the same files to apply it.

## [03]-[BUILD]

Each platform is built on a machine that runs the app and has that platform, the first one by name. Nothing is emulated, and no other builder can be selected. Builds use the BuildKit inside the machine's Docker, as many at once as it has processors, and take processor time and memory from the apps running there. To keep that load away, build the image elsewhere and declare it with `image(...)`.

`env` gives variables to the build command, and not to the installation of dependencies before it. Its values are literal text, the same in every environment, and absent when the app runs. Put no secret there, as the capture in the registry shows each value to its readers. Values that differ between environments belong in `settings`. `BUILDPLATFORM`, `TARGETARCH` and `TARGETPLATFORM` are refused, as BuildKit sets them.

Dependencies install without credentials. Definitions have no field for the token of a private package registry, and variables of your shell do not reach the build. Packages from folders and archives in the checkout work. Tokens committed in `.npmrc` or `NuGet.Config` work as well, but they are part of the capture, which a `registry` publishes.

Repeated builds reuse the steps whose files did not change, and share downloaded packages. `cache` keeps folders between builds of the app, such as `apps/web/.next/cache`, with one build at a time writing to them. On one Docker, all environments and checkouts of a backend share these folders, and the compiled crates of a Rust app too. Their content is not part of the image, so never name the output folder. Docker holds all of this in its build cache and removes old entries by its own rules. Zirbana does not clear it.

## [04]-[DELIVERY]

`registry` on the backend or an environment names one repository for the images of all apps. Sign in as for [other stores](definition.md#05-stores). Machines pull with the credential of the runner and do not store it. They reach the registry under the same name as the runner, over HTTPS unless it is a loopback address.

| [INDEX] | [TAG]                  | [CONTENT]                                                  |
| :-----: | :--------------------- | :--------------------------------------------------------- |
|  [01]   | `<digest>`             | Image for every platform of the app, with its provenance   |
|  [02]   | `<digest>-linux-amd64` | Image of one platform                                      |
|  [03]   | `<digest>-capture`     | Captured source files, build steps and the values of `env` |

`<digest>` is that of the capture. Whoever can pull the image can also read the source it was built from, so keep the repository private for closed code. `plan --out` uploads the captures before anyone approves the plan. Another runner then applies it without your source files, and builds the images that do not exist yet.

Images that the repository holds are not built again. Environments with one repository and the same platforms share it, so production gets the image that staging ran. After a change of `registry`, or when someone deleted the image, the next `apply` publishes it again. To build an unchanged app anew, delete its tags.

Zirbana deletes nothing from a registry. Cleanup rules there must keep the images of the releases you want to go back to.

Without `registry`, the image stays in the Docker of the machine that built it. For other machines of that platform it passes through a temporary file of the runner, and each one fetches the layers it lacks over SSH. On Linux this file lies in `/var/tmp`, as `/tmp` is memory on some distributions. Set `TMPDIR` for another folder. Machines that refuse port forwarding receive the whole image each time.

Machines keep an image while [a release needs it](releases.md#05-rollback). To go back more than one release, declare a `registry`.

Each `up` removes the earlier images of the apps it built and those of apps that left the definition, and `zirbana prune` those of checkouts that are gone.

## [05]-[FAILURES]

Failed builds stop the release of their app. The version that runs keeps running, and other apps continue. Schema changes of the app's databases do not wait for the build and can be applied although it failed. The error names the step and shows the last 64 KiB of its output. Add `-v` to follow the output of every step.

Builds are not retried. Run the same command again, also after a runner died and [its claim](releases.md#04-claims_and_state) expired. Finished steps come from the build cache, and finished platforms from the registry or the machine. Runners that build one capture at the same time end with one image, as far as [a registry can promise it](../../crates/containers/registry/README.md#02-write).

- No lockfile found -> Create it with the package manager, and remove it from the ignore rules
- Version refused -> State a version that the engine pins, or build elsewhere and use `image(...)`
- File holds a Git LFS pointer -> Run `git lfs pull`
- Submodule without a checkout -> Run `git submodule update --init --recursive`
- Nested repository with uncommitted work -> Commit there, as the capture takes its commit
- File missing during the build -> Commit it, or state `build` if it lies outside the project

## [06]-[NOT_BUILT]

- Separate builders are selected per platform and shown in the plan. They stay out of the digest, so changing one builds no app again
- Definitions name the credentials of private packages, and the runner supplies them. `Application.secrets` keeps them out of image and capture
- Hosted compute pulls from the declared `registry`. Selecting a compute supplier selects no registry, as teams choose both independently
