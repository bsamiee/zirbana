# [OCI_REGISTRIES_AND_LAYOUTS]

`zirbana-registry` finds container images by platform and moves them by digest between registries, OCI layouts and files. No Docker Engine takes part.

## [01]-[COPY_AN_IMAGE]

```toml
[dependencies]
oci-spec = "0.10"
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`promote` copies an image to the release repository when the image includes a variant compatible with `linux/arm64`. Use the Rust nightly in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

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
    offered.iter().find(|image| platforms::compare(&server, image).is_some_and(Ordering::is_ge)).ok_or("no image for ARM servers")?;
    let released = client.copy(&tested, &"ghcr.io/acme/shop:1.4.0".parse::<Reference>()?).await?;
    Ok(released.reference)
}
```

Copies have the digest of the original, with all its platforms and attestations. `platforms::compare` knows that `linux/amd64/v3` runs images of `v2` and `v1`, and never of `v4`.

## [02]-[WRITE]

- `copy` writes an image under another tag or into another repository
- `publish` writes a layout, which you packed from files or read from an archive
- `join` makes one image of those for single platforms, which differ in architecture, variant or `os.version`. `copy` then gives it a tag
- `claim` returns the image a tag names, or makes one if the tag is free
- `attach` adds an artifact, such as a signature, to an image

`copy` and `publish` move an existing tag without a question. The image it named before stays reachable by digest until the registry cleans up. To keep a tag as it is, use a repository with immutable tags. This library deletes nothing from a registry.

Tags are written last, so they never name an incomplete image. After an interruption or a lost reply, repeat the call, which skips what arrived. It asks for each layer again, and sends those a registry lost.

Registries offer no condition on a write, so `claim` only works between callers that all use it. These can still get different images when the registry delays a write by more than 2 seconds. Immutable tags rule that out.

Some registries have no referrers API. Writers that `attach` to one image there at the same time can lose an entry, so attach in turn.

## [03]-[SIGN_IN]

`AuthConfig::user` looks for the registry in `DOCKER_AUTH_CONFIG` before it opens the file that `docker login` writes. Both use Docker's `config.json` format. Entries in `AuthConfig::hosts` take precedence over both documents.

Within each document, the client prefers a registry's `credHelpers` entry over a login in `auths` and uses the general `credsStore` if neither applies. For Docker Hub, the client searches each section for `https://index.docker.io/v1/`, `docker.io`, `index.docker.io` and `registry-1.docker.io` in that order. When the document or its helper reports no login, lookup continues in the next document. Unreadable logins and other helper errors stop the lookup.

Reads start anonymously unless the image already carries a credential. The client looks up a login after a refusal or rate limit and before writing. If your application supplies credentials on demand, `RegistryError::can_retry_with_credentials` identifies these responses (401, 403 and 429). Reading needs the right to pull, writing to push and pull.

`RegistryError::Unauthorized` means that no credential was found. A refused one gives an error with the `status` 401 or 403. `RegistryError::is_missing_manifest` recognizes a 404 for an unknown manifest or repository. A 404 during sign-in remains an error. Registries can hide a repository behind a manifest 404, so `None` from `find` does not prove that a private image is absent.

Registries on a loopback address are reached over HTTP, and all others over HTTPS. State a registry that differs, by the host its images name:

```rust
use std::collections::BTreeMap;

use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{AuthConfig, Client, Connection};

fn connect(credentials: AuthConfig, certificate: String) -> Result<Client, InvalidHost> {
    let connections = BTreeMap::from([("registry.internal:5000".parse()?, Connection::Http), ("images.acme.test".parse()?, Connection::Authority(certificate))]);
    Ok(Client::new(credentials).with_connections(connections))
}
```

`Connection::Authority` takes the PEM certificates of the authority that signed the registry's own, and trusts them for that registry alone, beside the authorities of the system. `Connection::Http` sends the credential unencrypted.

## [04]-[LAYOUTS]

`Layout` is a tar archive that holds an image for one platform or more. `Layout::pack` makes one from files, and equal files give an equal digest.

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

`Layout::serve` lets a Docker Engine pull from a layout over HTTP. It asks for no sign-in, so bind the listener to a loopback address.

## [05]-[LIMITS]

- Failed requests are repeated up to 3 times within some seconds. Uploads have no time limit, so set a deadline
- Docker credential lookup times out after 2 minutes. Blocking helpers can keep running after timeout or cancellation
- Layouts and unpacked layers are files in the folder `TMPDIR` names, or in `/tmp`, which is memory on some Linux distributions
- Each layer is sent in one request, whose whole size a proxy in front of the registry has to accept
- Registries reached over HTTP have to issue their tokens at their own address. Token services elsewhere are refused
- `unpack` reads images with one layer alone, and none compressed with zstd

Features `layout` and `server` are on by default. `layout` adds OCI layouts, packing and unpacking, and `server` adds `Layout::serve`.

To build images, use [zirbana-build](../build/README.md), and to run them [zirbana-docker](../docker/README.md).
