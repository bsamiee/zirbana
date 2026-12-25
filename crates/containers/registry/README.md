# [OCI_REGISTRIES_AND_LAYOUTS]

`zirbana-registry` resolves images by platform and moves them by digest between registries, OCI layouts and files.

```rust,no_run
use std::path::Path;

use oci_spec::distribution::Reference;
use zirbana_registry::{AuthConfig, Client, RegistryError};

async fn promote(home: &Path, image: &Reference, release: &Reference) -> Result<String, RegistryError> {
    let client = Client::new(AuthConfig::user(home));
    let inspected = client.inspect(image).await?;
    Ok(client.copy(&inspected.image, release).await?.to_string())
}
```

## [01]-[READ]

`inspect` returns the root digest and the manifest and configuration digests of each runnable platform. `find` returns the pinned image a tag names, or nothing for an absent tag. `resolve` reads the root alone where its index names the platforms, and returns the pinned image with them. `resolve_all` keeps each image's own result. `attestations` returns the in-toto statements of a platform, its build provenance included.

Each read tries the public image first and signs in when the registry asks, limits requests or shows no such image. A registry that answers 408, 429 or 5xx is asked again. A `PinnedImage` that holds a credential uses it directly. `AuthConfig` answers for a host from its `hosts`, then its `document` in Docker's format, then its `file`. `AuthConfig::user` reads `DOCKER_AUTH_CONFIG` and names the file `docker login` writes, credential helpers included. A source that cannot be read leaves the answer to the next one, and a helper has 2 minutes. An identity token signs in as Azure Container Registry's token user. Where Docker Hub limits requests, `Client::new` reads a pinned digest from Google's mirror of it. `Client::with_config` takes the mirrors and transport settings, plain HTTP hosts included. A registry on a loopback address is reached over HTTP. Where a registry refuses a request without a credential, `RegistryError::Unauthorized` names the registry and the sign-in.

## [02]-[WRITE]

- `publish` writes a layout
- `copy` writes an image and its referrers to another repository or tag and keeps its digest
- `join` writes one index over images the repository holds, one per platform, and returns it by digest. `copy` names it
- `claim` places the content, then names it unless the tag names an image already, and returns the image the tag names
- `attach` refers an artifact that a registry holds to an image

Each write sends the content the destination lacks and moves its tag last. Repeating an interrupted write continues from the blobs the registry holds. Registries have no conditional write, so `claim` waits 2 s for writers that found the tag free before it reads the result. Repositories of one registry share blobs without a transfer where it mounts them. Each blob is one upload, as Google Artifact Registry refuses chunks. Where a registry has no referrers API, writes keep the referrers tag of the OCI specification. Attach different artifacts to one image there in turn, as two writers at once can lose an entry of the list.

## [03]-[LAYOUTS]

`Layout` reads and saves a tar archive of an OCI layout and names the digest of each platform. `Layout::open` reads the archive in place, and `Layout::join` gives layouts of several platforms one index. `Layout::serve` answers a registry's read requests from it, which lets a Docker Engine pull the layers it lacks.

`Layout::pack` makes images and artifacts from files. An image moves a host program with its platform and arguments. An artifact holds a configuration of its own media type. `Client::unpack` reads the configuration and files back on another machine, with the deletions of later layers applied.

```rust,no_run
use std::path::PathBuf;

use oci_spec::distribution::Reference;
use oci_spec::image::ConfigBuilder;
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, platforms};

async fn publish(client: &Client, reference: &Reference, program: PathBuf) -> Result<PinnedImage, RegistryError> {
    let platform = platforms::parse("linux/arm64").unwrap_or_default();
    let config = ConfigBuilder::default().entrypoint(["/relay", "--port", "7000"].map(str::to_owned)).build().unwrap_or_default();
    let layout = Layout::pack([(Kind::Image(platform, Box::new(config)), move |files: &mut Layer<'_>| files.append_path_with_name(&program, "relay"))]).await?;
    client.publish(&layout, reference).await
}
```

| [INDEX] | [FEATURE] | [ADDS]                             |
| :-----: | :-------- | :--------------------------------- |
|  [01]   | `layout`  | OCI layouts, packing and unpacking |
|  [02]   | `server`  | `Layout::serve`                    |
