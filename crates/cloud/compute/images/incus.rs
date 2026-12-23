use std::collections::BTreeMap;

use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::{Client, OperationId};
use zirbana_accounts::{Progress, Provider, ProviderError};

use crate::machines::MachineIdentity;
use crate::machines::incus::{OWNER_KEY, existing, owns};
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Images {
    client: Client,
}

impl Images {
    #[must_use]
    pub const fn new(client: Client) -> Self { Self { client } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>, _machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<()>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => find(&self.client, id).await,
            Lookup::Owner(owner) => recover(&self.client, &image_name(owner), owner).await,
        }?;
        Ok(found.map(|image| Found::new(&image.fingerprint, &image.fingerprint, image.owner(), true, ())))
    }

    pub(crate) async fn create(&self, machine: MachineIdentity<'_>, owner: Uuid) -> Result<Submitted, ProviderError> {
        #[derive(Serialize)]
        struct Capture<'instance> {
            #[serde(rename = "type")]
            kind: &'static str,
            name: &'instance str,
        }

        #[derive(Serialize)]
        struct Publication<'instance> {
            source: Capture<'instance>,
            aliases: [ImageAlias; 1],
            properties: BTreeMap<&'static str, String>,
        }

        let (instance, _) = existing(&self.client, machine.id).await?;
        owns(&instance, machine.owner(Provider::Incus)?)?;
        (instance.uuid() == Some(machine.immutable) && instance.is_stopped())
            .ok_or_else(|| ProviderError::configuration(Provider::Incus, machine.id, "an image is captured from the stopped recorded instance"))?;
        let publication =
            Publication { source: Capture { kind: "instance", name: machine.id }, aliases: [ImageAlias { name: image_name(owner) }], properties: BTreeMap::from([(OWNER_KEY, owner.to_string())]) };
        let operation = self.client.start(self.client.request(Method::POST, &["images"])?.json(&publication)).await?;
        Ok(Submitted { id: None, operation: Some(Operation::Incus(operation)) })
    }

    pub(crate) async fn delete(&self, image: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let operation = self.client.submit(self.client.request(Method::DELETE, &["images", &image.id])?).await?;
        Ok(Submitted::new(&image.id, operation.map(Operation::Incus)))
    }

    pub(crate) async fn status(&self, operation: &OperationId) -> Result<Progress, ProviderError> { self.client.operation(*operation).await }
}

#[derive(Debug, Clone, Copy)]
pub enum ImageSource<'image> {
    Local(&'image str),
    Fingerprint(&'image str),
    SimpleStreams { server: &'image Url, alias: &'image str },
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Image {
    pub(crate) fingerprint: String,
    #[serde(rename = "type")]
    kind: ImageKind,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    properties: BTreeMap<String, String>,
    pub(crate) profiles: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ImageKind {
    Container,
    VirtualMachine,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ImageAlias {
    pub name: String,
}

impl Image {
    fn owner(&self) -> Option<Uuid> { self.properties.get(OWNER_KEY)?.parse().ok() }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Source<'source> {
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
pub(crate) struct Remote<'source> {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn launch_image(client: &Client, source: ImageSource<'_>) -> Result<Option<Image>, ProviderError> {
    let (reference, held) = match source {
        ImageSource::Local(reference) => {
            let image = match find_alias(client, reference).await? {
                Some(image) => Some(image),
                None => find(client, reference).await?,
            };
            (reference, image)
        }
        ImageSource::Fingerprint(reference) => (reference, find(client, reference).await?),
        ImageSource::SimpleStreams { .. } => return Ok(None),
    };
    held.filter(|image| image.kind == ImageKind::VirtualMachine)
        .map(Some)
        .ok_or_else(|| ProviderError::sdk(Provider::Incus, "resolve the virtual machine image")(format!("{reference} does not identify a local virtual machine image")))
}

async fn find(client: &Client, fingerprint: &str) -> Result<Option<Image>, ProviderError> {
    match client.find::<Image>(&["images", fingerprint]).await? {
        Some((image, _)) if matches_fingerprint(&image.fingerprint, fingerprint) => Ok(Some(image)),
        Some((image, _)) => Err(ProviderError::sdk(Provider::Incus, "match the native resource")(format!("requested {fingerprint}, received {}", image.fingerprint))),
        None => Ok(None),
    }
}

async fn find_alias(client: &Client, alias: &str) -> Result<Option<Image>, ProviderError> {
    #[derive(Deserialize)]
    struct Alias {
        name: String,
        target: String,
    }

    let operation = "resolve the image alias";
    match client.find_named(&["images", "aliases", alias], alias, |entry: &Alias| &entry.name).await? {
        Some((entry, _)) => find(client, &entry.target).await?.map(Some).ok_or_else(|| ProviderError::sdk(Provider::Incus, operation)(format!("alias {alias} targets missing image {}", entry.target))),
        None => Ok(None),
    }
}

async fn recover(client: &Client, alias: &str, owner: Uuid) -> Result<Option<Image>, ProviderError> {
    match find_alias(client, alias).await? {
        Some(image) if image.owner() == Some(owner) => Ok(Some(image)),
        Some(_) => Err(ProviderError::sdk(Provider::Incus, "recover an image")(format!("alias {alias} targets an image outside {owner}"))),
        None => {
            let request = client.request(Method::GET, &["images"])?.query(&[("recursion", 1)]);
            let mut held = client.read::<Vec<Image>>(request).await?.into_iter().filter(|image| image.owner() == Some(owner));
            match (held.next(), held.next()) {
                (left, None) => Ok(left),
                (_, Some(_)) => Err(ProviderError::sdk(Provider::Incus, "recover an image")(format!("multiple images belong to {owner}"))),
            }
        }
    }
}

fn matches_fingerprint(actual: &str, requested: &str) -> bool { actual.get(..requested.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(requested)) }

fn image_name(owner: Uuid) -> String { format!("image-{}", owner.simple()) }
