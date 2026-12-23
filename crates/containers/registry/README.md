# [OCI_REGISTRIES_AND_LAYOUTS]

`zirbana-registry` resolves container images by platform, publishes OCI layouts and image indexes, and lists tags and referrers.

```rust,no_run
use core::num::NonZero;

use oci_spec::distribution::Reference;
use zirbana_registry::{Client, RegistryError};

async fn pin(image: &Reference) -> Result<String, RegistryError> {
    let client = Client::new(None)?;
    let inspected = client.inspect(image, None, NonZero::<usize>::MIN).await?;
    Ok(inspected.image.to_string())
}
```

`inspect` returns the root digest and the manifest and configuration digests of each runnable platform. `inspect_all` keeps each image's own result. A public image is read without a credential first, and the Docker auth config given to `Client::new` supplies one where a registry asks for it. Where Docker Hub limits requests, `Client::new` reads a pinned digest from Google's mirror of it. `Client::with_config` takes an `AuthConfig`, the mirrors and transport settings.

`Layout` reads a tar archive of an OCI layout, saves it and names the digests of each platform in it.

`Client::publish` transfers a layout's index and referenced content. It reuses content already present in the destination repository and writes the destination tag after its dependencies are available.
