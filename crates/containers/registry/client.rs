use core::time::Duration;
use core::{fmt, slice};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future;
use http::header::WWW_AUTHENTICATE;
use http_auth::parse_challenges;
use oci_client::client::{Certificate, CertificateEncoding, ClientConfig, ClientProtocol};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, Platform};
use reqwest::Url;
use serde::Deserialize;
use tokio::sync::{OnceCell, Semaphore};
use tokio::time::sleep;
#[cfg(feature = "layout")]
use {
    crate::layout::{self, Layout},
    serde::de::DeserializeOwned,
    std::io,
    tokio::task,
};

use crate::credentials::{AuthConfig, Credential, CredentialError, Host};
use crate::errors::{RegistryError, digest};
use crate::index::{Content, Document, Manifest, all, join, variants};
use crate::repository::Repository;
use crate::transfer::Transfer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct PinnedImage {
    pub reference: String,
    pub digest: Digest,
    pub credential: Option<Credential>,
}

impl PinnedImage {
    #[must_use]
    pub fn new(reference: &Reference, digest: Digest, credential: Option<Credential>) -> Self {
        let pinned = match reference.tag() {
            Some(tag) => Reference::with_tag_and_digest(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned(), digest.to_string()),
            None => reference.clone_with_digest(digest.to_string()),
        };
        Self { reference: pinned.whole(), digest, credential }
    }

    pub fn parse(image: &str) -> Result<Self, RegistryError> {
        let reference = parse(image)?;
        let pinned = digest(image, reference.digest().unwrap_or_default())?;
        Ok(Self::new(&reference, pinned, None))
    }

    pub fn with_digest(&self, digest: Digest) -> Result<Self, RegistryError> { Ok(Self::new(&parse(&self.reference)?.clone_with_digest(digest.to_string()), digest, self.credential.clone())) }

    #[must_use]
    pub fn mirror(&self) -> Option<String> {
        let mirror = mirrored(&parse(&self.reference).ok()?)?;
        Some(format!("{}/{}@{}", mirror.resolve_registry(), mirror.repository(), self.digest))
    }
}

impl TryFrom<String> for PinnedImage {
    type Error = RegistryError;

    fn try_from(image: String) -> Result<Self, RegistryError> { Self::parse(&image) }
}

impl fmt::Display for PinnedImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.reference)?;
        parse(&self.reference).iter().filter(|_| self.credential.is_some()).try_for_each(|reference| write!(out, " with the credential of {}", Host::from(reference)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Http,
    Authority(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Reading,
    Writing,
}

struct Transport {
    host: Host,
    access: Access,
    credential: Option<Credential>,
    token_service: Option<Url>,
    client: oci_client::Client,
}

#[derive(derive_more::Debug, Clone)]
pub struct Client {
    credentials: AuthConfig,
    connections: Arc<BTreeMap<Host, Connection>>,
    #[debug(skip)]
    answers: Arc<Mutex<HashMap<Host, Arc<OnceCell<Result<Option<Credential>, CredentialError>>>>>>,
    token_services: Arc<Mutex<HashMap<Host, Url>>>,
    #[debug(skip)]
    transports: Arc<Mutex<Vec<Transport>>>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    uploads: Arc<Semaphore>,
}

impl Client {
    #[must_use]
    pub fn new(credentials: AuthConfig) -> Self {
        let [reads, writes, uploads] = [16, 16, 4].map(|limit| Arc::new(Semaphore::new(limit)));
        Self { credentials, connections: Arc::default(), answers: Arc::default(), token_services: Arc::default(), transports: Arc::default(), reads, writes, uploads }
    }

    #[must_use]
    pub fn with_connections(self, connections: BTreeMap<Host, Connection>) -> Self { Self { connections: Arc::new(connections), token_services: Arc::default(), transports: Arc::default(), ..self } }

    #[must_use]
    pub const fn credentials(&self) -> &AuthConfig { &self.credentials }

    // --- [READING]

    pub async fn resolve_all<'read>(&self, references: impl IntoIterator<Item = &'read Reference>) -> HashMap<&'read Reference, Result<(PinnedImage, Vec<Platform>), RegistryError>> {
        let distinct = references.into_iter().collect::<HashSet<_>>();
        future::join_all(distinct.into_iter().map(async |reference| (reference, self.resolve(reference).await))).await.into_iter().collect()
    }

    pub async fn resolve(&self, reference: &Reference) -> Result<(PinnedImage, Vec<Platform>), RegistryError> {
        let (source, root) = self.open(reference, None).await?;
        let platforms = variants(&source, &root).await?.into_iter().map(|variant| variant.platform).collect();
        Ok((source.pinned(root.digest), platforms))
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<PinnedImage>, RegistryError> {
        match self.read(reference, None, async |source| Ok(source.pinned(source.identify().await?))).await {
            Err(absent) if absent.is_missing() => Ok(None),
            found => found.map(Some),
        }
    }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        self.read(&parse(&image.reference)?, image.credential.as_ref(), async |source| source.referrers(&image.digest, artifact_type).await).await
    }

    #[cfg(feature = "layout")]
    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, &mut layout::Files) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let (source, root) = self.open(&parse(&image.reference)?, image.credential.as_ref()).await?;
        let refused = || RegistryError::Artifact { image: image.reference.clone() };
        let Manifest::Image(manifest) = root.manifest else { return Err(refused()) };
        let [layer] = manifest.layers().as_slice() else { return Err(refused()) };
        let (configuration, content) = future::join(source.json::<C>(manifest.config()), source.fetch(layer)).await;
        let (configuration, content) = (configuration?, content?);
        let media_type = layer.media_type().clone();
        let visiting = task::spawn_blocking(move || visit(&configuration, &mut layout::files(&media_type, content)?).map(|visited| (configuration, visited)));
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    async fn open(&self, reference: &Reference, held: Option<&Credential>) -> Result<(Repository<'_>, Document), RegistryError> {
        let opened = self.read(reference, held, async |source| {
            let root = source.read(&source.reference).await?;
            Ok((source, root))
        });
        let (mut source, root) = opened.await?;
        source.waits = true;
        Ok((source, root))
    }

    async fn read<'client, T>(&'client self, reference: &Reference, held: Option<&Credential>, operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        match (self.signed_in(Access::Reading, reference, held.cloned(), &operation).await, mirrored(reference)) {
            (Err(failed), Some(mirror)) if failed.is_transient() => operation(self.repository(Access::Reading, &mirror, None, true).await?).await.map_err(|_| failed),
            (answered, _) => answered,
        }
    }

    // --- [WRITING]

    #[cfg(feature = "layout")]
    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> {
        self.write(target, async |repository| Transfer::new(&**layout.content(), None, &repository, &self.uploads).publish(layout.root()).await).await
    }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let (source, root) = self.open(&parse(&image.reference)?, image.credential.as_ref()).await?;
        self.write(target, async |repository| Transfer::new(&source, origin(&source, target), &repository, &self.uploads).publish(&root).await).await
    }

    pub async fn claim<E: From<RegistryError>>(&self, tag: &Reference, make: impl AsyncFnOnce() -> Result<Digest, E>) -> Result<PinnedImage, E> {
        const OTHER_WRITERS: Duration = Duration::from_secs(2);
        let named = match self.find(tag).await? {
            Some(named) => Ok(named),
            None => {
                let digest = make().await?;
                let naming = self.write(tag, async |target| {
                    let image = target.read(&target.at(&digest)).await?;
                    match self.find(tag).await? {
                        Some(named) => Ok(named),
                        None => target.write(tag.tag(), &image).await.map(|()| target.pinned(image.digest)),
                    }
                });
                naming.await
            }
        };
        sleep(OTHER_WRITERS).await;
        Ok(self.find(tag).await?.map_or(named, Ok)?)
    }

    pub async fn join(&self, repository: &Reference, images: &[Digest]) -> Result<PinnedImage, RegistryError> {
        self.write(repository, async |target| {
            let parts = all(images.iter().map(async |id| {
                let document = target.read(&target.at(id)).await?;
                let found = variants(&target, &document).await?;
                Ok::<_, RegistryError>((document, found))
            }));
            let index = join(parts.await?)?;
            target.write(None, &index).await?;
            Ok(PinnedImage::new(&target.at(&index.digest), index.digest, target.credential.clone()))
        })
        .await
    }

    pub async fn attach(&self, image: &PinnedImage, artifact: &PinnedImage) -> Result<PinnedImage, RegistryError> {
        let (subject, artifact_reference) = (parse(&image.reference)?, parse(&artifact.reference)?);
        let (held, opened) = future::join(self.open(&subject, image.credential.as_ref()), self.open(&artifact_reference, artifact.credential.as_ref())).await;
        let ((_, held), (source, root)) = (held?, opened?);
        let Manifest::Image(mut manifest) = root.manifest else { return Err(RegistryError::Artifact { image: artifact.reference.clone() }) };
        manifest.set_subject(Some(held.descriptor()?));
        let (artifact_type, annotations) = (manifest.artifact_type().clone().or_else(|| Some(manifest.config().media_type().clone())), manifest.annotations().clone());
        let document = Document::new(Manifest::Image(manifest))?;
        let mut entry = document.descriptor()?;
        entry.set_artifact_type(artifact_type).set_annotations(annotations);
        self.write(&subject.clone_with_digest(document.digest.to_string()), async |target| {
            let attached = Transfer::new(&source, origin(&source, &subject), &target, &self.uploads).publish(&document).await?;
            target.refer(&held.digest, slice::from_ref(&entry)).await?;
            Ok(attached)
        })
        .await
    }

    async fn write<'client, T>(&'client self, reference: &Reference, operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        let held = self.credential(&Host::from(reference), None).await.unwrap_or_default();
        self.signed_in(Access::Writing, reference, held, &operation).await
    }

    // --- [ACCESS]

    async fn signed_in<'client, T>(
        &'client self,
        access: Access,
        reference: &Reference,
        held: Option<Credential>,
        operation: &impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        let host = Host::from(reference);
        let (mut waits, mut credential, mut sign_ins) = (held.is_some(), held, 0..2);
        loop {
            let is_located = self.token_services.lock().contains_key(&host);
            let repository = self.repository(access, reference, credential.clone(), waits).await?;
            match Box::pin(operation(repository)).await {
                Err(refused) if refused.is_untrusted() && !is_located => {
                    let service = token_service(&host, self.connections.get(&host)).await.ok_or(refused)?;
                    self.token_services.lock().insert(host.clone(), service);
                }
                Err(refused) if (refused.is_unauthorized() || (refused.is_rate_limited() && !waits)) && sign_ins.next().is_some() => match self.credential(&host, credential.as_ref()).await {
                    Ok(Some(other)) if credential.as_ref() != Some(&other) => (credential, waits) = (Some(other), true),
                    Err(unread) if refused.is_unauthorized() => return Err(unread.into()),
                    _ if refused.is_rate_limited() && mirrored(reference).is_none() => waits = true,
                    _ => return Err(refused),
                },
                settled => return settled,
            }
        }
    }

    async fn credential(&self, host: &Host, refused: Option<&Credential>) -> Result<Option<Credential>, CredentialError> {
        let answer = {
            let mut answers = self.answers.lock();
            let answer = answers.entry(host.clone()).or_default();
            if refused.is_some_and(|refused| matches!(answer.get(), Some(Ok(Some(known))) if known == refused)) {
                *answer = Arc::default();
            }
            Arc::clone(answer)
        };
        answer.get_or_init(|| self.credentials.find(host)).await.clone()
    }

    async fn repository(&self, access: Access, reference: &Reference, credential: Option<Credential>, waits: bool) -> Result<Repository<'_>, RegistryError> {
        let client = self.transport(access, Host::from(reference), credential.clone())?;
        let requests = if access == Access::Reading { &self.reads } else { &self.writes };
        Ok(Repository::new(client, reference.clone(), credential, requests, waits).await)
    }

    fn transport(&self, access: Access, host: Host, credential: Option<Credential>) -> Result<oci_client::Client, RegistryError> {
        let token_service = self.token_services.lock().get(&host).cloned();
        let mut transports = self.transports.lock();
        if let Some(held) = transports.iter().find(|held| held.host == host && held.access == access && held.credential == credential && held.token_service == token_service) {
            return Ok(held.client.clone());
        }
        let (protocol, authority) = match self.connections.get(&host) {
            Some(Connection::Authority(certificate)) => (ClientProtocol::Https, Some(Certificate { encoding: CertificateEncoding::Pem, data: certificate.clone().into_bytes() })),
            Some(Connection::Http) => (ClientProtocol::Http, None),
            None => (if host.is_loopback() { ClientProtocol::Http } else { ClientProtocol::Https }, None),
        };
        let config = ClientConfig {
            platform_resolver: None,
            protocol,
            extra_root_certificates: authority.into_iter().collect(),
            trusted_token_origins: HashMap::from([(host.to_string(), token_service.iter().cloned().collect())]),
            use_monolithic_push: true,
            connect_timeout: Some(Duration::from_secs(30)),
            read_timeout: (access == Access::Reading).then_some(Duration::from_mins(2)),
            ..ClientConfig::default()
        };
        let client = oci_client::Client::try_from(config).map_err(|source| RegistryError::Client { source: Box::new(source) })?;
        transports.push(Transport { host, access, credential, token_service, client: client.clone() });
        Ok(client)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse(image: &str) -> Result<Reference, RegistryError> { image.parse().map_err(|source| RegistryError::Reference { image: image.to_owned(), source }) }

fn origin<'source>(source: &'source Repository<'_>, target: &Reference) -> Option<&'source Reference> { Some(&source.reference).filter(|from| Host::from(*from) == Host::from(target)) }

fn mirrored(reference: &Reference) -> Option<Reference> {
    let mut mirror = reference.clone();
    mirror.set_mirror_registry("mirror.gcr.io".to_owned());
    (reference.digest().is_some() && Host::from(reference) == Host::DOCKER_HUB).then_some(mirror)
}

async fn token_service(host: &Host, connection: Option<&Connection>) -> Option<Url> {
    let certificates = match connection {
        Some(Connection::Authority(certificate)) => reqwest::Certificate::from_pem_bundle(certificate.as_bytes()).ok()?,
        Some(Connection::Http) | None => Vec::new(),
    };
    let client = reqwest::Client::builder().tls_certs_merge(certificates).build().ok()?;
    let answered = client.get(format!("https://{host}/v2/")).send().await.ok()?;
    let challenges = parse_challenges(answered.headers().get(WWW_AUTHENTICATE)?.to_str().ok()?).ok()?;
    let (_, realm) = challenges.iter().flat_map(|challenge| &challenge.params).find(|(name, _)| name.eq_ignore_ascii_case("realm"))?;
    realm.to_unescaped().parse::<Url>().ok()?.join("/").ok()
}
