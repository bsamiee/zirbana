use core::iter;
use std::{collections::HashMap, sync::Arc, sync::nonpoison::Mutex};

use bytes::Bytes;
use futures::{FutureExt, Stream, TryStreamExt, future, future::BoxFuture, stream, stream::BoxStream};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use sha2::{Sha256, digest::Update};
use tokio::sync::OnceCell;

use crate::errors::{RegistryError, digest};
use crate::manifest::{Manifest, ManifestDocument, Variant, decode_oci, encoded};
use crate::{credentials::Host, platforms, reference::PinnedImage, repository::Repository};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type BlobStream = BoxStream<'static, Result<Bytes, RegistryError>>;

pub(crate) trait ContentSource: Sync {
    fn repository(&self) -> Option<&Reference> { None }

    fn manifest(&self, id: &Digest) -> impl Future<Output = Result<ManifestDocument, RegistryError>> + Send;

    fn referrers(&self, _subject: &Digest, _artifact_type: Option<&str>) -> impl Future<Output = Result<Vec<Descriptor>, RegistryError>> + Send { async { Ok(Vec::new()) } }

    fn blob(&self, id: &Digest) -> impl Future<Output = Result<BlobStream, RegistryError>> + Send;

    fn bytes(&self, id: &Digest) -> impl Future<Output = Result<Bytes, RegistryError>> + Send {
        async { verified(self.blob(id).await?, id.clone()).map_ok(Vec::<u8>::from).try_concat().await.map(Bytes::from) }
    }

    fn variants<'read>(&'read self, document: &'read ManifestDocument) -> BoxFuture<'read, Result<Vec<Variant>, RegistryError>> {
        async move {
            let variants = match &document.manifest {
                Manifest::Image(image) if image.artifact_type().is_none() && matches!(image.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                    let config = image.config().digest();
                    vec![Variant { platform: decode_oci(config.as_ref(), &self.bytes(config).await?)?, manifest: document.digest.clone() }]
                }
                Manifest::Image(_) => Vec::new(),
                Manifest::Index(index) => {
                    let children = index.manifests().iter().filter(|child| child.artifact_type().is_none()).map(async |child| match child.platform().clone() {
                        Some(platform) => Ok(vec![Variant { platform, manifest: child.digest().clone() }]),
                        None => self.variants(&self.manifest(child.digest()).await?).await,
                    });
                    all(children).await?.into_iter().flatten().collect()
                }
            };
            Ok(variants.into_iter().filter(|variant| platforms::is_known(&variant.platform)).collect())
        }
        .boxed()
    }
}

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    target: &'copy Repository<'copy>,
    blobs: Mutex<HashMap<Digest, Arc<OnceCell<()>>>>,
}

impl<'copy, S: ContentSource> Transfer<'copy, S> {
    pub(crate) async fn publish(source: &'copy S, target: &'copy Repository<'copy>, document: &ManifestDocument) -> Result<PinnedImage, RegistryError> {
        let reference = &target.reference;
        let origin = source.repository().filter(|origin| Host::from(*origin) == Host::from(reference));
        match (reference.digest(), origin) {
            (Some(expected), _) if expected != document.digest.as_ref() => Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: document.digest.clone() }),
            (_, Some(origin)) if origin.repository() == reference.repository() => Ok(()),
            (_, origin) => {
                let transfer = Self { source, origin, target, blobs: Mutex::default() };
                let (dependencies, referrers) = future::join(transfer.copy_dependencies(document), transfer.copy_referrers(&document.digest)).await;
                dependencies.and(referrers)
            }
        }?;
        target.write_manifest(reference.tag(), document).await?;
        Ok(target.pin(document.digest.clone()))
    }

    fn copy_manifest<'part>(&'part self, id: &'part Digest) -> BoxFuture<'part, Result<(), RegistryError>> {
        let copying = async {
            let document = self.source.manifest(id).await?;
            self.copy_dependencies(&document).await?;
            match &document.manifest {
                Manifest::Image(_) if self.target.find(&self.target.at_digest(id)).await?.is_some() => Ok(()),
                Manifest::Image(_) | Manifest::Index(_) => self.target.write_manifest(None, &document).await,
            }
        };
        future::join(copying, self.copy_referrers(id)).map(|(manifest, referrers)| manifest.and(referrers)).boxed()
    }

    async fn copy_dependencies(&self, document: &ManifestDocument) -> Result<(), RegistryError> {
        match &document.manifest {
            Manifest::Image(image) => all(iter::chain([image.config()], image.layers()).map(|part| self.copy_blob(part))).await,
            Manifest::Index(index) => all(index.manifests().iter().map(|child| self.copy_manifest(child.digest()))).await,
        }
        .map(drop)
    }

    async fn copy_referrers(&self, subject: &Digest) -> Result<(), RegistryError> {
        let artifacts = self.source.referrers(subject, None).await?;
        all(artifacts.iter().map(|artifact| self.copy_manifest(artifact.digest()))).await?;
        self.target.index_referrers(subject, &artifacts).await
    }

    async fn copy_blob(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let copied = Arc::clone(self.blobs.lock().entry(descriptor.digest().clone()).or_default());
        copied.get_or_try_init(|| self.target.copy_blob(descriptor, self.source, self.origin)).await.copied()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn all<T>(pending: impl IntoIterator<Item = impl Future<Output = Result<T, RegistryError>>>) -> Result<Vec<T>, RegistryError> { future::join_all(pending).await.into_iter().collect() }

pub(crate) fn verified(chunks: BlobStream, id: Digest) -> impl Stream<Item = Result<Bytes, RegistryError>> + Send {
    stream::try_unfold((chunks, Sha256::default(), id), async |(mut rest, hash, expected)| match rest.try_next().await? {
        Some(bytes) => {
            let hash = hash.chain(&bytes);
            Ok(Some((bytes, (rest, hash, expected))))
        }
        None => match encoded(hash) {
            found if found == expected => Ok(None),
            found => Err(RegistryError::Content { expected, found }),
        },
    })
}
