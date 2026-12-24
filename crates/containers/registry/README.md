# [OCI_REGISTRIES_AND_LAYOUTS]

`zirbana-registry` resolves images by platform and moves them by digest between registries, OCI layouts and files.

```rust,no_run
use core::num::NonZero;
use std::path::Path;

use oci_spec::distribution::Reference;
use zirbana_registry::{AuthConfig, Client, RegistryError};

async fn promote(home: &Path, image: &Reference, release: &Reference) -> Result<String, RegistryError> {
    let client = Client::new(AuthConfig::user(home))?;
    let inspected = client.inspect(image, None, NonZero::<usize>::MIN).await?;
    client.copy(&inspected.image, release).await?;
    Ok(inspected.image.to_string())
}
```

## [01]-[READ]

`inspect` returns the root digest and the manifest and configuration digests of each runnable platform. `inspect_all` keeps each image's own result. `attestations` returns the in-toto statements of a platform, its build provenance included.

Public images are read without a credential first. `AuthConfig` answers for a host from its `hosts`, then its `document` in Docker's format, then its `file`. `AuthConfig::user` names the file `docker login` writes, credential helpers included. An identity token signs in as Azure Container Registry's token user. Where Docker Hub limits requests, `Client::new` reads a pinned digest from Google's mirror of it. `Client::with_config` takes the mirrors and transport settings, plain HTTP hosts included.

## [02]-[WRITE]

- `copy` writes an image and its referrers to another repository or tag and keeps its digest
- `publish` writes a layout
- `join` writes one index over images the repository holds, one per platform

Each write sends the content the destination lacks and moves its tag last. Repeating an interrupted write continues from the blobs the registry holds. Repositories of one registry share blobs without a transfer.

## [03]-[LAYOUTS]

`Layout` reads and saves a tar archive of an OCI layout and names the digest of each platform. `Layout::serve` answers a registry's read requests from it, which lets a Docker Engine pull the layers it lacks.

`Layout::pack` makes an image from files. It moves a host program with its platform and arguments. `Client::unpack` reads the files back on another machine.

```rust,no_run
use std::path::PathBuf;

use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Digest};
use zirbana_registry::layout::Layer;
use zirbana_registry::{Client, Layout, RegistryError, platforms};

async fn publish(client: &Client, reference: &Reference, program: PathBuf) -> Result<Digest, RegistryError> {
    let platform = platforms::parse("linux/arm64").unwrap_or_default();
    let config = ConfigBuilder::default().entrypoint(["/relay", "--port", "7000"].map(str::to_owned)).build().unwrap_or_default();
    let layout = Layout::pack([(platform, config, move |files: &mut Layer<'_>| files.append_path_with_name(&program, "relay"))]).await?;
    client.publish(reference, &layout).await
}
```

| [INDEX] | [FEATURE] | [ADDS]                             |
| :-----: | :-------- | :--------------------------------- |
|  [01]   | `layout`  | OCI layouts, packing and unpacking |
|  [02]   | `server`  | `Layout::serve`                    |
