use core::cmp::Reverse;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use bollard::models::ContainerSummaryStateEnum::RUNNING;
use itertools::Itertools;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::ownership::Component;
use zirbana_docker::{Docker, Project, ProjectClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Deref)]
pub(crate) struct Containers(ProjectClient);

impl Containers {
    pub(crate) fn of(docker: &Docker, project: &Project) -> Self { Self(docker.project(project, NonZero::<usize>::MIN)) }

    pub(crate) async fn components(&self) -> Outcome<BTreeMap<Address, String>> {
        Ok(self.started().await?.into_iter().filter_map(|held| Some(((&Component::read(held.labels.as_ref())?).into(), held.id?))).collect())
    }

    pub(crate) async fn addresses(&self) -> Outcome<Vec<String>> { Ok(self.components().await?.keys().map(Address::to_string).sorted().collect()) }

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

    pub(super) async fn started(&self) -> Outcome<Vec<ContainerSummary>> {
        let mut listed = self.summaries().await?;
        listed.retain(|held| held.state == Some(RUNNING));
        Ok(listed)
    }
}
