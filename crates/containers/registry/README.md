# [OCI_REGISTRIES_AND_LAYOUTS]

`zirbana-registry` finds container images by platform and moves them by digest between registries, OCI layouts and files. No Docker Engine takes part.

This example copies a tested image into the repository of releases, after a check that it runs on ARM servers:

```rust
use core::cmp::Ordering;
use std::error::Error;
use std::path::Path;

use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os};
use zirbana_registry::{AuthConfig, Client, platforms};

async fn promote(home: &Path) -> Result<String, Box<dyn Error>> {
    let client = Client::new(AuthConfig::user(home));
    let (tested, offered) = client.resolve(&"ghcr.io/acme/staging:1.4.0".parse::<Reference>()?).await?;
    let server = platforms::new(Os::Linux, Arch::ARM64, None);
    offered.iter().any(|image| platforms::compare(&server, image).is_some_and(Ordering::is_ge)).ok_or("no image for ARM servers")?;
    let released = client.copy(&tested, &"ghcr.io/acme/shop:1.4.0".parse::<Reference>()?).await?;
    Ok(released.reference)
}
```

`AuthConfig::user` uses the sign-in of `docker login`. The copy has the digest of the original, with all its platforms and attestations.

## [01]-[READ]

- `find` returns the digest a tag names, or `None` where the registry answers that it does not exist
- `resolve` also returns the platforms, and `resolve_all` does so for many images, each with its own answer
- `platforms::compare` tells which machine runs which image: `linux/amd64/v3` runs `v2` and `v1`, and never `v4`
- `referrers` lists what refers to an image, such as signatures
- `unpack` reads configuration and files of an image with one layer, as `Layout::pack` makes it. It refuses layers compressed with zstd

Registries answer 404 for a repository they hide as well, so `None` does not prove that a private image is absent.

## [02]-[WRITE]

- `copy` writes an image under another tag or into another repository, there with what refers to it. `publish` writes a layout
- `join` makes one index of images the repository holds, one for each platform, and returns its digest. `copy` gives it a tag
- `claim` returns the image a tag names. If the tag is free, it asks you for the digest of an image the repository holds, and writes the tag
- `attach` refers an artifact, such as a signature, to an image

`copy` and `publish` move an existing tag without a question. The image it named before stays reachable by digest until the registry cleans up. This library deletes nothing from a registry.

Every write sends what the repository lacks and sets the tag last, so a tag never names an incomplete image. After an interruption or a lost reply, repeat the call, which skips what arrived. Without a repetition, the content stays there without a tag.

Registries offer no condition on a write, so `claim` is a convention among its callers. It looks again right before it writes, waits 2 seconds in either case and returns what the tag names then. All callers get one image, unless the write of one takes effect more than 2 seconds after its look, as when the registry refuses it with 503 twice and accepts the third. That write moves the tag, and earlier callers keep another answer. A repository with immutable tags refuses it, so every caller gets the first image.

Where a registry has no referrers API, a list under a tag replaces it. Writers that `attach` to one image there at the same time can lose an entry, so attach in turn.

## [03]-[SIGN_IN]

Reads ask without a credential first, and sign in when the registry refuses or limits requests. Writes sign in at once. Reading needs the right to pull, writing to push and pull.

`AuthConfig` looks for a host in its `hosts`, then in `document`, then in `file`. `AuthConfig::user` fills the last two from `DOCKER_AUTH_CONFIG` and Docker's `config.json`, with credential helpers, which have 2 minutes to answer. Entries that cannot be read are an error, and the next source is not asked. A `Client` asks once for each host and again when the registry refuses the credential, so a renewed token is found without a new client.

`RegistryError::Unauthorized` means that no credential was found. If one was refused, the `status` of the error is 401 or 403.

## [04]-[LAYOUTS]

`Layout` is a tar archive that holds an image for one platform or more. `Layout::pack` makes one from files, as an image that runs or as an artifact with a configuration of your own media type. Equal files give an equal digest.

```rust
use std::error::Error;
use std::path::PathBuf;

use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, ConfigBuilder, Os};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, Layout, PinnedImage, platforms};

async fn publish(client: &Client, reference: &Reference, program: PathBuf) -> Result<PinnedImage, Box<dyn Error>> {
    let platform = platforms::new(Os::Linux, Arch::ARM64, None);
    let config = ConfigBuilder::default().entrypoint(["/relay", "--port", "7000"].map(str::to_owned)).build()?;
    let layout = Layout::pack([(Kind::Image(platform, Box::new(config)), move |files: &mut Layer<'_>| files.append_path_with_name(&program, "relay"))]).await?;
    Ok(client.publish(&layout, reference).await?)
}
```

- `Layout::read` takes an archive in a temporary file. `variants` lists the platforms it holds, and `variant` picks the best one for a machine
- `Layout::join` puts layouts of different platforms under one index. `archive` streams a layout as a tar archive, and ends with an error at content that does not match its digest
- `Client::publish` refuses a layout that lacks content of one of its platforms
- `Layout::serve` lets a Docker Engine pull from a layout over HTTP. It asks for no sign-in, so bind the listener to a loopback address

## [05]-[LIMITS]

- Requests that end with 408, 429, 5xx or a lost connection are repeated up to 3 times, after about 1, 2 and 4 seconds. 501 is final
- `Client::new` waits 30 seconds for a connection and ends a read after 2 minutes of silence. Uploads have no limit, so set a deadline
- Layouts and unpacked layers are files in the folder `TMPDIR` names, or in `/tmp`, which is memory on some Linux distributions
- Each layer is sent in one request. A proxy in front of the registry has to accept its whole size
- When Docker Hub limits requests, `Client::new` reads an image named by digest from Google's mirror
- Registries on a loopback address are reached over HTTP, and all others over HTTPS

| [INDEX] | [FEATURE] | [ADDS]                                            |
| :-----: | :-------- | :------------------------------------------------ |
|  [01]   | `layout`  | OCI layouts, packing and unpacking. On by default |
|  [02]   | `server`  | `Layout::serve`. On by default                    |
