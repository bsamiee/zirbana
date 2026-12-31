use core::fmt::Display;
use core::iter;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;

use bytes::Bytes;
use futures::{FutureExt, TryStreamExt, future, future::BoxFuture, stream::BoxStream};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};

use crate::connection::repeated;
use crate::credentials::Host;
use crate::errors::RegistryError;
use crate::manifest::{Contents, Document, Variant, decode_oci};
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum StandIn {
    Mirror,
    Copy,
}

impl StandIn {
    const fn follows(self, refusal: ErrorKind) -> bool {
        match self {
            Self::Mirror => !matches!(refusal, ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::Unsupported),
            Self::Copy => true,
        }
    }
}

pub(crate) type BlobStream = BoxStream<'static, Result<Bytes, RegistryError>>;

pub(crate) trait Content: Sync {
    fn manifest(&self, id: &Digest) -> impl Future<Output = Result<Document, RegistryError>> + Send;

    fn referrers(&self, subject: &Digest) -> impl Future<Output = Result<Vec<Descriptor>, RegistryError>> + Send;

    fn attachments(&self, _: &Digest) -> impl Future<Output = Result<Vec<(String, Digest)>, RegistryError>> + Send { core::future::ready(Ok(Vec::new())) }

    fn blob(&self, id: &Digest) -> impl Future<Output = Result<BlobStream, RegistryError>> + Send;

    fn mount_source(&self, _: &Host) -> Option<&Reference> { None }

    fn bytes(&self, id: &Digest) -> impl Future<Output = Result<Bytes, RegistryError>> + Send {
        async move { repeated(async || self.blob(id).await?.map_ok(Vec::<u8>::from).try_concat().await.map(Bytes::from)).await }
    }

    fn variants<'read>(&'read self, document: &'read Document) -> BoxFuture<'read, Result<Vec<Variant>, RegistryError>> {
        async move {
            let variants = match &document.manifest.contents {
                Contents::Image { config, .. } if document.manifest.artifact_type.is_none() && matches!(config.media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                    let config = config.digest();
                    vec![Variant { platform: decode_oci(config.as_ref(), &self.bytes(config).await?)?, manifest: document.digest.clone() }]
                }
                Contents::Image { .. } => Vec::new(),
                Contents::Index { manifests } => {
                    let children = manifests.iter().filter(|child| child.artifact_type().is_none()).map(async |child| match child.platform().clone() {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn all<T>(pending: impl IntoIterator<Item = impl Future<Output = Result<T, RegistryError>>>) -> Result<Vec<T>, RegistryError> { future::join_all(pending).await.into_iter().collect() }

pub(crate) async fn first_of<P, T, E: Display, F: Future<Output = Result<T, E>>>(origin: P, others: Vec<(StandIn, P)>, kind: impl Fn(&E) -> ErrorKind, ask: impl Fn(P) -> F) -> Result<T, E> {
    let mut answer = ask(origin).await;
    for (place, other) in others {
        answer = match answer {
            Err(refused) if place.follows(kind(&refused)) => ask(other).await.map_err(|failure| {
                tracing::debug!(?place, error = %failure, "another place has not answered with it either");
                refused
            }),
            settled => settled,
        };
    }
    answer
}

pub(crate) async fn walk<T, F: Future<Output = Result<(T, Vec<Digest>), RegistryError>>>(roots: HashSet<Digest>, read: impl Fn(Digest) -> F) -> Result<HashMap<Digest, T>, RegistryError> {
    let (mut nodes, mut pending) = (HashMap::new(), roots);
    while !pending.is_empty() {
        let reading = pending.drain().map(async |id| read(id.clone()).await.map(|(node, next)| ((id, node), next)));
        let (found, next): (Vec<_>, Vec<_>) = all(reading).await?.into_iter().unzip();
        nodes.extend(found);
        pending = next.into_iter().flatten().filter(|id| !nodes.contains_key(id)).collect();
    }
    Ok(nodes)
}

pub(crate) fn waves<'graph, T, I: IntoIterator<Item = &'graph Digest>>(nodes: &'graph HashMap<Digest, T>, named: impl Fn(&'graph T) -> I) -> Vec<Vec<&'graph T>> {
    let mut left = nodes.iter().collect::<HashMap<_, _>>();
    let next = || {
        let inner = left.values().flat_map(|&node| named(node)).collect::<HashSet<_>>();
        let wave = left.extract_if(|id, _| !inner.contains(id)).map(|(_, node)| node).collect::<Vec<_>>();
        (!wave.is_empty()).then_some(wave)
    };
    iter::from_fn(next).collect()
}
