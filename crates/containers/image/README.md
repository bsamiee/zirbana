# Application images

`zirbana-image` resolves OCI images by platform and builds application images from captured source. It reads build inputs for Node, Python, .NET and Rust projects and submits builds to BuildKit over a Docker endpoint.

## Use in a Rust project

Add `zirbana-image` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository.

Use `inspect_images` to resolve OCI references. Each result retains the digest pinned by the reference and the manifest and configuration digests of each runnable platform. Use `Image::acquire_for` to acquire a selected platform on a Docker Engine and read its native image ID and container configuration.

For a source build, pass a snapshot cache directory and working directory to `WorkingTree::capture`. Use `read_closure` to resolve package inputs and `evaluate` to run commands against a digest-pinned image on the selected platform. Evaluation has its own caller-owned cache directory.

Use `Build` and `Dockerfile` to prepare the recipe, including which images run on the builder or target platform. Compute its cache key with `Dockerfile::identity` and pass the recipe, snapshot, and platforms to `build`. The build records the digest in its image label.

Pass the source daemon's observed image ID and the destination daemon to `transfer`. It exports the destination platform and returns the destination’s `Observation`. The containerd store uses a manifest digest as its native ID, while the classic store uses a configuration digest.
