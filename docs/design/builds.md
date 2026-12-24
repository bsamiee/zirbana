# [BUILDS]

BuildKit turns application source into OCI images. File bundles and prebuilt images follow the same release contract. Definitions supply build and packaging choices.

[Build package](../../crates/containers/build/README.md) operations capture working trees, select ecosystem inputs and build through Docker Engine's BuildKit frontend. Public operation `solve` accepts a native BuildKit request on an existing stream. Node builds need a pnpm lockfile and Python builds need a uv lockfile. Other package managers, app LLB generation, hosted builders and portable caches belong to the target contract below.

## [01]-[SOURCES]

| [INDEX] | [SOURCE] | [DEPENDENCIES]                 | [TOOLCHAIN]                         |
| :-----: | :------- | :----------------------------- | :---------------------------------- |
|  [01]   | `node`   | Package manager lockfile       | `packageManager`, Node engine range |
|  [02]   | `python` | Project metadata and lockfile  | Python project constraints and pin  |
|  [03]   | `dotnet` | MSBuild graph and restore      | `global.json` and project target    |
|  [04]   | `rust`   | Cargo workspace and lockfile   | `rust-toolchain.toml` and Cargo     |
|  [05]   | `files`  | Declared file tree             | Pinned file server                  |
|  [06]   | `image`  | Registry index or OCI manifest | Image's selected platform manifest  |

Installed releases pin toolchains, base images and the file server. Manifest constraints select from that catalog or require an explicit compatible pin. Pin images to the selected platform digest before release. Index, platform manifest and runtime configuration have distinct identities.

Sources can supply build arguments, package output, public build variables and cache directories. Dependency installation, building and runtime use distinct inputs. Private package access uses ephemeral BuildKit mounts. Public build variables become artifact inputs. Environment-specific build variables produce different artifact identities and constrain promotion. Generated runtime readers contribute their types and names to the build input. Runtime bindings resolve at release.

## [02]-[CAPTURE]

Capture the working tree once and keep its identity through plan and build. Tracked files contribute their working bytes and mode. Untracked files follow ignore rules. Submodule checkouts and resolved LFS contents contribute their bytes. Unmerged paths stop a capture. Build input records preserve uncommitted paths and leave the source branch, index and checkout available to the user.

- Scope the capture to the application's inputs, including workspace manifests, inherited configuration and local dependencies
- Resolve npm, pnpm, Yarn, Bun and Python lockfiles, MSBuild imports and Cargo workspace paths under their ecosystem's own rules
- Run custom commands with declared input paths or the whole workspace. Exclude paths outside the recorded build context
- Files outside version control can build from a filesystem capture. Their provenance records the tree identity without a source revision

## [03]-[SOLVE_AND_CACHE]

BuildKit receives the operation graph and platform, with files and ephemeral credentials in its session. Separate dependency inputs before source to reuse caches, and include each input actually read in the key. BuildKit status and output stream during the solve. The error reports the command that failed and the independent results already produced.

Builders must offer each required platform. Local and SSH Docker Engine, self-hosted BuildKit, Depot, AWS CodeBuild and Google Cloud Build are candidates. Plans record the builder per platform and refuse unmet worker or architecture requirements. Builder and release target are independent choices.

| [INDEX] | [CACHE]               | [OWNERSHIP]                                 |
| :-----: | :-------------------- | :------------------------------------------ |
|  [01]   | Builder content store | Builder's own garbage collection            |
|  [02]   | Package cache mounts  | Toolchain and architecture                  |
|  [03]   | App output mounts     | Project, workspace, build configuration     |
|  [04]   | Remote cache          | Explicit registry, object store or CI cache |

Builds share mutable cache mounts according to the tool's concurrency model. Remote cache authorization and retention are independent of image publication. An export failure reports the missing cache and keeps the built image. Reproducible inputs, normalized timestamps and provenance describe how the artifact was built. The artifact digest identifies what actually ran even when equivalent inputs yield different bytes.

Use [BuildKit](https://docs.docker.com/build/buildkit/) for input graphs and caching, and [attestation storage](https://docs.docker.com/build/metadata/attestations/attestation-storage/) for OCI artifact conventions.

## [04]-[DELIVERY]

Machines can receive an OCI image by digest through an SSH-forwarded registry or image transfer. Missing blobs alone transfer when the receiving protocol supports it. Hosted compute receives a registry location and pull identity it supports. Selecting hosted compute does not select a registry. Planning names an unsupported source, platform or credential path before releasing a workload.

Self-hosted registries include Distribution and Zot. Hosted choices include ECR, Artifact Registry, Azure Container Registry, GitHub Container Registry and DigitalOcean Container Registry. The registry reports accepted media types, supported authentication, digest readback and referrer support. Transfer preserves image indexes, manifests, layers and attestations. Publish a tag after its referenced content is available. Resume an interrupted push from native upload or blob receipts.

Builder changes leave accepted artifacts usable. Registry changes copy retained release content by digest. Retention preserves all artifacts required by active and retained releases, and garbage collection deletes content only after its final reference leaves. Artifacts in foreign repositories remain under their owner.
