use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Collection, Project};
use zirbana_accounts::{Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Submission, Supplier};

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

#[derive(Deserialize)]
struct LocalImage {
    fingerprint: String,
    #[serde(rename = "type")]
    kind: String,
    architecture: Option<String>,
    created_at: Option<Timestamp>,
    properties: Option<BTreeMap<String, String>>,
    aliases: Option<Vec<Alias>>,
    profiles: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Alias {
    name: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Collection for Image {
    const PATH: &'static [&'static str] = &["images"];
    const REPLAY: Replay = Replay::Mark;

    async fn rows(project: &Project) -> Vec<Result<(String, Value), ProviderError>> { project.client.rows(Self::PATH, "1").await }

    async fn observe(_: &Project, _: String, native: Value) -> Result<Observation<Self>, ProviderError> {
        let image = PROVIDER.decode::<LocalImage>(native)?;
        let properties = image.properties.unwrap_or_default();
        let owner = Owner::among(properties.iter().map(|(key, value)| (key.as_str(), value.as_str())));
        let name = image.aliases.into_iter().flatten().next().map(|alias| alias.name).or_else(|| properties.get("description").cloned());
        let observed = Self { architecture: image.architecture.as_deref().map(architecture), minimum_disk_bytes: None, created_at: image.created_at };
        Ok(Observation { name, ..Observation::new(&image.fingerprint, &image.fingerprint, owner, true, observed) })
    }

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("an image is captured from a stopped instance")))?;
        publish(project, "instance", id, owner).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        project.client.submit(Method::PATCH, &["images", &found.identity.id], None, Some(json!({ "properties": { (Owner::KEY): owner } }))).await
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
    project.client.submit(Method::POST, &["images"], None, Some(body)).await.map(|operation| Submission { id: None, operation })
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
            local(project, alias.as_ref().map_or(reference, |alias| &alias.target)).await
        }
        ImageSource::Fingerprint(fingerprint) => local(project, fingerprint).await,
    }
}

async fn local(project: &Project, fingerprint: &str) -> Result<(Value, Option<Vec<String>>), ProviderError> {
    let image = project.client.find::<LocalImage>(&["images", fingerprint], &[]).await?.filter(|image| image.kind == "virtual-machine");
    let image = image.ok_or_else(|| PROVIDER.refuse(fingerprint, "it names no local virtual machine image"))?;
    Ok((json!({ "type": "image", "fingerprint": image.fingerprint }), image.profiles))
}
