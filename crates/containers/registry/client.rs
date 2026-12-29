use core::{fmt, slice, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::{sync::Arc, sync::nonpoison::Mutex};

use futures::future;
use http::header::WWW_AUTHENTICATE;
use http_auth::parse_challenges;
use itertools::Itertools;
use oci_client::client::{Certificate, CertificateEncoding, ClientConfig, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, Platform};
use reqwest::Url;
use serde::Deserialize;
use tokio::sync::{OnceCell, Semaphore};
use tokio::time::sleep;
#[cfg(feature = "layout")]
use {
    crate::layout::{self, Layout},
    crate::manifest::decode_document,
    serde::de::DeserializeOwned,
    std::io,
    tokio::task,
};

use crate::credentials::{AuthConfig, Credential, CredentialError, Host};
use crate::errors::{RegistryError, digest};
use crate::manifest::{ContentSource, Manifest, ManifestDocument, all};
use crate::{repository::Repository, transfer::Transfer};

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
        let reference = parse_reference(image)?;
        Ok(Self::new(&reference, digest(image, reference.digest().unwrap_or_default())?, None))
    }

    pub fn with_digest(&self, digest: Digest) -> Result<Self, RegistryError> {
        Ok(Self::new(&parse_reference(&self.reference)?.clone_with_digest(digest.to_string()), digest, self.credential.clone()))
    }

    #[must_use]
    pub fn mirror(&self) -> Option<String> { mirrored(&parse_reference(&self.reference).ok()?).map(|mirror| format!("{}/{}@{}", mirror.resolve_registry(), mirror.repository(), self.digest)) }
}

impl TryFrom<String> for PinnedImage {
    type Error = RegistryError;

    fn try_from(image: String) -> Result<Self, RegistryError> { Self::parse(&image) }
}

impl fmt::Display for PinnedImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.reference)?;
        parse_reference(&self.reference).iter().filter(|_| self.credential.is_some()).try_for_each(|reference| write!(out, " with the credential of {}", Host::from(reference)))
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

#[derive(derive_more::Debug, Default)]
struct Registry {
    #[debug(skip)]
    credential: Arc<OnceCell<Option<Credential>>>,
    token_service: Option<Url>,
    #[debug(skip)]
    transports: Vec<((Access, Option<Credential>, Option<Url>), oci_client::Client)>,
}

#[derive(Debug)]
pub struct Client {
    credentials: AuthConfig,
    connections: BTreeMap<Host, Connection> = BTreeMap::new(),
    registries: Mutex<BTreeMap<Host, Registry>> = Mutex::new(BTreeMap::new()),
    reads: Semaphore = Semaphore::const_new(16),
    writes: Semaphore = Semaphore::const_new(16),
    uploads: Semaphore = Semaphore::const_new(4),
}

impl Client {
    #[must_use]
    pub const fn new(credentials: AuthConfig) -> Self { Self { credentials, .. } }

    #[must_use]
    pub fn with_connections(self, connections: BTreeMap<Host, Connection>) -> Self { Self { connections, registries: Mutex::default(), ..self } }

    #[must_use]
    pub const fn credentials(&self) -> &AuthConfig { &self.credentials }

    // --- [READING]

    pub async fn resolve_all<'read>(&self, references: impl IntoIterator<Item = &'read Reference>) -> HashMap<&'read Reference, Result<(PinnedImage, Vec<Platform>), RegistryError>> {
        future::join_all(references.into_iter().unique().map(async |reference| (reference, self.resolve(reference).await))).await.into_iter().collect()
    }

    pub async fn resolve(&self, reference: &Reference) -> Result<(PinnedImage, Vec<Platform>), RegistryError> {
        self.read(reference, None, async |source| {
            let root = source.read_manifest(&source.reference).await?;
            let platforms = root.variants(&source).await?.into_iter().map(|variant| variant.platform).collect();
            Ok((source.pin(root.digest), platforms))
        })
        .await
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<PinnedImage>, RegistryError> {
        self.signed_in(Access::Reading, reference, None, async |source| Ok(source.manifest_digest(&source.reference).await?.map(|digest| source.pin(digest)))).await
    }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        self.signed_in(Access::Reading, &parse_reference(&image.reference)?, image.credential.clone(), async |source| source.referrers(&image.digest, artifact_type).await).await
    }

    #[cfg(feature = "layout")]
    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, &mut layout::Files) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let (configuration, media_type, content) = self
            .read(&parse_reference(&image.reference)?, image.credential.as_ref(), async |source| {
                let root = source.read_manifest(&source.reference).await?;
                match &root.manifest {
                    Manifest::Image(manifest) if let [layer] = manifest.layers().as_slice() => {
                        let config = manifest.config().digest();
                        let (configuration, content) = future::join(source.bytes(config), source.download_blob(layer)).await;
                        Ok((decode_document::<C>(config.as_ref(), &configuration?)?, layer.media_type().clone(), content?))
                    }
                    Manifest::Image(_) | Manifest::Index(_) => Err(RegistryError::Artifact { image: image.reference.clone() }),
                }
            })
            .await?;
        let visiting = task::spawn_blocking(move || visit(&configuration, &mut layout::files(&media_type, content)?).map(|visited| (configuration, visited)));
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    async fn open(&self, reference: &Reference, held: Option<&Credential>) -> Result<(Repository<'_>, ManifestDocument), RegistryError> {
        self.signed_in(Access::Reading, reference, held.cloned(), async |source| {
            let root = source.read_manifest(&source.reference).await?;
            Ok((Repository { waits: true, ..source }, root))
        })
        .await
    }

    async fn read<'client, T>(&'client self, reference: &Reference, held: Option<&Credential>, operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        match self.signed_in(Access::Reading, reference, held.cloned(), &operation).await {
            Err(failed)
                if failed.is_transient()
                    && let Some(mirror) = mirrored(reference) =>
                operation(self.repository(Access::Reading, &mirror, None, true).await?).await.map_err(|_| failed),
            answered => answered,
        }
    }

    // --- [WRITING]

    #[cfg(feature = "layout")]
    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> {
        self.write(target, async |repository| Transfer::publish(&*layout.blobs, &repository, &layout.root).await).await
    }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let (source, root) = self.open(&parse_reference(&image.reference)?, image.credential.as_ref()).await?;
        self.write(target, async |repository| Transfer::publish(&source, &repository, &root).await).await
    }

    pub async fn claim<E: From<RegistryError>>(&self, tag: &Reference, make: impl AsyncFnOnce() -> Result<Digest, E>) -> Result<PinnedImage, E> {
        const OTHER_WRITERS: Duration = Duration::from_secs(2);
        let named = match self.find(tag).await? {
            Some(named) => Ok(named),
            None => {
                let digest = make().await?;
                let naming = self.write(tag, async |target| {
                    let image = target.manifest(&digest).await?;
                    match self.find(tag).await? {
                        Some(named) => Ok(named),
                        None => target.write_manifest(tag.tag(), &image).await.map(|()| target.pin(image.digest)),
                    }
                });
                naming.await
            }
        };
        sleep(OTHER_WRITERS).await;
        self.find(tag).await?.map_or(named, Ok).map_err(E::from)
    }

    pub async fn join(&self, repository: &Reference, images: &[Digest]) -> Result<PinnedImage, RegistryError> {
        self.write(repository, async |target| {
            let parts = all(images.iter().map(async |id| {
                let document = target.manifest(id).await?;
                let found = document.variants(&target).await?;
                Ok::<_, RegistryError>((document, found))
            }));
            let (index, _) = ManifestDocument::join(parts.await?.iter().map(|(document, variants)| (document, variants.as_slice())))?;
            target.write_manifest(None, &index).await?;
            Ok(PinnedImage::new(&target.at_digest(&index.digest), index.digest, target.credential.clone()))
        })
        .await
    }

    pub async fn attach(&self, image: &PinnedImage, artifact: &PinnedImage) -> Result<PinnedImage, RegistryError> {
        let (subject, artifact_reference) = (parse_reference(&image.reference)?, parse_reference(&artifact.reference)?);
        let (held, opened) = future::join(self.open(&subject, image.credential.as_ref()), self.open(&artifact_reference, artifact.credential.as_ref())).await;
        let ((_, held), (source, root)) = (held?, opened?);
        let Manifest::Image(mut manifest) = root.manifest else { return Err(RegistryError::Artifact { image: artifact.reference.clone() }) };
        manifest.set_subject(Some(held.descriptor()));
        let (artifact_type, annotations) = (manifest.artifact_type().clone().or_else(|| Some(manifest.config().media_type().clone())), manifest.annotations().clone());
        let document = ManifestDocument::encode(Manifest::Image(manifest))?;
        let mut entry = document.descriptor();
        entry.set_artifact_type(artifact_type).set_annotations(annotations);
        self.write(&subject.clone_with_digest(document.digest.to_string()), async |target| {
            let attached = Transfer::publish(&source, &target, &document).await?;
            target.index_referrers(&held.digest, slice::from_ref(&entry)).await?;
            Ok(attached)
        })
        .await
    }

    async fn write<'client, T>(&'client self, reference: &Reference, operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>) -> Result<T, RegistryError> {
        let held = self.credential(&Host::from(reference), None).await?;
        self.signed_in(Access::Writing, reference, held, operation).await
    }

    // --- [ACCESS]

    async fn signed_in<'client, T>(
        &'client self,
        access: Access,
        reference: &Reference,
        held: Option<Credential>,
        operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        let host = Host::from(reference);
        let (mut waits, mut credential, mut discoveries, mut sign_ins) = (held.is_some(), held, 0..1, 0..2);
        loop {
            let repository = self.repository(access, reference, credential.clone(), waits).await?;
            match Box::pin(operation(repository)).await {
                Err(refused) if refused.is_untrusted() && discoveries.next().is_some() => {
                    let service = self.discover_token_service(&host).await.ok_or(refused)?;
                    self.registries.lock().entry(host.clone()).or_default().token_service = Some(service);
                }
                Err(refused) if refused.can_retry_with_credentials() && !(waits && refused.is_rate_limited()) && sign_ins.next().is_some() =>
                    match self.credential(&host, credential.as_ref()).await? {
                        Some(other) if credential.as_ref() != Some(&other) => (credential, waits) = (Some(other), true),
                        _ if refused.is_rate_limited() => waits = true,
                        _ => return Err(refused),
                    },
                settled => return settled,
            }
        }
    }

    async fn credential(&self, host: &Host, refused: Option<&Credential>) -> Result<Option<Credential>, CredentialError> {
        let cached = {
            let mut registries = self.registries.lock();
            let registry = registries.entry(host.clone()).or_default();
            if registry.credential.get().is_some_and(|known| known.is_none() || known.as_ref() == refused) {
                registry.transports.retain(|((_, credential, _), _)| credential.is_none() || credential.as_ref() != refused);
                registry.credential = Arc::default();
            }
            Arc::clone(&registry.credential)
        };
        cached.get_or_try_init(|| self.credentials.find(host)).await.cloned()
    }

    async fn repository(&self, access: Access, reference: &Reference, credential: Option<Credential>, waits: bool) -> Result<Repository<'_>, RegistryError> {
        let client = self.transport(access, &Host::from(reference), credential.as_ref())?;
        client.store_auth_if_needed(reference.resolve_registry(), &credential.as_ref().map_or(RegistryAuth::Anonymous, Into::into)).await;
        let requests = match access {
            Access::Reading => &self.reads,
            Access::Writing => &self.writes,
        };
        Ok(Repository { reference: reference.clone(), credential, client, requests, uploads: &self.uploads, waits })
    }

    fn transport(&self, access: Access, host: &Host, credential: Option<&Credential>) -> Result<oci_client::Client, RegistryError> {
        let mut registries = self.registries.lock();
        let registry = registries.entry(host.clone()).or_default();
        let key = (access, credential, registry.token_service.as_ref());
        if let Some((_, client)) = registry.transports.iter().find(|((mode, login, service), _)| (*mode, login.as_ref(), service.as_ref()) == key) {
            return Ok(client.clone());
        }
        let protocol = match self.connections.get(host) {
            Some(Connection::Http) => ClientProtocol::Http,
            None if host.is_loopback() => ClientProtocol::Http,
            Some(Connection::Authority(_)) | None => ClientProtocol::Https,
        };
        let config = ClientConfig {
            platform_resolver: None,
            protocol,
            extra_root_certificates: self.authority(host).into_iter().collect(),
            trusted_token_origins: HashMap::from([(host.to_string(), registry.token_service.iter().cloned().collect())]),
            use_monolithic_push: true,
            connect_timeout: Some(Duration::from_secs(30)),
            read_timeout: (access == Access::Reading).then_some(Duration::from_mins(2)),
            ..ClientConfig::default()
        };
        let client = oci_client::Client::try_from(config).map_err(|source| RegistryError::Client { source: Box::new(source) })?;
        registry.transports.push(((access, credential.cloned(), registry.token_service.clone()), client.clone()));
        Ok(client)
    }

    fn authority(&self, host: &Host) -> Option<Certificate> {
        match self.connections.get(host)? {
            Connection::Authority(certificate) => Some(Certificate { encoding: CertificateEncoding::Pem, data: certificate.clone().into_bytes() }),
            Connection::Http => None,
        }
    }

    async fn discover_token_service(&self, host: &Host) -> Option<Url> {
        let certificates = self.authority(host).iter().map(reqwest::Certificate::try_from).collect::<Result<Vec<_>, _>>().ok()?;
        let client = reqwest::Client::builder().tls_certs_merge(certificates).build().ok()?;
        let response = client.get(format!("https://{host}/v2/")).send().await.ok()?;
        let challenges = parse_challenges(response.headers().get(WWW_AUTHENTICATE)?.to_str().ok()?).ok()?;
        let (_, realm) = challenges.iter().flat_map(|challenge| &challenge.params).find(|(name, _)| name.eq_ignore_ascii_case("realm"))?;
        realm.to_unescaped().parse::<Url>().ok()?.join("/").ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse_reference(image: &str) -> Result<Reference, RegistryError> { image.parse().map_err(|source| RegistryError::Reference { image: image.to_owned(), source }) }

fn mirrored(reference: &Reference) -> Option<Reference> {
    (reference.digest().is_some() && Host::from(reference) == Host::DOCKER_HUB).then(|| {
        let mut mirror = reference.clone();
        mirror.set_mirror_registry("mirror.gcr.io".to_owned());
        mirror
    })
}
