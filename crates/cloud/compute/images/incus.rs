use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Project, Row};
use zirbana_accounts::{Kind, Observation, Operation, Owner, ProviderError, Recorded, Refusal, Replay, Submission, Supplier};

use super::{Image, check_stopped};
use crate::hardware::architecture;
use crate::machines::Machine;
use crate::machines::incus::{InstanceSnapshot, PROVIDER};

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
impl Kind<Project> for Image {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["images"], query: &[] };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Project, Row { native, .. }: Row) -> Result<Observation<Self>, ProviderError> {
        let image = PROVIDER.decode::<LocalImage>(native)?;
        let properties = image.properties.unwrap_or_default();
        let owner = Owner::among(&properties);
        let name = image.aliases.into_iter().flatten().next().map(|alias| alias.name).or_else(|| properties.get("description").cloned());
        let created_at = image.created_at.filter(|at| *at > Timestamp::UNIX_EPOCH);
        let observed = Self { architecture: image.architecture.as_deref().map(architecture), minimum_disk_bytes: None, created_at };
        Ok(Observation { name, ..Observation::new(&image.fingerprint, &image.fingerprint, owner, true, observed) })
    }

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let current = current(project, machine).await?;
        check_stopped(&current, PROVIDER)?;
        publish(project, "instance", &current.identity.id, owner).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (_, etag) = project.unchanged(found, |held: &LocalImage| Some(held.fingerprint.clone())).await?;
        project.client.submit(Method::PATCH, &["images", &found.identity.id], Some(etag), Some(json!({ "properties": { (Owner::KEY): owner } }))).await
    }
}

pub async fn capture_snapshot(project: &Project, snapshot: &Observation<InstanceSnapshot>, owner: Uuid) -> Result<Submission, ProviderError> {
    publish(project, "snapshot", &current(project, snapshot).await?.identity.id, owner).await
}

async fn current<T: Kind<Project, Native = Row>>(project: &Project, source: &Observation<T>) -> Result<Observation<T>, ProviderError> {
    let sources: &dyn Supplier<T> = project;
    sources.require(&Recorded { identity: source.identity.clone(), owner: None }).await
}

async fn publish(project: &Project, kind: &str, name: &str, owner: Uuid) -> Result<Submission, ProviderError> {
    let alias = Owner::name("image", owner);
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
    let image = project.client.find::<LocalImage>(&["images", fingerprint], &[]).await?.ok_or_else(|| PROVIDER.refuse(fingerprint, "the project holds no such image. Name the server that does"))?;
    (image.kind == "virtual-machine").ok_or_else(|| PROVIDER.refuse(fingerprint, Refusal::Unsupported("it starts a container. Name an image of a virtual machine")))?;
    Ok((json!({ "type": "image", "fingerprint": image.fingerprint }), image.profiles))
}
