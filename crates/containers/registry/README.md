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
use std::error::Error;
use std::path::Path;

use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os};
use zirbana_registry::{AuthConfig, Client, platforms};

async fn promote(home: &Path) -> Result<String, Box<dyn Error>> {
    let client = Client::new(AuthConfig::user(home));
    let (tested, offered) = client.resolve(&"ghcr.io/acme/staging:1.4.0".parse::<Reference>()?).await?;
    let server = platforms::new(Os::Linux, Arch::ARM64, None);
    offered.iter().find(|image| platforms::runs(&server, image)).ok_or("no image for ARM servers")?;
    let released = client.copy(&tested, &"ghcr.io/acme/shop:1.4.0".parse::<Reference>()?).await?;
    Ok(released.reference.whole())
}
```

`resolve` answers with a `PinnedImage`: the reference with its digest, and the login that read it if the registry wanted one. A client reads what a digest names once. It asks again only which image a tag names now.

Copies have the digest of the original, with all its platforms and attestations. `platforms::runs` knows that `linux/amd64/v3` runs images of `v2` and `v1`, and never of `v4`.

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

Within each document, the client prefers a registry's `credHelpers` entry over a login in `auths` and uses the general `credsStore` if neither applies. For Docker Hub, it looks under `https://index.docker.io/v1/` first, where Docker keeps the login, and then under `docker.io`. A login in `auths` under `index.docker.io` or `registry-1.docker.io` counts as one for `docker.io`. When the document or its helper reports no login, lookup continues in the next document. Unreadable logins and other helper errors stop the lookup.

Reads start anonymously unless the image already carries a credential. The client looks up a login after a refusal or rate limit (401, 403 and 429) and before writing. When the registry refuses that login, it looks again and repeats the request that was refused, so a transfer can outlast a login that ends. Without another login, it waits for its turn after a rate limit. Reading needs the right to pull, writing to push and pull.

To take logins from elsewhere, such as a secret store or a cloud account that issues short-lived tokens, implement `Credentials` in place of `AuthConfig`. The client asks for a registry's login only when it needs one, so public images never open the store:

```toml
[dependencies]
futures = "0.3"
```

```rust
use std::io;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use zirbana_registry::credentials::CredentialError;
use zirbana_registry::{Client, Credential, Credentials, Host};

#[derive(Debug)]
struct Issued;

impl Credentials for Issued {
    fn find<'lookup>(&'lookup self, host: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        async { Ok(Some(Credential::Password("AWS".to_owned(), issue(host).await?.into()))) }.boxed()
    }
}

async fn issue(host: &Host) -> Result<String, CredentialError> {
    Err(CredentialError::Provider { host: host.clone(), source: Arc::new(io::Error::other("no cloud account")) })
}

fn connect() -> Client { Client::new(Issued) }
```

`Credential` and `PinnedImage` have no `Serialize`, so a report or log cannot contain a login by accident. To store an image with its login, put `#[serde(with = "PinnedImage")]` on the field and encrypt the text. `PinnedImage` parses from a reference with a digest, such as `ghcr.io/acme/shop:1.4.0@sha256:…`.

The client recovers from these on its own. When it gives up, `RegistryError::refusal` says what the registry answered:
- `Unauthorized`: it wants a login. The error `RegistryError::Unauthorized` means that none was found, and any other that it refused the one it got
- `RateLimited`: waiting did not help
- `MissingManifest`: it knows no such manifest or repository. A 404 with another reason, or during sign-in, is another refusal
- `UntrustedTokenService`: it sends clients to a token service that cannot be trusted
- `Interrupted`: a later attempt can succeed
- `Rejected`: anything else

Registries can hide a repository behind a manifest 404, so `None` from `find` does not prove that a private image is absent.

Registries on `localhost` or a loopback address are reached over HTTP, and all others over HTTPS. State a registry that differs, by the host its images name:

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

`Host` reads a name or an IP address with an optional port, such as `images.acme.test`, `192.0.2.7:5000`, `::1` and `[::1]:5000`. Image names in text cannot hold an IPv6 address, as their grammar has no brackets. For a registry at one, build the reference from its parts: `Reference::with_tag("[::1]:5000".to_owned(), "acme/shop".to_owned(), "1.4.0".to_owned())`.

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

- Interrupted requests are repeated up to 3 times within some seconds. All but uploads end after 2 minutes without an answer, so set a deadline for those
- Manifests and blobs on Docker Hub are read by digest from `mirror.gcr.io` when Docker Hub stays unavailable or limits requests
- Docker credential lookup times out after 2 minutes. Blocking helpers can keep running after timeout or cancellation
- Layouts and unpacked layers are files in the folder `TMPDIR` names, or in `/tmp`, which is memory on some Linux distributions
- Each layer is sent in one request, whose whole size a proxy in front of the registry has to accept
- Token services at another address than their registry have to answer over HTTPS
- `unpack` reads images with one layer alone, and none compressed with zstd

Features `layout` and `server` are on by default. `layout` adds OCI layouts, packing and unpacking, and `server` adds `Layout::serve`.

To build images, use [zirbana-build](../build/README.md), and to run them [zirbana-docker](../docker/README.md).
