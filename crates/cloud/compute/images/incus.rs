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
use crate::machines::incus::{OWNER_KEY, PROVIDER, Project, name_of, refused};
use crate::machines::{Instance, MachineIdentity, PowerState};
use crate::resource::{Lookup, Observation, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum ImageSource<'image> {
    Local(&'image str),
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
    fn describe(self) -> Observation<()> {
        let owner = self.properties.get(OWNER_KEY).and_then(|owner| owner.parse().ok());
        Observation::new(self.fingerprint.clone(), self.fingerprint, owner, true, ())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl ImageProvider for Project {
    async fn read(&self, lookup: Lookup<'_>, _: Option<MachineIdentity<'_>>) -> Result<Option<Observation<()>>, ProviderError> {
        match lookup {
            Lookup::Id(fingerprint) => self.image(fingerprint).await.map(|found| found.map(Image::describe)),
            Lookup::Owner(owner) => {
                let held = self.client.read::<Vec<Image>>(&["images"], &[("recursion", "1")]).await?.into_iter().map(Image::describe);
                held.filter(|image| image.owner == Some(owner)).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, owner))
            }
        }
    }

    async fn create(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| refused(id, "an image is captured from a stopped instance"))?;
        let body = json!({
            "source": { "type": "instance", "name": id },
            "aliases": [{ "name": name_of("image", Lookup::Owner(owner)) }],
            "properties": { (OWNER_KEY): owner }
        });
        let operation = self.client.submit(Method::POST, &["images"], None, Some(&body)).await?;
        Ok(Submission { id: None, operation })
    }

    async fn delete(&self, image: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.submit(Method::DELETE, &["images", &image.identity.id], None, None::<&Value>).await
    }
}

impl Project {
    pub(crate) async fn launch_source(&self, source: ImageSource<'_>) -> Result<(Value, Option<Vec<String>>), ProviderError> {
        #[derive(Deserialize)]
        struct Alias {
            target: String,
        }

        match source {
            ImageSource::SimpleStreams { server, alias } => Ok((json!({ "type": "image", "alias": alias, "server": server.as_str(), "protocol": "simplestreams", "mode": "pull" }), None)),
            ImageSource::Local(reference) => {
                let alias = self.client.find::<Alias>(&["images", "aliases", reference]).await?;
                let found = self.image(alias.as_ref().map_or(reference, |alias| &alias.value.target)).await?;
                let image = found.filter(|image| image.kind == "virtual-machine").ok_or_else(|| refused(reference, "it names no local virtual machine image"))?;
                Ok((json!({ "type": "image", "fingerprint": image.fingerprint }), image.profiles))
            }
        }
    }

    async fn image(&self, fingerprint: &str) -> Result<Option<Image>, ProviderError> { Ok(self.client.find::<Image>(&["images", fingerprint]).await?.map(|found| found.value)) }
}
