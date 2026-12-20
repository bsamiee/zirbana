# Application images

`zirbana-image` resolves OCI images by platform and builds application images from captured source. It reads build inputs for Node, Python, .NET and Rust projects and submits builds to BuildKit over a Docker endpoint.

## Use in a Rust project

Add `zirbana-image` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository.

Use `registry::Client` to resolve OCI references. Its inspection returns the root digest and the manifest and configuration digests of each runnable platform. Supply a platform to `inspect` to skip other described platforms. `inspect_all` preserves each request's result. `fetch_digest`, `list_tags`, `referrers`, `push` and `publish_index` use the registry protocol. Configure transport and mirrors with `with_config`. Use `Image::acquire_for` to acquire an image on Docker and read its native ID, configuration and origin.

For a source build, pass a snapshot cache directory and working directory to `WorkingTree::capture`. A temporary Git object store holds the captured files and build refs. Git reads unchanged objects from the checkout. Use `read` to resolve package inputs. Share an `Evaluator` to run native closure commands against a pinned image and reuse completed results by input and platform.

Pass `Build` to `Dockerfile::try_from` to prepare the recipe and select builder and target images. Use `Dockerfile::identity` for the cache key and `solve::build` to solve against the scoped snapshot. Recipes access its files through the BuildKit context `build-input`. The solve owns the FileSync session on the Docker endpoint and the Git transport needed for submodules or paths outside the FileSync representation. `solve::request` accepts a native BuildKit request for callers selecting their own frontend, exporters and cache settings.

Pass the source daemon's observed image ID and platform to `Archive::export`. Use `export_platforms` for multiple platforms, `save` to persist an archive, and `open` to resume from a saved archive. Each `import` independently returns the destination daemon's observation. The containerd store uses the platform manifest digest and the classic store uses the configuration digest.
