use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::Project;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Submission, Supplier};

use super::Image;
use crate::hardware::architecture;
use crate::machines::incus::{InstanceSnapshot, PROVIDER};
use crate::machines::{Machine, PowerState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum ImageSource<'image> {
    Local(&'image str),
    Fingerprint(&'image str),
    SimpleStreams { server: &'image Url, alias: &'image str },
}

#[serde_as]
#[derive(Deserialize)]
struct LocalImage {
    fingerprint: String,
    #[serde(rename = "type")]
    kind: String,
    architecture: Option<String>,
    created_at: Option<Timestamp>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    properties: BTreeMap<String, String>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    aliases: Vec<Alias>,
    profiles: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Alias {
    name: String,
}

impl From<LocalImage> for Observation<Image> {
    fn from(image: LocalImage) -> Self {
        let owner = Owner::among(image.properties.iter().map(|(key, value)| (key.as_str(), value.as_str())));
        let name = image.aliases.into_iter().next().map(|alias| alias.name).or_else(|| image.properties.get("description").cloned());
        let observed = Image { architecture: image.architecture.as_deref().map(architecture), minimum_disk_bytes: None, created_at: image.created_at };
        Self { name, ..Self::new(image.fingerprint.clone(), image.fingerprint, owner, true, observed) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Image> for Project {
    fn list(&self) -> Discovery<'_, Image> {
        let listed = async move { self.client.read::<Vec<LocalImage>>(&["images"], &[("recursion", "1")]).await };
        listed.into_stream().map_ok(|rows| stream::iter(rows.into_iter().map(|image| Ok(image.into())))).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Image>>, ProviderError> {
        match lookup {
            Lookup::Id(fingerprint) => Ok(image(self, fingerprint).await?.map(Observation::from)),
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Image>::list(self)).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("an image is captured from a stopped instance")))?;
        publish(self, "instance", id, owner).await
    }

    async fn mark(&self, found: &Observation<Image>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "properties": { (Owner::KEY): owner } });
        self.client.submit(Method::PATCH, &["images", &found.identity.id], None, Some(&body)).await
    }

    async fn delete(&self, found: &Observation<Image>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.submit(Method::DELETE, &["images", &found.identity.id], None, None::<&Value>).await
    }
}

pub async fn capture_snapshot(project: &Project, snapshot: &Observation<InstanceSnapshot>, owner: Uuid) -> Result<Submission, ProviderError> {
    let snapshots: &dyn Supplier<InstanceSnapshot> = project;
    let current = snapshots.read(Lookup::Id(&snapshot.identity.id)).await?.ok_or_else(|| PROVIDER.refuse(&snapshot.identity.id, Refusal::Absent))?;
    (current.identity == snapshot.identity).ok_or_else(|| PROVIDER.refuse(&snapshot.identity.id, Refusal::Replaced))?;
    publish(project, "snapshot", &snapshot.identity.id, owner).await
}

async fn publish(project: &Project, kind: &str, name: &str, owner: Uuid) -> Result<Submission, ProviderError> {
    let alias = Lookup::Owner(owner).name("image");
    let body = json!({ "source": { "type": kind, "name": name }, "aliases": [{ "name": alias }], "properties": { (Owner::KEY): owner } });
    let operation = project.client.submit(Method::POST, &["images"], None, Some(&body)).await?;
    Ok(Submission { id: None, operation })
}

pub(crate) async fn launch_source(project: &Project, source: ImageSource<'_>) -> Result<(Value, Option<Vec<String>>), ProviderError> {
    #[derive(Deserialize)]
    struct Target {
        target: String,
    }

    match source {
        ImageSource::SimpleStreams { server, alias } => Ok((json!({ "type": "image", "alias": alias, "server": server.as_str(), "protocol": "simplestreams", "mode": "pull" }), None)),
        ImageSource::Local(reference) => {
            let alias = project.client.find::<Target>(&["images", "aliases", reference], &[]).await?;
            local(project, alias.as_ref().map_or(reference, |alias| &alias.value.target)).await
        }
        ImageSource::Fingerprint(fingerprint) => local(project, fingerprint).await,
    }
}

async fn local(project: &Project, fingerprint: &str) -> Result<(Value, Option<Vec<String>>), ProviderError> {
    let image = image(project, fingerprint).await?.filter(|image| image.kind == "virtual-machine").ok_or_else(|| PROVIDER.refuse(fingerprint, "it names no local virtual machine image"))?;
    Ok((json!({ "type": "image", "fingerprint": image.fingerprint }), image.profiles))
}

async fn image(project: &Project, fingerprint: &str) -> Result<Option<LocalImage>, ProviderError> {
    Ok(project.client.find::<LocalImage>(&["images", fingerprint], &[]).await?.map(|found| found.value))
}
