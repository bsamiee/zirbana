use bollard::models::{ContainerInspectResponse, ContainerSummary};
use futures::future;
use nonempty_collections::NEVec;

use crate::client::Docker;
use crate::containers::{auto_removes, id_of, is_active, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, all};
use crate::projects::Project;
use crate::projects::replacement::must_stop_before;
use crate::projects::replacement::transactions::{Phase, Record, Settlement, Transaction, Transactions, address, key, retained_address};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HANDOVERS]

impl Docker {
    pub async fn predecessors(&self, project: &Project, name: &str) -> Result<Vec<String>, DockerError> {
        let containers = self.scoped_containers(project).await?;
        let transactions = Transactions::listed(project, &containers);
        transactions.get(name)?.into_iter().flat_map(Transaction::predecessors).map(|record| record.id().map(str::to_owned)).collect()
    }

    pub async fn complete_handover(&self, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> {
        let containers = self.scoped_containers(project).await?;
        match Transactions::listed(project, &containers).get(name)? {
            None => Ok(()),
            Some(transaction) if matches!(transaction.settlement, Settlement::Kept | Settlement::Commit) => self.finish_commit(project, transaction).await,
            Some(_) => Err(DockerError::from(Conflict { name: name.to_owned(), owner: ConflictOwner::Replacement }).into()),
        }
    }

    pub async fn archive_handover(&self, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> {
        let containers = self.scoped_containers(project).await?;
        match Transactions::listed(project, &containers).get(name)? {
            None => Ok(()),
            Some(transaction) if transaction.settlement == Settlement::Kept => {
                for record in transaction.predecessors().rev() {
                    self.retain(project, record.id()?).await?;
                }
                Ok(())
            }
            Some(_) => Err(DockerError::from(Conflict { name: name.to_owned(), owner: ConflictOwner::Replacement }).into()),
        }
    }

    pub async fn roll_back_handover(&self, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> {
        let containers = self.scoped_containers(project).await?;
        match Transactions::listed(project, &containers).get(name)? {
            None => Ok(()),
            Some(transaction) => self.restore(project, &key(name), transaction).await,
        }
    }

    pub async fn recover_replacements(&self, project: &Project, name: Option<&str>) -> Result<(), NEVec<DockerError>> {
        let containers = self.scoped_containers(project).await?;
        let transactions = Transactions::listed(project, &containers);
        let selected = name.map(key);
        let mut failures = Vec::new();
        for (key, transaction) in transactions.0.iter().filter(|(key, _)| selected.as_deref().is_none_or(|selected| selected == **key)) {
            let settled = match transaction {
                None => Err(DockerError::from(Conflict { name: name.unwrap_or(key).to_owned(), owner: ConflictOwner::Replacement }).into()),
                Some(transaction) => match transaction.settlement {
                    Settlement::Kept => Ok(()),
                    Settlement::Commit => self.finish_commit(project, transaction).await,
                    Settlement::Finish => self.finish_install(transaction).await,
                    Settlement::Restore => self.restore(project, key, transaction).await,
                },
            };
            failures.extend(settled.err().into_iter().flatten());
        }
        all(failures)
    }

    async fn scoped_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> {
        let mut containers = self.project_containers(project).await?;
        containers.retain(|held| project.matches(held.labels.as_ref()));
        Ok(containers)
    }

    async fn finish_install(&self, transaction: &Transaction<'_>) -> Result<(), NEVec<DockerError>> {
        for record in transaction.records.iter().filter(|record| record.phase == Phase::Incoming) {
            self.rename(record.id()?, record.name).await?;
        }
        Ok(())
    }

    async fn finish_commit(&self, project: &Project, transaction: &Transaction<'_>) -> Result<(), NEVec<DockerError>> {
        if transaction.settlement == Settlement::Commit {
            let confirmed = transaction.records.iter().filter(|record| record.starts()).map(async |record| {
                let id = record.id()?;
                let held = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
                Box::pin(self.wait_ready_as_recorded(project, &held)).await
            });
            all(future::join_all(confirmed).await.into_iter().filter_map(Result::err).flatten().collect())?;
        }
        let predecessors = transaction.predecessors().map(Record::id).collect::<Result<Vec<_>, _>>()?;
        self.remove_predecessors(transaction.token, predecessors).await
    }

    pub(super) async fn remove_predecessors(&self, token: &str, predecessors: impl IntoIterator<Item = &str>) -> Result<(), NEVec<DockerError>> {
        let removed = future::join_all(predecessors.into_iter().filter(|id| *id != token).map(|id| self.stop_and_remove(id))).await;
        all(removed.into_iter().filter_map(Result::err).collect())?;
        Ok(self.stop_and_remove(token).await?)
    }

    async fn restore(&self, project: &Project, key: &str, transaction: &Transaction<'_>) -> Result<(), NEVec<DockerError>> {
        let candidates = transaction.records.iter().filter(|record| record.is_candidate()).collect::<Vec<_>>();
        let previous = future::join_all(transaction.predecessors().map(async |record| {
            let held = self.container(record.id()?).await?.ok_or_else(|| DockerError::missing(record.name))?;
            Ok::<_, DockerError>((record, held))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let overlaps = !previous.is_empty() && previous.iter().all(|(_, held)| is_running(held));
        let remove = async || {
            for record in candidates.iter().rev() {
                self.stop_and_remove(record.id()?).await?;
            }
            Ok::<_, DockerError>(())
        };
        if overlaps {
            for record in candidates.iter().filter(|record| record.phase == Phase::Active) {
                self.rename(record.id()?, &address(project, (key, transaction.token), Phase::Incoming, record.position, record.name)).await?;
            }
        } else {
            remove().await?;
        }
        let mut failures = Vec::new();
        for (record, held) in &previous {
            let (id, runs) = (id_of(held)?, record.phase != Phase::Stopped);
            if runs {
                self.launch(id).await?;
            }
            self.rename(id, record.name).await?;
            if runs {
                failures.extend(self.wait_ready_as_recorded(project, held).await.err().into_iter().flatten());
            }
        }
        if overlaps && failures.is_empty() {
            remove().await?;
        }
        all(failures)
    }
}

// --- [RETENTION]

impl Docker {
    pub async fn retain(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let held = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        let address = retained_address(project, id);
        let owned = held.id.as_deref() == Some(id) && project.matches(labels(&held)) && !auto_removes(held.host_config.as_ref());
        owned.ok_or_else(|| Conflict { name: address.clone(), owner: ConflictOwner::Container(held.id.clone()) })?;
        if is_active(&held) {
            self.stop(id).await?;
        }
        if name_of(&held) == Some(&address) { Ok(()) } else { self.rename(id, &address).await }
    }

    pub async fn switch_to_retained(&self, project: &Project, current: Option<&ContainerInspectResponse>, retained: &ContainerInspectResponse) -> Result<(), NEVec<DockerError>> {
        let (id, starting) = (id_of(retained)?, !is_running(retained));
        let stopping = current.filter(|current| must_stop_before(current, retained)).map(id_of).transpose()?;
        if let Some(stopped) = stopping {
            self.stop(stopped).await?;
        }
        let started = async {
            if starting {
                self.launch(id).await?;
            }
            self.wait_ready_as_recorded(project, retained).await
        };
        let Err(mut failures) = started.await else { return Ok(()) };
        let undone = async {
            if starting || stopping.is_some() {
                self.stop(id).await?;
            }
            if let Some(stopped) = stopping {
                self.launch(stopped).await?;
            }
            Ok::<_, DockerError>(())
        };
        failures.extend(undone.await.err());
        Err(failures)
    }
}
