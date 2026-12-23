use std::collections::BTreeMap;

use async_trait::async_trait;
use itertools::Itertools;
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::ImageProvider;
use crate::machines::incus::{OWNER_KEY, PROVIDER, Project, name_of, owner, refused};
use crate::machines::{Instance, MachineIdentity, PowerState};
use crate::resource::{Identity, Lookup, Observation, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum ImageSource<'image> {
    Local(&'image str),
    Fingerprint(&'image str),
    SimpleStreams { server: &'image Url, alias: &'image str },
}

#[serde_as]
#[derive(Deserialize)]
struct Image {
    fingerprint: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    properties: BTreeMap<String, String>,
    profiles: Option<Vec<String>>,
}

impl Image {
    fn describe(self) -> Result<Observation<()>, ProviderError> { Ok(Observation::new(self.fingerprint.clone(), self.fingerprint, owner(&self.properties)?, true, ())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl ImageProvider for Project {
    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        match lookup {
            Lookup::Id(fingerprint) => self.image(fingerprint).await?.map(Image::describe).transpose(),
            Lookup::Owner(allocation) => {
                let held = self
                    .client
                    .read::<Vec<Image>>(&["images"], &[("recursion", "1")])
                    .await?
                    .into_iter()
                    .filter_map(|image| (owner(&image.properties).ok().flatten() == Some(allocation)).then_some(image));
                held.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, allocation))?.map(Image::describe).transpose()
            }
        }
    }

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| refused(id, "an image is captured from a stopped instance"))?;
        self.publish_image("instance", id, owner).await
    }

    async fn delete(&self, image: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.submit(Method::DELETE, &["images", &image.identity.id], None, None::<&Value>).await
    }
}

impl Project {
    pub async fn capture_snapshot_image(&self, machine: MachineIdentity<'_>, snapshot: &Identity, allocation: Uuid) -> Result<Submission, ProviderError> {
        machine.owner.ok_or_else(|| refused(machine.id, "publishing a snapshot requires the machine's recorded owner"))?;
        self.identified(machine).await?;
        self.recorded_snapshot(machine, snapshot).await?;
        self.publish_image("snapshot", &format!("{}/{}", machine.id, snapshot.id), allocation).await
    }

    async fn publish_image(&self, kind: &str, name: &str, allocation: Uuid) -> Result<Submission, ProviderError> {
        let alias = name_of("image", Lookup::Owner(allocation));
        let body = json!({ "source": { "type": kind, "name": name }, "aliases": [{ "name": alias }], "properties": { (OWNER_KEY): allocation } });
        let operation = self.client.submit(Method::POST, &["images"], None, Some(&body)).await?;
        Ok(Submission { id: None, operation })
    }

    pub(crate) async fn launch_source(&self, source: ImageSource<'_>) -> Result<(Value, Option<Vec<String>>), ProviderError> {
        #[derive(Deserialize)]
        struct Alias {
            target: String,
        }

        match source {
            ImageSource::SimpleStreams { server, alias } => Ok((json!({ "type": "image", "alias": alias, "server": server.as_str(), "protocol": "simplestreams", "mode": "pull" }), None)),
            ImageSource::Local(reference) => {
                let alias = self.client.find::<Alias>(&["images", "aliases", reference]).await?;
                self.local_image(alias.as_ref().map_or(reference, |alias| &alias.value.target)).await
            }
            ImageSource::Fingerprint(fingerprint) => self.local_image(fingerprint).await,
        }
    }

    async fn local_image(&self, fingerprint: &str) -> Result<(Value, Option<Vec<String>>), ProviderError> {
        let image = self.image(fingerprint).await?.filter(|image| image.kind == "virtual-machine").ok_or_else(|| refused(fingerprint, "it names no local virtual machine image"))?;
        Ok((json!({ "type": "image", "fingerprint": image.fingerprint }), image.profiles))
    }

    async fn image(&self, fingerprint: &str) -> Result<Option<Image>, ProviderError> {
        let found = self.client.find::<Image>(&["images", fingerprint]).await?.map(|found| found.value);
        found.as_ref().is_none_or(|image| image.fingerprint.starts_with(fingerprint)).then_some(found).ok_or_else(|| refused(fingerprint, "Incus returned another image"))
    }
}
