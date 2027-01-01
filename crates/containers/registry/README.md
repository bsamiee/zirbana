# [OCI_REGISTRIES_AND_LAYOUTS]

`zirbana-registry` finds container images by platform and moves them by digest between registries, OCI layouts and files. It also removes what nobody needs from a repository. No Docker Engine takes part.

## [01]-[PROMOTE_AN_IMAGE]

```toml
[dependencies]
oci-spec = "0.10"
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`promote` copies a tested image to the release repository, with its attestations and signatures, when it runs on ARM servers. Use the Rust nightly in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
use std::error::Error;
use std::path::Path;

use oci_spec::image::{Arch, Os};
use zirbana_registry::{AuthConfig, Client, PinnedImage, platforms};

async fn promote(home: &Path) -> Result<PinnedImage, Box<dyn Error>> {
    let client = Client::new(AuthConfig::user(home));
    let tested = client.resolve(&"ghcr.io/acme/staging:1.4.0".parse()?).await?;
    tested.variant(&platforms::new(Os::Linux, Arch::ARM64, None))?;
    Ok(client.copy(&tested.image, &"registry.acme.test/shop:1.4.0".parse()?).await?)
}
```

`resolve` answers with a `ResolvedImage`: the image by its digest, the manifest of each platform and the annotations. `variant` picks the best one for a machine, and its error lists what the image offers. `architectures` lists those it has for Linux. A machine with `linux/amd64/v3` runs images of `v2` and `v1`, and never of `v4`.

`PinnedImage` is a reference with a digest, such as `ghcr.io/acme/shop:1.4.0@sha256:…`. It parses from that text and serializes to it. Copies have the digest of the original.

`Client::configuration` reads what an image says about running it, such as its user and health check, into a type of yours.

## [02]-[WRITE]

- `copy` writes an image under another tag or into another repository
- `publish` writes a layout, which you packed from files or read from an archive
- `join` makes one image for the platforms you list, each with the image it comes from
- `claim` returns the image a tag names, or makes one if the tag is free
- `attach` adds an artifact, such as a signature, to an image

`join` takes the stated platform from each image with its provenance, and leaves out what else that image has. It refuses platforms with the same architecture, variant and `os.version` as `RegistryError::DuplicatePlatform`. `join` takes the annotations of the new image and gives it no tag, so name it with `copy` or `claim`. `copy` and `publish` move an existing tag without a question. When the target has no tag, they take the 64 digits of the digest, as many registries delete images without one within hours. To keep a tag as it is, use a repository with immutable tags.

Each manifest is written once, after what it consists of and after the manifest it names as its subject. The tag comes last, so it never names an incomplete image. After an interruption or a lost reply, repeat the call, which skips what arrived.

Registries offer no condition on a write. `claim` therefore waits 2 seconds after its own write and then returns what the tag names. That only works between callers that all use it, and only while the registry shows a write within that time. Immutable tags rule the rest out.

Where a registry has no referrers API, the library keeps the list of artifacts under the tag `sha256-<digest>`, as the distribution specification says. Writers that `attach` to one image there at the same time can lose an entry, so attach in turn.

Signatures, attestations and SBOMs of cosign 2 stand under the tags `sha256-<digest>.sig`, `.att` and `.sbom`. `copy` takes them along for each manifest of the image. A tag of that name in the target stays as it is.

## [03]-[SIGN_IN]

`Client::default` has no login and reads what is public. `AuthConfig::user` reads `DOCKER_AUTH_CONFIG` and the file that `docker login` writes. Registries on `localhost` or a loopback address are reached over HTTP, and all others over HTTPS. State one that differs by the host its images name:

```rust
use std::collections::BTreeMap;
use std::path::Path;

use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{AuthConfig, Client, Connection};

fn connect(home: &Path) -> Result<Client, InvalidHost> {
    let connections = BTreeMap::from([("registry.internal:5000".parse()?, Connection::Http)]);
    Ok(Client::new(AuthConfig::user(home)).with_connections(connections))
}
```

`Client::connections` holds them for others who have to reach the same registries, such as the [Docker of a machine](../docker/README.md#072-registries). `Connection::Http` sends the login unencrypted. `docker login` refuses a registry over HTTP that `daemon.json` does not list under `insecure-registries`, so add its login to `config.json` by hand: `{ "auths": { "registry.internal:5000": { "auth": "<base64 of user:password>" } } }`.

`Connection::Authority` takes the PEM certificates of the authority that signed the registry's own. It trusts them for that registry and its token service alone, beside the authorities of the system.

Requests start without a login. The client looks one up when the registry refuses or limits a request (401, 403 and 429):
1. Nobody has signed in, and the request goes out as it is
2. Where the registry names a token service, that one gives a token without a login
3. When this is refused as well, the login signs in
4. When the login is refused, the client looks it up again and signs in with another one

Later requests to that repository go on with what the last one needed. Tokens that have ended or allow too little are renewed for the same login first, so a transfer outlasts both. Reading needs the right to pull, writing to push and pull. Many token services stand at another address. Only a registry over HTTP may name one over HTTP. From an encrypted registry, that is the error `RegistryError::UnencryptedTokenService`.

`Host` reads a name or an IP address with an optional port, such as `images.acme.test`, `192.0.2.7:5000`, `::1` and `[::1]:5000`. Image names in text cannot hold an IPv6 address, as their grammar has no brackets. For a registry at one, build the reference from its parts: `Reference::with_tag("[::1]:5000".to_owned(), "acme/shop".to_owned(), "1.4.0".to_owned())`.

### [03.1]-[LOGINS]

Entries in `AuthConfig::hosts` precede `DOCKER_AUTH_CONFIG`, and that document the file. Both use Docker's `config.json` format. Within each, a registry's `credHelpers` entry precedes its login in `auths`, and `credsStore` comes last.

For Docker Hub, the client looks under `https://index.docker.io/v1/` first, where Docker keeps the login, and then under `docker.io`. A login in `auths` under `index.docker.io` or `registry-1.docker.io` counts as one for `docker.io`. A document without a login leads to the next one. Unreadable logins and other errors of a helper end the lookup.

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

`Credential` has no `Serialize`, so a report or log cannot contain a login by accident. `Client::login` tells which login an image needs, for a program that pulls it by itself, such as a cluster.

## [04]-[REMOVE]

`removal` plans what can leave a repository, and `remove` carries that plan out.

```rust
use std::error::Error;

use oci_spec::distribution::Reference;
use zirbana_registry::{Client, PinnedImage};

async fn clean_up(client: &Client, repository: &Reference, releases: &[PinnedImage]) -> Result<(), Box<dyn Error>> {
    let keep = releases.iter().map(|image| image.digest.clone()).collect::<Vec<_>>();
    let removal = client.removal(repository, &keep, |manifest| manifest.annotations.get("example.owner").is_some_and(|owner| owner == "shop")).await?;
    removal.manifests.iter().for_each(|manifest| println!("{} {}", manifest.digest, manifest.tags.join(", ")));
    client.remove(removal).await?;
    Ok(())
}
```

- Digests you keep stay, with their platforms, attestations, signatures and lists of artifacts
- What the last argument refuses stays too, with all it needs, such as images of others in a shared repository. `Removal::refused` lists it
- That argument is asked about each manifest that has a tag or that no index names. Artifacts go with their image
- Plans end with an error when the repository lacks a digest to keep, or a manifest that a tag names cannot be read
- Annotate what you write, with `Layout::annotated` and `join`, to find it again here

`remove` reads the tags again before it deletes. An image that got or lost a tag since the plan stays, with all it needs, and so does what an image pushed since then consists of. The answer lists the manifests that left. Nothing leaves that the plan did not show, so somebody can approve it in between.

Manifests leave by digest, each after those that name it, and all their tags go with them. After a failure, `RegistryError::Removal` holds the digests that are left. Plan again to go on.

Only GitHub's registry lists manifests without a tag, and `Removal::lists_untagged` says so. Elsewhere, a plan finds what a tag, an index or an artifact leads to. The rest stays until the registry collects it, as do artifacts that only its own referrers API lists.

Registries take the `DELETE` of the distribution specification, or refuse with the kind `Unsupported`. `ghcr.io` deletes through the GitHub Packages API, whose token needs `read:packages` and `delete:packages`.

## [05]-[LAYOUTS]

`Layout` is a tar archive that holds an image for one platform or more. `Layout::pack` makes one from files, and equal files give an equal digest.

```rust
use std::error::Error;
use std::path::PathBuf;

use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, ConfigBuilder, Os};
use zirbana_registry::layout::Layer;
use zirbana_registry::{Client, Layout, PinnedImage, platforms};

async fn publish(client: &Client, reference: &Reference, program: PathBuf) -> Result<PinnedImage, Box<dyn Error>> {
    let platform = platforms::new(Os::Linux, Arch::ARM64, None);
    let config = ConfigBuilder::default().entrypoint(["/relay", "--port", "7000"].map(str::to_owned)).build()?;
    let layout = Layout::pack([(platform, config, move |files: &mut Layer<'_>| files.append_path_with_name(&program, "relay"))]).await?;
    Ok(client.publish(&layout, reference).await?)
}
```

`Layout::artifact` makes a manifest of your own media type, with a configuration and one layer or more. `Client::unpack` reads one back, with its layers in the same order. `Layout::annotated` adds annotations to either.

`Layout::read` takes the archive of `docker save` or of an OCI exporter as a stream. `publish` also writes the attestations such an archive holds beside its image.

`Layout::serve` lets a Docker Engine pull from a layout over HTTP. It asks for no sign-in, so bind the listener to a loopback address.

## [06]-[FAILURES]

`RegistryError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you:

| [INDEX] | [KIND]             | [MEANING]                                                                        |
| :-----: | :----------------- | :------------------------------------------------------------------------------- |
|  [01]   | `PermissionDenied` | Login or right is missing. For `RegistryError::Unauthorized`, no login was found |
|  [02]   | `ResourceBusy`     | Requests are limited. `RegistryError::RateLimited` has the pause to wait for     |
|  [03]   | `Interrupted`      | Later attempts can succeed                                                       |
|  [04]   | `NotFound`         | Nothing has this name or digest. A 404 with another reason is another kind       |
|  [05]   | `Unsupported`      | Registry does not offer the operation                                            |

Registries can hide a repository behind a 404, so `None` from `find` does not prove that a private image is absent.

## [07]-[MIRRORS_AND_COPIES]

What a digest names is read from the registry of the image first. When that fails, the client asks a mirror of the registry and then a repository with copies. When these fail too, you get the error of the registry.

- `Client::with_copies` names a repository of your own that may hold copies of images, each under its digest. It is asked after any failure
- `Client::with_mirrors` names a mirror of your own for any registry, such as a pull-through cache. `mirror.gcr.io` is the one of Docker Hub
- Mirrors learn the name of the image, so they are asked only when the registry limits its requests or cannot answer
- When the registry refuses the login or lacks the image, that answer counts
- Tags, lists of artifacts and removals come from the registry alone

`Client::pull` takes an engine that pulls by itself through the same places, each with its login, as [`zirbana-docker`](../docker/README.md) does. It asks what kind each failure is:

```rust
use oci_spec::distribution::Reference;
use zirbana_registry::{Client, Credential, PinnedImage, RegistryError};

async fn preload(client: &Client, image: &PinnedImage) -> Result<(), RegistryError> {
    client.pull(image, RegistryError::kind, |place, login| copy_to_edge(place.reference, login)).await
}

async fn copy_to_edge(image: Reference, login: Option<Credential>) -> Result<(), RegistryError> {
    println!("pulling {image} {}", if login.is_some() { "with its login" } else { "without a login" });
    Ok(())
}
```

## [08]-[LIMITS]

- Requests that were interrupted or came too often are repeated up to 3 times within some seconds, or after the pause the registry asks for
- When it asks for more than a minute, the call ends with that error
- Reads end after 2 minutes without an answer, and each part of an upload after 10
- Each registry gets up to 16 requests and 4 uploads at once. Layers go in parts of 4 MiB
- Docker credential lookup times out after 2 minutes. Blocking helpers can keep running after timeout or cancellation
- Layouts and unpacked layers are files in the folder `TMPDIR` names, or in `/tmp`, which is memory on some Linux distributions
- `unpack` reads no layers compressed with zstd

`Layout::serve` needs the feature `server`, which is on by default.

To build images, use [zirbana-build](../build/README.md), and to run them [zirbana-docker](../docker/README.md).
