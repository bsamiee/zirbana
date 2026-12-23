use std::collections::BTreeMap;

use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;

use super::{Client, Envelope, OWNERSHIP, OperationId};
use crate::account::Provider;
use crate::errors::{VendorsError, sdk};
use crate::http::requested;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum ImageSource<'image> {
    Local(&'image str),
    Fingerprint(&'image str),
    SimpleStreams { server: &'image Url, alias: &'image str },
}

#[derive(Debug, Clone, Copy)]
pub enum ImageCapture<'source> {
    Instance(&'source str),
    Snapshot { instance: &'source str, name: &'source str },
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
pub struct Image {
    pub fingerprint: String,
    pub architecture: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub kind: ImageKind,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    pub aliases: Vec<ImageAlias>,
    pub profiles: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageKind {
    Container,
    VirtualMachine,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ImageAlias {
    pub name: String,
}

// --- [IMAGES] --------------------------------------------------------------------------

impl Client {
    pub(super) async fn launch_image(&self, source: ImageSource<'_>) -> Result<Option<Image>, VendorsError> {
        let (reference, held) = match source {
            ImageSource::Local(reference) => {
                let image = match self.image_alias(reference).await? {
                    Some(image) => Some(image),
                    None => self.image(reference).await?,
                };
                (reference, image)
            }
            ImageSource::Fingerprint(reference) => (reference, self.image(reference).await?),
            ImageSource::SimpleStreams { .. } => return Ok(None),
        };
        held.filter(|image| image.kind == ImageKind::VirtualMachine)
            .map(Some)
            .ok_or_else(|| sdk(Provider::Incus, "resolve the virtual machine image")(format!("{reference} does not identify a local virtual machine image")))
    }

    pub async fn capture_image(&self, source: ImageCapture<'_>, alias: &str, owner: Uuid) -> Result<OperationId, VendorsError> {
        #[derive(Serialize)]
        struct Capture {
            #[serde(rename = "type")]
            kind: &'static str,
            name: String,
        }

        #[derive(Serialize)]
        struct Publication {
            source: Capture,
            aliases: [ImageAlias; 1],
            properties: BTreeMap<&'static str, String>,
        }

        let source = match source {
            ImageCapture::Instance(name) => Capture { kind: "instance", name: name.to_owned() },
            ImageCapture::Snapshot { instance, name } => Capture { kind: "snapshot", name: format!("{instance}/{name}") },
        };
        let publication = Publication { source, aliases: [ImageAlias { name: alias.to_owned() }], properties: BTreeMap::from([(OWNERSHIP, owner.to_string())]) };
        self.modify(self.request(Method::POST, &["images"])?.json(&publication)).await
    }

    pub async fn image(&self, fingerprint: &str) -> Result<Option<Image>, VendorsError> {
        match self.read::<Image>(&["images", fingerprint]).await? {
            Some((image, _)) if matches_fingerprint(&image.fingerprint, fingerprint) => Ok(Some(image)),
            Some((image, _)) => Err(sdk(Provider::Incus, "match the native resource")(format!("requested {fingerprint}, received {}", image.fingerprint))),
            None => Ok(None),
        }
    }

    pub async fn image_alias(&self, alias: &str) -> Result<Option<Image>, VendorsError> {
        #[derive(Deserialize)]
        struct Alias {
            name: String,
            target: String,
        }

        let operation = "resolve the image alias";
        match self.named(&["images", "aliases", alias], alias, |entry: &Alias| &entry.name).await? {
            Some((entry, _)) => self.image(&entry.target).await?.map(Some).ok_or_else(|| sdk(Provider::Incus, operation)(format!("alias {alias} targets missing image {}", entry.target))),
            None => Ok(None),
        }
    }

    pub async fn recover_image(&self, alias: &str, owner: Uuid) -> Result<Option<Image>, VendorsError> {
        match self.image_alias(alias).await? {
            Some(image) if owns(&image, owner) => Ok(Some(image)),
            Some(_) => Err(sdk(Provider::Incus, "recover an image")(format!("alias {alias} targets an image outside allocation {owner}"))),
            None => {
                let request = self.request(Method::GET, &["images"])?.query(&[("recursion", 1)]);
                let mut held = requested::<Envelope<Vec<Image>>>(Provider::Incus, request).await?.metadata.into_iter().filter(|image| owns(image, owner));
                match (held.next(), held.next()) {
                    (left, None) => Ok(left),
                    (_, Some(_)) => Err(sdk(Provider::Incus, "recover an image")(format!("multiple images belong to allocation {owner}"))),
                }
            }
        }
    }

    pub async fn remove_image(&self, fingerprint: &str, owner: Uuid) -> Result<Option<OperationId>, VendorsError> {
        match self.image(fingerprint).await? {
            None => Ok(None),
            Some(held) if owns(&held, owner) => self.submit(self.request(Method::DELETE, &["images", &held.fingerprint])?).await,
            Some(held) => Err(sdk(Provider::Incus, "remove an image")(format!("image {} does not belong to allocation {owner}", held.fingerprint))),
        }
    }
}

fn matches_fingerprint(actual: &str, requested: &str) -> bool { actual.get(..requested.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(requested)) }

fn owns(image: &Image, owner: Uuid) -> bool { image.properties.get(OWNERSHIP).and_then(|value| value.parse().ok()) == Some(owner) }

// --- [WIRE] ----------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Source<'source> {
    Image {
        #[serde(skip_serializing_if = "Option::is_none")]
        alias: Option<&'source str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fingerprint: Option<&'source str>,
        #[serde(flatten, skip_serializing_if = "Option::is_none")]
        remote: Option<Remote<'source>>,
    },
}

#[derive(Serialize)]
pub(super) struct Remote<'source> {
    server: &'source str,
    protocol: &'static str,
    mode: &'static str,
}

impl<'source> From<ImageSource<'source>> for Source<'source> {
    fn from(source: ImageSource<'source>) -> Self {
        let (alias, fingerprint, remote) = match source {
            ImageSource::Local(alias) => (Some(alias), None, None),
            ImageSource::Fingerprint(fingerprint) => (None, Some(fingerprint), None),
            ImageSource::SimpleStreams { server, alias } => (Some(alias), None, Some(Remote { server: server.as_str(), protocol: "simplestreams", mode: "pull" })),
        };
        Self::Image { alias, fingerprint, remote }
    }
}
