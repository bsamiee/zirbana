# [BUILDS]

App source becomes an image through BuildKit, with no Dockerfile. Images reach every place an app runs, through a registry or without one.

## [01]-[SOURCES]

```ts
const api = app('api', node('./apps/api'));
const shop = app('shop', node('./apps/shop', { output: 'dist', env: { VITE_API_URL: api.url } }));
const mailer = app('mailer', python('./apps/mailer'));
const docs = app('docs', files('./docs'));
const search = app('search', image('docker.io/getmeili/meilisearch:v1'));
```

Source values take `build` (argument list in place of the ecosystem's own build), `output` (folder a file server serves), `env` and `cache` (folders kept between builds).

| [INDEX] | [SOURCE] | [LOCKFILE]                              | [VERSION_FROM]                       | [PACKAGES_FROM]               |
| :-----: | :------- | :-------------------------------------- | :----------------------------------- | :---------------------------- |
|  [01]   | `node`   | Any of pnpm, npm, Yarn, Bun             | `packageManager`, `engines.node`     | Lockfile links                |
|  [02]   | `python` | `uv.lock`, `poetry.lock`, `pylock.toml` | `.python-version`, `requires-python` | `uv export --only-emit-local` |
|  [03]   | `dotnet` | `packages.lock.json`                    | `global.json`                        | MSBuild restore graph         |
|  [04]   | `rust`   | `Cargo.lock`                            | `rust-toolchain.toml`                | Path dependencies             |

- Run images are slim Debian for Node, Python and Rust, `runtime-deps` for .NET and a static file server for `files` and `output`
- Base images are pinned by digest in the engine. An omitted version takes the newest pinned one the manifest allows
- `image` tags resolve to a digest while planning. An image arriving with another digest fails as moved
- Build `env` holds plain text and references. A secret there is refused by name, as bundlers write those values into output
- Commands of a package manager run in a container of its base image. Clients need Git, never an app's toolchain

## [02]-[CAPTURE]

Build input is the working tree as Git would commit it: tracked files as they are on disk, and untracked files no ignore rule matches.

- Input is written as one Git tree object in a store of the engine. No index, branch or stash changes
- Tree IDs hold no time, owner or read order, and a laptop and a CI runner name equal input alike
- Submodules enter as their checkout, and Git LFS paths as their content. Unmerged paths and Jujutsu conflicts are refused
- Folders outside Git are walked under their ignore files, and their image states no revision
- App inputs are every manifest of its workspace, root files of its ecosystem, and source of the app and the packages it depends on
- Apps stating `build` take the whole workspace as input, as a command's reads are unknown
- Plans list each uncommitted file entering a build

## [03]-[SOLVE]

Engines send one LLB definition per platform to `Control.Solve` and serve files, secrets, registry credentials and an SSH agent over `Control.Session` of the same connection. Layers follow this order: base image, root files, member manifests, dependencies, source, app access file, scripts of workspace members, build, package. Node's dependencies come from the lockfile alone, so its member manifests follow the source.

Images build natively on the platform they run on, never under emulation. A machine builds at most as many images at once as it has processors. Where nothing states `services.builder`, a Docker daemon of that platform builds: the client's own, else one on the environment's machines.

| [INDEX] | [BUILDER]               | [REACHED_BY]                                             | [PLATFORMS]      |
| :-----: | :---------------------- | :------------------------------------------------------- | :--------------- |
|  [01]   | Docker Engine           | Socket, or `docker system dial-stdio` over SSH           | Its machine's    |
|  [02]   | `selfHosted.buildkit()` | `moby/buildkit` container on a machine, pod on a cluster | Its host's       |
|  [03]   | `depot.builder()`       | BuildKit over mutual TLS                                 | `amd64`, `arm64` |
|  [04]   | `aws.codeBuild()`       | Privileged job running `buildkitd`                       | `amd64`, `arm64` |
|  [05]   | `google.cloudBuild()`   | Job running `buildkitd`                                  | `amd64`          |

Fargate and Kubernetes run both platforms. Cloud Run, Container Apps and App Platform run `linux/amd64` alone. An environment with no builder of a needed platform is refused, naming the platform.

| [INDEX] | [CACHE]             | [USED_WHERE]                  | [LIMIT]                         |
| :-----: | :------------------ | :---------------------------- | :------------------------------ |
|  [01]   | Builder's own store | Every solve                   | `builder.gc` of `daemon.json`   |
|  [02]   | `registry`          | `services.registry` is stated | Registry's retention            |
|  [03]   | `s3`, `azblob`      | Environment's object store    | Lifecycle rule of its bucket    |
|  [04]   | `gha`               | Job on GitHub Actions         | 10 GB per repository by default |

Folders a build writes and reads again (Cargo's build directory, each `cache` folder) are cache mounts holding one writer at a time, apart per project, workspace root, base image and architecture. Package stores are cache mounts every build of a builder shares, each holding the lock files of its package manager.

Exports use `mode=max` and a key per app. Failed exports report a warning and keep the image.

## [04]-[IDENTITY]

- Build identity is a SHA-256 over the LLB inputs: base digests, tree ID of each path, build `env` values and platform. Equal identity skips the solve
- Image digests decide no rebuild, as equal inputs can give different digests
- `SOURCE_DATE_EPOCH` is the committer time of `HEAD`, and layer timestamps are rewritten to it
- Labels hold `org.opencontainers.image.revision`, the tree ID and the build identity
- Attestations hold SPDX packages and SLSA provenance, stored beside the image as OCI referrers
- Plans name the changed path, pin or value that rebuilds each app. Releases follow only where layers or configuration differ
- Images are named by platform manifest digest. Daemons on a graph driver are refused, naming `containerd-snapshotter`

## [05]-[REGISTRIES]

Environments with machines alone need no registry. The engine serves the image as an OCI layout on the client's loopback, forwards it over the SSH connection, and each machine pulls `127.0.0.1:<port>/<project>/<app>@sha256:<digest>`, taking missing layers alone.

| [INDEX] | [REGISTRY]                                      | [CREDENTIAL]                                | [VALID_FOR]   |
| :-----: | :---------------------------------------------- | :------------------------------------------ | :------------ |
|  [01]   | `selfHosted.zot()`, `selfHosted.distribution()` | User per project, `htpasswd`                | Until rotated |
|  [02]   | `aws.ecr()`                                     | `GetAuthorizationToken`, user `AWS`         | 12 hours      |
|  [03]   | `google.artifactRegistry()`                     | OAuth token, user `oauth2accesstoken`       | 1 hour        |
|  [04]   | `azure.containerRegistry()`                     | Entra token exchanged at `/oauth2/exchange` | 3 hours       |
|  [05]   | `github.containerRegistry()`                    | Job's `GITHUB_TOKEN`, or a personal token   | Job, or token |
|  [06]   | `dockerHub()`, `digitalocean.registry()`        | Access token                                | Until revoked |

- Hosted compute pulls for itself and needs `services.registry`. Cloud Run pulls from Artifact Registry, and public images from Docker Hub and GitHub
- Pulls are anonymous first and signed after a refusal. Docker Hub counts pulls, and a `HEAD` of a manifest is free
- Pushes use `HEAD` per blob, mount blobs the registry holds under another repository, and write the tag last

## [06]-[CHANGES]

| [INDEX] | [EVENT]                        | [EFFECT]                                                                               |
| :-----: | :----------------------------- | :------------------------------------------------------------------------------------- |
|  [01]   | First build                    | Repository is created where the registry needs one, then solve, push and digest record |
|  [02]   | Registry or builder changed    | Kept releases are copied by digest. No image is rebuilt                                |
|  [03]   | Solve fails                    | Failing step's output is printed, its dependents stop, other apps build on             |
|  [04]   | Push interrupted               | Next run repeats `HEAD` per blob and sends missing ones                                |
|  [05]   | App removed                    | Images stay while a retained release names them                                        |
|  [06]   | Release dropped from retention | Its tags, manifests and referrers are deleted, on machines and in the registry         |
