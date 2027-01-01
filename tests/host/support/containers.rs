use core::cmp::Reverse;
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use bollard::models::EventMessageTypeEnum::{CONTAINER, VOLUME};
use bollard::models::{ContainerSummary, VolumeCreateRequest};
use bollard::query_parameters::{EventsOptions, RemoveVolumeOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::ownership::Component;
#[cfg(target_os = "linux")]
use zirbana_docker::DockerError;
#[cfg(target_os = "linux")]
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Project, ProjectClient};

use super::unique;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Deref)]
pub(crate) struct Containers(ProjectClient);

impl Containers {
    pub(crate) fn of(docker: &Docker, project: &Project) -> Self { Self(docker.project(project, NonZero::<usize>::MIN)) }

    pub(crate) async fn components(&self) -> Outcome<BTreeMap<Address, String>> {
        Ok(self.started().await?.into_iter().filter_map(|held| Some(((&Component::read(held.labels.as_ref())?).into(), held.id?))).collect())
    }

    pub(crate) async fn addresses(&self) -> Outcome<Vec<String>> { Ok(self.components().await?.keys().map(Address::to_string).sorted().collect()) }

    #[cfg(target_os = "linux")]
    pub(crate) async fn running(&self) -> Outcome<BTreeMap<String, String>> {
        let prefix = self.project.container_name("");
        let named = self.started().await?.into_iter().map(|held| {
            let name = names(&held).next()?.trim_start_matches(&prefix).to_owned();
            Some((name, held.id?))
        });
        Ok(named.collect::<Option<_>>().ok_or("Docker omitted a container's name or ID")?)
    }

    pub(crate) async fn newest(&self, process: &str) -> Outcome<Option<String>> {
        let process = process.parse::<Address>()?;
        let is_copy = |component: &Component| {
            let address = Address::from(component);
            address == process || component.app().is_some() && process.contains(&address)
        };
        let copies = self.started().await?.into_iter().filter(|held| Component::read(held.labels.as_ref()).is_some_and(|component| is_copy(&component)));
        Ok(copies.min_by_key(|held| Reverse(held.created)).and_then(|held| held.id))
    }

    pub(crate) async fn copy(&self, component: impl AsRef<str>) -> Outcome<String> {
        let component = component.as_ref();
        Ok(self.newest(component).await?.ok_or_else(|| format!("{component} of {} does not run", self.project))?)
    }

    pub(crate) async fn volumes(&self) -> Outcome<BTreeSet<String>> {
        let (listed, is_complete) = self.volume_inventory(HashMap::new()).await?;
        is_complete.ok_or("Docker returned an incomplete volume inventory")?;
        let prefix = self.project.container_name("");
        Ok(listed.into_iter().filter(|volume| volume.name.starts_with(&prefix) || self.project.owns(Some(&volume.labels))).map(|volume| volume.name).collect())
    }

    pub(crate) async fn run(&self, container: &str, command: &[&str]) -> Outcome<String> { Ok(String::from_utf8(self.commands(container).exec(command).await?)?) }

    pub(crate) async fn inside(&self, component: impl AsRef<str>, script: &str) -> Outcome<String> {
        let container = self.copy(component).await?;
        Ok(self.run(&container, &["sh", "-c", script]).await?.trim().to_owned())
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn psql(&self, component: impl AsRef<str>, url: &str, statement: &str) -> Outcome<String> {
        let (container, ask) = (self.copy(component).await?, format!(r#"PGCONNECT_TIMEOUT=10 exec psql "{url}" -XAtq --set=ON_ERROR_STOP=1 --command "$0""#));
        match self.commands(&container).exec(["sh", "-c", &ask, statement]).await {
            Err(DockerError::Exited { source, .. }) => Err(source.diagnostic.into()),
            answer => Ok(String::from_utf8(answer?)?.trim().to_owned()),
        }
    }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Outcome<T>>) -> Outcome<(T, Vec<String>)> {
        let marker = unique("events");
        let since = self.api().info().await?.system_time.ok_or("Docker told no time")?.parse::<Timestamp>()?;
        let filters = HashMap::from([("type".to_owned(), ["container", "volume"].map(str::to_owned).into())]);
        let options = EventsOptions { since: Some(format!("{}.{:09}", since.as_second(), since.subsec_nanosecond())), until: None, filters: Some(filters) };
        let mut events = pin!(self.api().events(Some(options)));
        let reading = async {
            let mut read = Vec::new();
            while let Some(event) = events.try_next().await? {
                let actor = event.actor.unwrap_or_default();
                match (event.typ, actor.id, event.action) {
                    (Some(VOLUME), Some(id), Some(action)) if id == marker && action == "destroy" => return Ok::<_, Box<dyn Error>>(read),
                    (Some(CONTAINER), _, Some(action)) if action.starts_with("exec_") || action.starts_with("health_status") => (),
                    (Some(CONTAINER), Some(id), Some(action)) if self.project.owns(actor.attributes.as_ref()) => {
                        let name = actor.attributes.as_ref().and_then(|fields| fields.get("name")).ok_or_else(|| format!("Docker omitted the name of {id} during {action}"))?;
                        read.push(format!("{action} {id} {name}"));
                    }
                    _ => (),
                }
            }
            Err("Docker ended its events".into())
        };
        let working = async {
            let done = work.await;
            self.api().create_volume(VolumeCreateRequest { name: Some(marker.clone()), ..VolumeCreateRequest::default() }).await?;
            self.api().remove_volume(&marker, None::<RemoveVolumeOptions>).await?;
            done
        };
        let (done, read) = tokio::join!(working, reading);
        Ok((done?, read?))
    }

    async fn started(&self) -> Outcome<Vec<ContainerSummary>> {
        let mut listed = self.summaries().await?;
        listed.retain(|held| held.state == Some(RUNNING));
        Ok(listed)
    }
}
