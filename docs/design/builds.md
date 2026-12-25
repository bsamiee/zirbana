# [BUILDS]

BuildKit turns application source into OCI images. File bundles and prebuilt images follow the same release contract. Definitions supply build and packaging choices.

[Build package](../../crates/containers/build/README.md) operations capture a working tree, build each platform on a BuildKit that runs it and publish one index by digest with its provenance and capture. [Registry package](../../crates/containers/registry/README.md) operations copy, join, attach and serve images. Deployment builds on the machines of the environment and puts the image in the declared `registry`, or in the engine of each machine. Python package managers other than uv, app LLB generation and hosted builders belong to the target contract below.

## [01]-[SOURCES]

| [INDEX] | [SOURCE] | [DEPENDENCIES]                 | [TOOLCHAIN]                         |
| :-----: | :------- | :----------------------------- | :---------------------------------- |
|  [01]   | `node`   | Package manager lockfile       | `packageManager`, Node engine range |
|  [02]   | `python` | Project metadata and lockfile  | Python project constraints and pin  |
|  [03]   | `dotnet` | MSBuild graph and restore      | `global.json` and project target    |
|  [04]   | `rust`   | Cargo workspace and lockfile   | `rust-toolchain.toml` and Cargo     |
|  [05]   | `files`  | Declared file tree             | Pinned file server                  |
|  [06]   | `image`  | Registry index or OCI manifest | Image's selected platform manifest  |

Installed releases pin toolchains, base images and the file server. Manifest constraints select from that catalog. An application can state its own builder and runtime images by digest. Pin images to the selected platform digest before release. Index, platform manifest and runtime configuration have distinct identities.

Sources can supply build arguments, package output, public build variables and cache directories. Dependency installation, building and runtime use distinct inputs. Private package access uses ephemeral BuildKit mounts, and a definition records the names of the secrets alone. Public build variables become artifact inputs. The `arguments` of a definition list the values its image embeds, and environments with different values cannot share the image. Generated runtime readers are files of the captured tree. Runtime bindings resolve at release.

## [02]-[CAPTURE]

Capture the working tree once and keep its identity through plan and build. Tracked files contribute their working bytes and mode. Untracked files follow ignore rules. Submodule checkouts and resolved LFS contents contribute their bytes. Unmerged paths stop a capture. A capture leaves the source branch, index and checkout available to the user.

Captures hold one Git tree rooted at the project and an image definition. The definition states the tree, build steps, base images, embedded values, secret names, labels and target platforms. Its digest names the build in a registry. Equal inputs give one digest in every checkout, whichever commit or parent folder holds them. A registry stores the capture as an OCI artifact that refers to the image built from it. A runner that holds either one can fetch the capture and build it without the checkout.

Planning captures each app for the platforms of its machines and names it by that digest. A machine that does not exist yet has the platform its offer states. A change elsewhere in the checkout leaves a saved plan valid. Python, .NET and Rust projects are evaluated in a temporary container on a machine the engine reaches, or on the Docker of this computer. Without either, the app is bound to the whole checkout.

- Scope the capture to the application's inputs, including workspace manifests, inherited configuration and local dependencies
- Resolve npm, pnpm, Yarn, Bun and Python lockfiles, MSBuild imports and Cargo workspace paths under their ecosystem's own rules
- Read dependency graphs through the ecosystem's own tool in a container that ends with the build that started it. MSBuild alone has a network there, as it resolves project SDKs from NuGet
- Run custom commands with declared input paths or the whole workspace. Exclude paths outside the recorded build context
- Files outside version control can build from a filesystem capture. Their provenance records the tree identity without a source revision

## [03]-[SOLVE_AND_CACHE]

BuildKit receives the operation graph and platform, with files and ephemeral credentials in its session. Separate dependency inputs before source to reuse caches, and include each input actually read in the key. BuildKit status and output stream during the solve. The error reports the command that failed and the independent results already produced.

Builders must offer each required platform, unless the build compiles for it from another one or copies files alone. A platform with no builder is reported before the others stop. Local and SSH Docker Engine and self-hosted BuildKit are available. Depot, AWS CodeBuild and Google Cloud Build are candidates. Plans record the builder per platform. Builder and release target are independent choices.

Each platform is pushed by digest, then joined into one index. The digest of the capture tags the index, and the same digest followed by `-capture` or a platform tags its parts. A repeated or interrupted build continues from the parts the registry holds. Separate runners can each build the platform they run, and any of them can join the results.

Registries offer no conditional write. A runner writes the tag of a platform once it is free, waits 2 s for writes that began before it, then takes the image the tag names. Runners that publish one capture together therefore join the same images. A runner that needs more than 2 s between its check and its write can still replace the tag.

| [INDEX] | [CACHE]               | [OWNERSHIP]                                 |
| :-----: | :-------------------- | :------------------------------------------ |
|  [01]   | Builder content store | Builder's own garbage collection            |
|  [02]   | Package cache mounts  | Toolchain and architecture                  |
|  [03]   | App output mounts     | Project, workspace, build configuration     |
|  [04]   | Remote cache          | Explicit registry, object store or CI cache |

Builds share mutable cache mounts according to the tool's concurrency model. A registry cache has one tag per platform. Remote cache authorization and retention are independent of image publication. An export failure reports the missing cache and keeps the built image. Reproducible inputs, normalized timestamps and provenance describe how the artifact was built. The artifact digest identifies what actually ran even when equivalent inputs yield different bytes.

Use [BuildKit](https://docs.docker.com/build/buildkit/) for input graphs and caching, and [attestation storage](https://docs.docker.com/build/metadata/attestations/attestation-storage/) for OCI artifact conventions.

## [04]-[DELIVERY]

With a `registry`, one index covers the platforms of the environment's machines. Each machine pulls its platform by digest with the credential of the runner, which it does not store. Another `registry`, or one that no longer holds the image of a release, takes a new release that publishes it again. The runner and the machines reach the registry under the same name, over HTTP on a loopback address and HTTPS elsewhere.

Machines without a registry receive an OCI image by digest over the engine's SSH connection. The engine serves the image as a registry through a forwarded port, and Docker pulls the layers the machine lacks. A machine that forwards no port receives the whole image. A host program is an image of its files with its platform and arguments. Hosted compute receives a registry location and pull identity it supports. Selecting hosted compute does not select a registry. Planning names an unsupported source, platform or credential path before releasing a workload.

Self-hosted registries include Distribution and Zot. Hosted choices include ECR, Artifact Registry, Azure Container Registry, GitHub Container Registry and DigitalOcean Container Registry. The registry reports accepted media types, supported authentication, digest readback and referrer support. Transfer preserves image indexes, manifests, layers, attestations and referrers. Publish a tag after its referenced content is available. Resume an interrupted push from native upload or blob receipts.

Builder changes leave accepted artifacts usable. Registry changes copy retained release content by digest. Retention preserves all artifacts required by active and retained releases, and garbage collection deletes content only after its final reference leaves. Machines keep an image while [a release needs it](releases.md#05-rollback_and_promotion) or a container uses it. The end of each apply removes the others. On a development computer, cleanup removes a built image that no container uses once a newer build took its name, or once the last checkout of its backend is gone. Artifacts in foreign repositories remain under their owner.
