use core::num::NonZero;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use futures::{StreamExt, stream};
use nonempty_collections::nev;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{
    IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OciManifest,
};
use oci_client::{Client, secrets};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageConfiguration, Os};
use secrecy::{ExposeSecret, SecretString};
use zirbana_document::{DOCKER_AUTH_CONFIG, Refusal, Registry, Secret, Subject, literal};

use crate::acquisition::{Image, RegistryAuth};
use crate::{AuthConfig, Call, ImageError};

#[derive(Debug)]
pub struct InspectedImage {
    pub image: Image,
    pub architectures: Vec<Arch>,
}

pub async fn inspect_images<'read>(
    references: impl IntoIterator<Item = &'read Reference>,
    held: Option<&SecretString>,
    bound: NonZero<usize>,
) -> HashMap<&'read Reference, Result<InspectedImage, ImageError>> {
    let references = references.into_iter().collect::<HashSet<_>>();
    if references.is_empty() {
        return HashMap::new();
    }
    let anonymous = &Client::default();
    let auth_config = &OnceLock::new();
    let authenticated = &OnceLock::new();
    let resolve = async |reference: &Reference| {
        let ((digest, architectures), signer) = match inspect(anonymous, reference, &secrets::RegistryAuth::Anonymous).await {
            Ok(found) => (found, None),
            Err(ImageError::Manifest { source, .. }) if refused(&source) => {
                let host = Registry::from(reference);
                let decoded = auth_config.get_or_init(|| held.map_or_else(|| Ok(AuthConfig::default()), |text| text.expose_secret().parse::<AuthConfig>()));
                let config = decoded.as_ref().map_err(|invalid| ImageError::Unsigned { reference: reference.whole(), host: host.clone(), source: Box::new(invalid.clone()) })?;
                let credential = config.auths.get(&host).ok_or_else(|| {
                    let within = Box::new(Subject::Secret(Secret::Named(literal!(VariableName, DOCKER_AUTH_CONFIG))));
                    ImageError::Refused(nev![Refusal::Unresolved { subject: Subject::Image(reference.whole()), names: Subject::Registry(host.clone()), within }])
                })?;
                let auth = secrets::RegistryAuth::Basic(credential.user().to_owned(), credential.token().expose_secret().to_owned());
                let found = inspect(authenticated.get_or_init(Client::default), reference, &auth).await?;
                (found, Some(RegistryAuth { host, credential: credential.clone() }))
            }
            Err(failed) => return Err(failed),
        };
        let digest =
            reference.digest().unwrap_or(&digest).parse::<Digest>().map_err(|source| ImageError::Misdigested { call: Call::Manifest { reference: reference.whole() }, found: digest, source })?;
        Ok(InspectedImage { image: Image::pinned(reference, digest, signer), architectures })
    };
    stream::iter(references).map(async |reference| (reference, resolve(reference).await)).buffer_unordered(bound.get()).collect().await
}

pub(crate) const fn refused(source: &OciDistributionError) -> bool {
    matches!(
        source,
        OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::AuthenticationFailure { status: 401 | 403, .. }
            | OciDistributionError::RegistryError { code: 401 | 403, .. }
            | OciDistributionError::ServerError { code: 401 | 403, .. }
    )
}

async fn inspect(client: &Client, reference: &Reference, auth: &secrets::RegistryAuth) -> Result<(String, Vec<Arch>), ImageError> {
    let (manifest, digest) = client.pull_manifest(reference, auth).await.map_err(|source| ImageError::manifest(reference, source))?;
    let mut manifest = Some(manifest);
    let mut architectures = Vec::new();
    let mut pending = Vec::new();
    let mut visited = HashSet::from([digest.clone()]);
    while let Some(found) = manifest.take() {
        match found {
            OciManifest::Image(image) if matches!(image.config.media_type.as_str(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                let mut bytes = Vec::new();
                client.pull_blob(reference, &image.config, &mut bytes).await.map_err(|source| ImageError::manifest(reference, source))?;
                let config = zirbana_document::read::<ImageConfiguration>(&bytes)
                    .map_err(|source| ImageError::Undecoded { call: Call::Configuration { reference: reference.whole(), digest: image.config.digest }, source })?;
                architectures.extend((config.os() == &Os::Linux).then(|| config.architecture().clone()));
            }
            OciManifest::ImageIndex(index) =>
                for entry in index.manifests.into_iter().filter(|entry| entry.artifact_type.is_none()) {
                    match (entry.media_type.as_str(), entry.platform) {
                        (OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE, Some(platform)) => {
                            architectures.extend((platform.os == Os::Linux).then_some(platform.architecture));
                        }
                        (OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE, _) | (OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE, None) => {
                            pending.extend(visited.insert(entry.digest.clone()).then_some(entry.digest));
                        }
                        _ => {}
                    }
                },
            OciManifest::Image(_) => {}
        }
        if let Some(child) = pending.pop() {
            let target = reference.clone_with_digest(child);
            manifest = Some(client.pull_manifest(&target, auth).await.map_err(|source| ImageError::manifest(&target, source))?.0);
        }
    }
    architectures.sort_unstable_by_key(Arch::to_string);
    architectures.dedup();
    Ok((digest, architectures))
}
