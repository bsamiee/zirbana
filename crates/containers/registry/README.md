# OCI registries and layouts

`zirbana-registry` resolves container images by platform in any OCI registry, publishes image indexes, lists tags and referrers, and reads OCI image layouts.

```rust,no_run
use core::num::NonZero;

use oci_spec::distribution::Reference;
use zirbana_registry::{AuthConfig, Client, RegistryError};

async fn pin(image: &Reference) -> Result<String, RegistryError> {
    let client = Client::new(Ok(AuthConfig::default()))?;
    let inspected = client.inspect(image, None, NonZero::<usize>::MIN).await?;
    Ok(inspected.image.to_string())
}
```

`inspect` returns the root digest and the manifest and configuration digests of each runnable platform. `inspect_all` keeps each image's own result. A public image is read without a credential first, and an `AuthConfig` parsed from Docker's own JSON form supplies one where a registry asks for it. Where Docker Hub limits requests, `Client::new` reads a pinned digest from Google's mirror of it. `Client::with_config` takes the mirrors and transport settings.

`Layout` reads a tar archive of an OCI layout, saves it and names the digests of each platform in it.
