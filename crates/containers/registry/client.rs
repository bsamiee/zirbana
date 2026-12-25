use core::time::Duration;
use core::{fmt, slice};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, future};
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, Platform, Sha256Digest};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{OnceCell, Semaphore};
use tokio::time::sleep;
#[cfg(feature = "layout")]
use {
    crate::layout::{self, Layout},
    serde::de::DeserializeOwned,
    std::io,
    tokio::task,
};

use crate::credentials::{AuthConfig, Credential, Host, HostCredential};
use crate::errors::RegistryError;
use crate::index::{Content, Document, Manifest, Variant, all, attested, is_index, join, select, variants};
use crate::repository::Repository;
use crate::transfer::{Transfer, Uploads};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct PinnedImage {
    pub reference: String,
    pub digest: Digest,
    pub credential: Option<HostCredential>,
}

impl PinnedImage {
    #[must_use]
    pub fn new(reference: &Reference, digest: Digest, credential: Option<HostCredential>) -> Self {
        let pinned = match reference.tag() {
            Some(tag) => Reference::with_tag_and_digest(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned(), digest.to_string()),
            None => reference.clone_with_digest(digest.to_string()),
        };
        Self { reference: pinned.whole(), digest, credential }
    }

    pub fn parse(image: &str) -> Result<Self, RegistryError> {
        let reference = parse(image)?;
        let stated = reference.digest().unwrap_or_default();
        let pinned = stated.strip_prefix("sha256:").unwrap_or(stated).parse::<Sha256Digest>();
        let digest = pinned.map_err(|source| RegistryError::Digest { subject: image.to_owned(), found: stated.to_owned(), source })?;
        Ok(Self::new(&reference, digest.into(), None))
    }

    pub fn with_digest(&self, digest: Digest) -> Result<Self, RegistryError> { Ok(Self::new(&parse(&self.reference)?.clone_with_digest(digest.to_string()), digest, self.credential.clone())) }
}

impl TryFrom<String> for PinnedImage {
    type Error = RegistryError;

    fn try_from(image: String) -> Result<Self, RegistryError> { Self::parse(&image) }
}

impl fmt::Display for PinnedImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.reference)?;
        self.credential.iter().try_for_each(|HostCredential { host, .. }| write!(out, " with the credential of {host}"))
    }
}

#[derive(Debug)]
pub struct InspectedImage {
    pub image: PinnedImage,
    pub variants: Vec<Variant>,
}

impl InspectedImage {
    pub fn variant(&self, platform: &Platform) -> Result<&Variant, RegistryError> { select(&self.variants, platform) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Access {
    Reading,
    Writing,
}

#[derive(PartialEq, Eq, Hash)]
struct Account {
    host: Host,
    user: Option<String>,
    access: Access,
}

struct Transport {
    credential: Option<Credential>,
    client: oci_client::Client,
}

#[derive(Debug, Default)]
struct Lookup(OnceCell<Result<Option<HostCredential>, Arc<RegistryError>>>);

#[derive(derive_more::Debug, Clone)]
pub struct Client {
    #[debug(skip)]
    options: Arc<dyn Fn() -> ClientConfig + Send + Sync>,
    #[debug(skip)]
    transports: Arc<Mutex<HashMap<Account, Transport>>>,
    credentials: AuthConfig,
    answers: Arc<Mutex<HashMap<Host, Arc<Lookup>>>>,
    mirrors: BTreeMap<Host, Host>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    uploads: Arc<Uploads>,
}

impl Client {
    #[must_use]
    pub fn new(credentials: AuthConfig) -> Self {
        let options = || ClientConfig { connect_timeout: Some(Duration::from_secs(30)), read_timeout: Some(Duration::from_mins(2)), max_concurrent_upload: 4, ..ClientConfig::default() };
        Self::with_config(options, credentials, BTreeMap::from([(Host::DOCKER_HUB, Host::GOOGLE_MIRROR)]))
    }

    #[must_use]
    pub fn with_config(options: impl Fn() -> ClientConfig + Send + Sync + 'static, credentials: AuthConfig, mirrors: BTreeMap<Host, Host>) -> Self {
        let ClientConfig { max_concurrent_download, max_concurrent_upload, .. } = options();
        let [reads, writes] = [(); 2].map(|()| Arc::new(Semaphore::new(max_concurrent_download)));
        let uploads = Arc::new(Uploads::new(max_concurrent_upload));
        Self { options: Arc::new(options), transports: Arc::default(), credentials, answers: Arc::default(), mirrors, reads, writes, uploads }
    }

    #[must_use]
    pub const fn credentials(&self) -> &AuthConfig { &self.credentials }

    pub async fn authorize(&self, image: PinnedImage) -> Result<PinnedImage, RegistryError> {
        let credential = self.credential(&Host::from(&parse(&image.reference)?), |_| false).await?;
        Ok(PinnedImage { credential, ..image })
    }

    // --- [READING]

    pub async fn resolve_all<'read>(&self, references: impl IntoIterator<Item = &'read Reference>) -> HashMap<&'read Reference, Result<(PinnedImage, Vec<Platform>), RegistryError>> {
        let distinct = references.into_iter().collect::<HashSet<_>>();
        future::join_all(distinct.into_iter().map(async |reference| (reference, self.resolve(reference).await))).await.into_iter().collect()
    }

    pub async fn resolve(&self, reference: &Reference) -> Result<(PinnedImage, Vec<Platform>), RegistryError> {
        self.root(reference, None, async |source, root| {
            let platforms = match root.platforms() {
                Some(platforms) => platforms,
                None => variants(&source, &root, None).await?.into_iter().map(|variant| variant.platform).collect(),
            };
            Ok((source.pinned(root.digest), platforms))
        })
        .await
    }

    pub async fn inspect(&self, reference: &Reference) -> Result<InspectedImage, RegistryError> {
        self.root(reference, None, async |source, root| {
            let variants = variants(&source, &root, None).await?;
            Ok(InspectedImage { image: source.pinned(root.digest), variants })
        })
        .await
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<PinnedImage>, RegistryError> {
        match self.read(reference, None, async |source| Ok(source.pinned(source.identify(&source.reference).await?))).await {
            Err(absent) if absent.is_missing() => Ok(None),
            found => found.map(Some),
        }
    }

    pub async fn tags(&self, reference: &Reference) -> Result<Vec<String>, RegistryError> { self.read(reference, None, async |source| source.tags().await).await }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        self.read(&parse(&image.reference)?, image.credential.as_ref(), async |source| {
            let subject = source.at(&image.digest);
            let (held, listed) = future::join(source.identify(&subject), source.referrers(&image.digest, artifact_type)).await;
            held.and(listed).map(|listed| listed.manifests().clone())
        })
        .await
    }

    pub async fn attestations(&self, image: &PinnedImage, variant: &Variant) -> Result<Vec<Value>, RegistryError> {
        self.open(image, async |source, root| {
            let stated = root.manifest.manifests().iter().filter(|entry| attested(entry) == Some(variant.manifest.as_ref()));
            let statements = all(stated.map(async |entry| match source.manifest(entry).await?.manifest {
                Manifest::Image(attestation) => all(attestation.layers().iter().map(|layer| source.json::<Value>(layer))).await,
                Manifest::Index(_) => Ok(Vec::new()),
            }));
            Ok(statements.await?.concat())
        })
        .await
    }

    #[cfg(feature = "layout")]
    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, &mut layout::Files) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let fetched = self.open(image, async |source, root| {
            let Manifest::Image(manifest) = root.manifest else { return Err(RegistryError::Index { image: image.reference.clone() }) };
            let layers = all(manifest.layers().iter().map(async |layer| Ok::<_, RegistryError>((layer.media_type().clone(), source.fetch(layer).await?))));
            let (configuration, layers) = future::join(source.json::<C>(manifest.config()), layers).await;
            Ok((configuration?, layers?))
        });
        let (configuration, layers) = fetched.await?;
        let visiting = task::spawn_blocking(move || visit(&configuration, &mut layout::files(layers)?).map(|visited| (configuration, visited)));
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    async fn open<'client, T>(&'client self, image: &PinnedImage, operation: impl AsyncFn(Repository<'client>, Document) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        self.root(&parse(&image.reference)?, image.credential.as_ref(), operation).await
    }

    async fn root<'client, T>(
        &'client self,
        reference: &Reference,
        held: Option<&HostCredential>,
        operation: impl AsyncFn(Repository<'client>, Document) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        self.read(reference, held, async |source| {
            let root = source.read(&source.reference).await?;
            operation(source, root).await
        })
        .await
    }

    async fn read<'client, T>(
        &'client self,
        reference: &Reference,
        held: Option<&HostCredential>,
        operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        let host = Host::from(reference);
        let mirrored = reference.digest().zip(self.mirrors.get(&host)).map(|(digest, mirror)| Reference::with_digest(mirror.to_string(), reference.repository().to_owned(), digest.to_owned()));
        let reading = async |target: Reference, credential: Option<HostCredential>| operation(self.repository(Access::Reading, target, credential).await?).await;
        match (self.attempt(&host, held.cloned(), async |credential| reading(reference.clone(), credential).await).await, mirrored) {
            (Err(limited), Some(mirror)) if limited.is_rate_limited() => reading(mirror, None).await.map_err(|_| limited),
            (answered, _) => answered,
        }
    }

    // --- [WRITING]

    #[cfg(feature = "layout")]
    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let root = layout.root().await?;
        self.write(target, async |repository| Transfer::new(&**layout.content(), None, &repository, &self.uploads).publish(&root).await).await
    }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let (source, root) = self.open(image, async |source, root| Ok((source, root))).await?;
        self.place(&source, &root, target).await
    }

    pub async fn claim(&self, image: &PinnedImage, tag: &Reference) -> Result<PinnedImage, RegistryError> {
        const OTHER_WRITERS: Duration = Duration::from_secs(2);
        if let Some(held) = self.find(tag).await? {
            return Ok(held);
        }
        let (source, root) = self.open(image, async |source, root| Ok((source, root))).await?;
        let PinnedImage { digest, credential, .. } = self.place(&source, &root, &tag.clone_with_digest(root.digest.to_string())).await?;
        if let Some(held) = self.find(tag).await? {
            return Ok(held);
        }
        let named = self.write(tag, async |target| target.write(&target.reference, &root).await).await;
        sleep(OTHER_WRITERS).await;
        match (named, self.find(tag).await) {
            (_, Ok(Some(held))) => Ok(held),
            (Err(refused), _) | (Ok(()), Err(refused)) => Err(refused),
            (Ok(()), Ok(None)) => Ok(PinnedImage::new(tag, digest, credential)),
        }
    }

    pub async fn join(&self, repository: &Reference, images: &[Digest]) -> Result<PinnedImage, RegistryError> {
        self.write(repository, async |target| {
            let parts = all(images.iter().map(async |id| {
                let document = target.read(&target.at(id)).await?;
                let found = variants(&target, &document, None).await?;
                found.first().ok_or_else(|| RegistryError::Unrunnable { image: id.clone() })?;
                Ok::<_, RegistryError>((document.entries(&found)?, found))
            }));
            let index = join(parts.await?)?;
            let reference = target.at(&index.digest);
            target.write(&reference, &index).await?;
            Ok(PinnedImage::new(&reference, index.digest, target.credential.clone()))
        })
        .await
    }

    pub async fn attach(&self, image: &PinnedImage, artifact: &PinnedImage) -> Result<PinnedImage, RegistryError> {
        let (subject, opened) = future::join(self.open(image, async |_, subject| subject.descriptor()), self.open(artifact, async |source, root| Ok((source, root)))).await;
        let (subject, (source, root)) = (subject?, opened?);
        let Manifest::Image(mut manifest) = root.manifest else { return Err(RegistryError::Index { image: artifact.reference.clone() }) };
        manifest.set_subject(Some(subject.clone()));
        let (artifact_type, annotations) = (manifest.artifact_type().clone().or_else(|| Some(manifest.config().media_type().clone())), manifest.annotations().clone());
        let document = Document::new(Manifest::Image(manifest))?;
        let mut entry = document.descriptor()?;
        entry.set_artifact_type(artifact_type).set_annotations(annotations);
        self.write(&parse(&image.reference)?.clone_with_digest(document.digest.to_string()), async |target| {
            let attached = Transfer::new(&source, origin(&source, &target), &target, &self.uploads).publish(&document).await?;
            target.refer(subject.digest(), slice::from_ref(&entry)).await?;
            Ok(attached)
        })
        .await
    }

    async fn place(&self, source: &Repository<'_>, root: &Document, target: &Reference) -> Result<PinnedImage, RegistryError> {
        self.write(target, async |repository| {
            let origin = origin(source, &repository);
            let transfer = Transfer::new(source, origin, &repository, &self.uploads);
            if origin.is_none_or(|from| from.repository() != repository.reference.repository()) {
                refer(source, &transfer, &repository, &root.descriptor()?).await?;
            }
            transfer.publish(root).await
        })
        .await
    }

    async fn write<'client, T>(&'client self, reference: &Reference, operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        let host = Host::from(reference);
        let held = self.credential(&host, |_| false).await.unwrap_or_default();
        self.attempt(&host, held, async |credential| operation(self.repository(Access::Writing, reference.clone(), credential).await?).await).await
    }

    // --- [ACCESS]

    async fn attempt<T>(&self, host: &Host, first: Option<HostCredential>, operation: impl AsyncFn(Option<HostCredential>) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        let once = async |credential: Option<HostCredential>| Box::pin(operation(credential.clone())).await.map_err(|refused| (credential, refused));
        let again = async |outcome: Result<T, (Option<HostCredential>, RegistryError)>| match outcome {
            Err((used, refused)) if refused.is_unauthorized() || (used.is_none() && (refused.is_rate_limited() || refused.is_missing())) =>
                match self.credential(host, |known| refused.is_unauthorized() && known == used.as_ref()).await {
                    Ok(found) if found != used => once(found).await,
                    Err(unread) if refused.is_unauthorized() => Err((used, unread)),
                    Ok(_) | Err(_) => Err((used, refused)),
                },
            settled => settled,
        };
        let signed = again(once(first).await).await;
        again(signed).await.map_err(|(_, refused)| refused)
    }

    async fn credential(&self, host: &Host, is_refused: impl Fn(Option<&HostCredential>) -> bool) -> Result<Option<HostCredential>, RegistryError> {
        let answer = {
            let mut answers = self.answers.lock();
            let held = answers.entry(host.clone()).or_default();
            let is_spent = match held.0.get() {
                Some(Ok(known)) => is_refused(known.as_ref()),
                Some(Err(_)) => true,
                None => false,
            };
            if is_spent {
                *held = Arc::default();
            }
            Arc::clone(held)
        };
        answer.0.get_or_init(async || self.credentials.find(host).await.map_err(Arc::new)).await.clone().map_err(RegistryError::Shared)
    }

    async fn repository(&self, access: Access, reference: Reference, credential: Option<HostCredential>) -> Result<Repository<'_>, RegistryError> {
        let transport = self.transport(access, Host::from(&reference), credential.as_ref().map(|held| &held.credential))?;
        let requests = match access {
            Access::Reading => &self.reads,
            Access::Writing => &self.writes,
        };
        Ok(Repository::new(transport, reference, credential, requests).await)
    }

    fn transport(&self, access: Access, host: Host, credential: Option<&Credential>) -> Result<oci_client::Client, RegistryError> {
        const TOKEN_SERVICES: [(&str, &str); 3] =
            [("docker.elastic.co", "https://docker-auth.elastic.co"), ("registry.digitalocean.com", "https://api.digitalocean.com"), ("registry.gitlab.com", "https://gitlab.com")];
        let is_loopback = host.is_loopback();
        let user = credential.map(|held| match held {
            Credential::Password(user, _) => user.clone(),
            Credential::Identity(_) | Credential::Bearer(_) => String::new(),
        });
        match self.transports.lock().entry(Account { host, user, access }) {
            Entry::Occupied(held) if held.get().credential.as_ref() == credential => Ok(held.get().client.clone()),
            entry => {
                let stated = (self.options)();
                let known = TOKEN_SERVICES.into_iter().filter_map(|(registry, origin)| Some((registry.to_owned(), vec![origin.parse().ok()?])));
                let config = ClientConfig {
                    platform_resolver: None,
                    protocol: if is_loopback { ClientProtocol::Http } else { stated.protocol },
                    trusted_token_origins: known.chain(stated.trusted_token_origins).collect(),
                    use_monolithic_push: access == Access::Writing,
                    read_timeout: stated.read_timeout.filter(|_| access == Access::Reading),
                    ..stated
                };
                let client = oci_client::Client::try_from(config).map_err(|source| RegistryError::Client { source: Box::new(source) })?;
                entry.insert_entry(Transport { credential: credential.cloned(), client: client.clone() });
                Ok(client)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse(image: &str) -> Result<Reference, RegistryError> { image.parse().map_err(|source| RegistryError::Reference { image: image.to_owned(), source }) }

fn origin<'source>(source: &'source Repository<'_>, target: &Repository<'_>) -> Option<&'source Reference> { Some(&source.reference).filter(|from| Host::from(*from) == Host::from(&target.reference)) }

fn refer<'copy>(
    source: &'copy Repository<'_>,
    transfer: &'copy Transfer<'_, Repository<'_>>,
    target: &'copy Repository<'_>,
    subject: &'copy Descriptor,
) -> BoxFuture<'copy, Result<(), RegistryError>> {
    async move {
        let listed = source.referrers(subject.digest(), None).await?;
        let document = OptionFuture::from(is_index(subject.media_type()).then(|| source.manifest(subject))).await.transpose()?;
        let children = document.iter().flat_map(|document| document.manifest.manifests());
        all(listed.manifests().iter().map(|artifact| transfer.manifest(artifact))).await?;
        all(children.chain(listed.manifests()).map(|part| refer(source, transfer, target, part))).await?;
        match listed.manifests().as_slice() {
            [] => Ok(()),
            artifacts => target.refer(subject.digest(), artifacts).await,
        }
    }
    .boxed()
}
