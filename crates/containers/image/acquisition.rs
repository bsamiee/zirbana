use core::net::Ipv4Addr;
use core::{fmt, iter};
use std::collections::{HashMap, HashSet};

use bollard::auth::DockerCredentials;
use bollard::query_parameters::CreateImageOptions;
use bollard_stubs::models::ImageInspect;
use futures::TryStreamExt as _;
use itertools::{Either, Itertools as _};
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _, nev};
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Digest, Platform};
use secrecy::ExposeSecret as _;
use zirbana_docker::{Change, DIGEST, Daemon, Docker, ImageSelector, PIN, Steps, Store, gone};
use zirbana_document::{DOCKER_AUTH_CONFIG, Digests, Member, Name, Pin, Probe, Refusal, Registry, Secret, Subject, literal, pin};

use crate::ImageError;
use crate::registry::{AuthConfig, AuthConfigError, Credential};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub digest: Digest,
    pub source: ImageSource,
}

impl Image {
    #[must_use]
    pub fn resolve(member: Member) -> Self {
        let Pin { reference, digest } = pin(member);
        Self::from_reference(reference, digest)
    }

    #[must_use]
    pub fn from_reference(reference: &str, digest: &str) -> Self {
        Self { name: reference.to_owned(), digest: parse_pin(digest), source: ImageSource { reference: reference.to_owned(), signer: None } }
    }

    pub fn from_tunnel(backend: &Name, app: &Name, port: u16, digests: &Digests<Digest>, daemon: &Daemon) -> Result<Self, ImageError> {
        let held = held_digest(digests, daemon.store);
        let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
        daemon.loopback.ok_or(ImageError::Untunnelled).map(|()| Self { name: held.to_string(), digest: held.clone(), source: ImageSource { reference, signer: None } })
    }

    #[must_use]
    pub fn selector(&self) -> ImageSelector { ImageSelector { name: self.name.clone(), digest: self.digest.clone() } }
}

#[derive(Clone, PartialEq, Eq)]
pub struct RegistryAuth {
    pub host: Registry,
    pub credential: Credential,
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { host, credential: _ } = self;
        f.debug_struct("RegistryAuth").field("host", host).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authenticated {
    Anonymous { digest: Digest },
    Signed { digest: Digest, signer: RegistryAuth },
    Unauthorized { host: Registry },
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{reference}{}", signer.iter().format_with("", |RegistryAuth { host, credential: _ }, write| write(&format_args!(" signed by {host}"))))]
pub struct ImageSource {
    pub reference: String,
    pub signer: Option<RegistryAuth>,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Undigest {
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error("it names no digest")]
    Absent,
    #[error(transparent)]
    Digest(#[from] OciSpecError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolve_images<'reference, 'pull, R>(reads: R, decoded: Result<AuthConfig, AuthConfigError>) -> Result<HashMap<&'reference Reference, Image>, ImageError>
where R: IntoIterator<Item = (&'reference Reference, &'pull Authenticated)> {
    let read = |reference: &Reference, digest: &Digest, signer: Option<&RegistryAuth>| Image {
        name: reference.to_string(),
        digest: digest.clone(),
        source: ImageSource { reference: reference.to_string(), signer: signer.cloned() },
    };
    let (images, unsigned) = reads.into_iter().partition_map::<HashMap<_, _>, Vec<_>, _, _, _>(|(reference, pull)| match pull {
        Authenticated::Anonymous { digest } => Either::Left((reference, read(reference, digest, None))),
        Authenticated::Signed { digest, signer } => Either::Left((reference, read(reference, digest, Some(signer)))),
        Authenticated::Unauthorized { host } => Either::Right((reference.clone(), host.clone())),
    });
    let Some(unsigned) = NEVec::try_from_vec(unsigned.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).collect()) else { return Ok(images) };
    let unheld = |(reference, host): (Reference, Registry)| {
        let within = Box::new(Subject::Secret(Secret::Named(literal!(VariableName, DOCKER_AUTH_CONFIG))));
        Refusal::Unresolved { subject: Subject::Image(reference.to_string()), names: Subject::Registry(host), within }
    };
    Err(match decoded {
        Ok(AuthConfig { auths: _ }) => ImageError::Refused(unsigned.into_nonempty_iter().map(unheld).collect()),
        Err(error) => ImageError::Unsigned { pulls: unsigned, source: Box::new(error) },
    })
}

pub fn select_acquisitions<'image>(steps: &Steps, images: impl IntoIterator<Item = &'image Image>) -> Vec<Image> {
    let creates = steps.waves.iter().flatten().filter_map(|change| match change {
        Change::Create(made) | Change::Recreate(made) => Some(made),
        Change::CreateNetwork(_)
        | Change::RemoveNetwork { name: _ }
        | Change::CreateVolume { name: _, body: _ }
        | Change::Update { name: _, body: _ }
        | Change::Unchanged { name: _ }
        | Change::Remove { name: _ } => None,
    });
    let probed = creates
        .clone()
        .any(|row| {
            row.started
                && row.gate.as_ref().is_some_and(|gate| match gate.probe {
                    Probe::Http(_) | Probe::Tcp(_) => true,
                    Probe::Exec(_) => false,
                })
        })
        .then(|| Image::from_reference(PIN, DIGEST));
    let wanted = creates.map(|row| (row.image.name.as_str(), &row.image.digest)).collect::<HashSet<_>>();
    let chosen = images.into_iter().filter(|image| wanted.contains(&(image.name.as_str(), &image.digest))).cloned();
    chosen
        .chain(probed)
        .sorted_by(|left, right| (&left.name, left.digest.as_ref()).cmp(&(&right.name, right.digest.as_ref())))
        .dedup_by(|left, right| left.name == right.name && left.digest == right.digest)
        .collect()
}

pub async fn acquire(docker: &Docker, image: &Image) -> Result<(), NEVec<ImageError>> {
    let Image { name, digest, source: ImageSource { reference: pulled, signer } } = image;
    let carries = |held: ImageInspect| {
        let refused = |found: &str, source: Undigest| ImageError::Undigested { image: name.clone(), found: found.to_owned(), source };
        let id = held.id.as_deref().map(|id| id.parse::<Digest>().map_err(|source| refused(id, source.into())));
        let entries = held.repo_digests.iter().flatten().map(|entry| {
            let reference = entry.parse::<Reference>().map_err(|source| refused(entry, source.into()))?;
            let stated = reference.digest().ok_or_else(|| refused(entry, Undigest::Absent))?;
            stated.parse::<Digest>().map_err(|source| refused(entry, source.into()))
        });
        Ok::<_, ImageError>(iter::chain(id, entries).collect::<Result<Vec<_>, _>>()?.contains(digest))
    };
    let holding = async || Ok::<_, ImageError>(gone(docker.inspect_image(name).await)?.map(carries).transpose()?.unwrap_or(false));
    if holding().await? {
        return Ok(());
    }
    pull(docker, pulled, None, signer.as_ref()).await?;
    holding().await?.ok_or_else(|| nev![ImageError::Moved { image: pulled.clone(), digest: digest.clone() }])
}

#[expect(clippy::expect_used, reason = "Every digest a pin of this release names is `sha256:` and 64 lowercase hex digits, which `Digest` admits")]
fn parse_pin(pinned: &str) -> Digest { pinned.parse().expect("a pinned digest") }

pub(crate) const fn held_digest<D>(Digests { manifest, config }: &Digests<D>, store: Store) -> &D {
    match store {
        Store::Containerd => manifest,
        Store::Graph => config,
    }
}

pub(crate) fn spell_platform(platform: &Platform) -> String { format!("{}/{}", platform.os(), platform.architecture()) }

pub(crate) async fn pull(docker: &Docker, reference: &str, platform: Option<&Platform>, signer: Option<&RegistryAuth>) -> Result<(), ImageError> {
    let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform: platform.map_or_default(spell_platform), ..CreateImageOptions::default() };
    let credentials = signer.map(|RegistryAuth { host: _, credential }| DockerCredentials {
        username: Some(credential.user().to_owned()),
        password: Some(credential.token().expose_secret().to_owned()),
        ..DockerCredentials::default()
    });
    let pulling = docker.create_image(Some(options), None, credentials);
    pulling.try_for_each(async |_| Ok(())).await.map_err(|source| ImageError::from_registry(reference.to_owned(), source))
}
