use core::hash::BuildHasher;
use std::collections::HashMap;
use std::io;
use std::path::Path;

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::query_parameters::{AttachContainerOptions, CreateImageOptions};
use bollard_stubs::models::{ContainerCreateBody, ContainerCreateResponse, ContainerSummary, ContainerSummaryStateEnum, HostConfig};
use futures::{TryStreamExt as _, future};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use procfs_core::FromBufRead as _;
use procfs_core::net::Snmp;
use tokio::task;
use validated::Validated;
use zirbana_document::{Duration, Logs, read};

use crate::DockerError;
use crate::container::log_config;
use crate::convergence::{discarded, gone, identified, warned};
use crate::download::staged;
use crate::endpoint::Docker;
use crate::probe::PIN;
use crate::project::{Label, Project, labelled, labels};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub accepted: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn due<S>(record: Option<&Record>, labels: Option<&HashMap<String, String, S>>) -> Option<Timestamp>
where S: BuildHasher {
    match (record.map(|held| held.deadline), labelled(labels, Label::Deadline).map(str::parse::<Timestamp>)) {
        (Some(deadline), _) | (None, Some(Ok(deadline))) => Some(deadline),
        (None, Some(Err(jiff::Error { .. })) | None) => None,
    }
}

pub fn timed<S>(labels: Option<&HashMap<String, String, S>>) -> Result<Option<Duration>, DockerError>
where S: BuildHasher {
    let time = labelled(labels, Label::Time).map(str::parse::<Duration>);
    time.transpose().map_err(|refusal| DockerError::Time(Box::new(refusal)))
}

pub fn renewal(record: Option<&Record>, container: &ContainerSummary, accepted: Option<u64>, now: Timestamp) -> Result<Option<Record>, DockerError> {
    let labels = container.labels.as_ref();
    let (Some(time), Some(accepted)) = (timed(labels)?, accepted) else { return Ok(None) };
    match record {
        None => Ok(due(None, labels).map(|deadline| Record { deadline, accepted })),
        Some(held) if accepted < held.accepted => Ok(Some(Record { deadline: held.deadline, accepted })),
        Some(held) if accepted == held.accepted => Ok(None),
        Some(held) => {
            let later = now.checked_add(*time.as_ref())?;
            Ok((later > held.deadline).then_some(Record { deadline: later, accepted }))
        }
    }
}

pub async fn held(file: &Path) -> Result<Option<Record>, DockerError> {
    match fs_err::tokio::read(file).await {
        Ok(bytes) => read::<Record>(&bytes).map(Some).map_err(|source| DockerError::Unread { file: file.to_owned(), source }),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source.into()),
    }
}

pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Record>, NEVec<DockerError>> {
    async fn accepted(docker: &Docker, id: &str, state: Option<ContainerSummaryStateEnum>) -> Result<Option<u64>, DockerError> {
        if state != Some(ContainerSummaryStateEnum::RUNNING) {
            return Ok(None);
        }
        if gone(docker.inspect_image(PIN).await)?.is_none() {
            docker.create_image(Some(CreateImageOptions { from_image: Some(PIN.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
        }
        let body = ContainerCreateBody {
            image: Some(PIN.to_owned()),
            cmd: Some(["cat", "/proc/net/snmp"].map(str::to_owned).to_vec()),
            labels: Some(labels(&Project::Helper)),
            host_config: Some(HostConfig { network_mode: Some(format!("container:{id}")), log_config: Some(log_config(Logs::default())), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let ContainerCreateResponse { id: helper, warnings } = docker.create_container(None, body).await?;
        warned(&helper, warnings);
        let read = async {
            let attached = AttachContainerOptions { stream: true, stdout: true, ..AttachContainerOptions::default() };
            let AttachContainerResults { output, input: _ } = docker.attach_container(&helper, Some(attached)).await?;
            docker.start_container(&helper, None).await?;
            let printed = output.map_ok(|said| LogOutput::into_bytes(said).to_vec()).try_concat().await?;
            let snmp = Snmp::from_buf_read(printed.as_slice()).map_err(|source| DockerError::Counted { container: id.to_owned(), source })?;
            Ok::<_, DockerError>(snmp.tcp_passive_opens)
        };
        let counted = read.await;
        let removed = discarded(docker, &helper).await;
        Validated::from(counted).map2(Validated::from(removed), |count, ()| Some(count)).ok().map_err(|failures| failures.into_nonempty_iter().next().0)
    }
    let id = identified(container)?;
    let (sampled, record) = future::join(accepted(docker, id, container.state), held(file)).await;
    let (accepted, record) = Validated::from(sampled).map2(Validated::from(record), |count, kept| (count, kept)).ok()?;
    let Some(next) = renewal(record.as_ref(), container, accepted, now)? else { return Ok(None) };
    #[expect(clippy::expect_used, reason = "`Record` holds a `Timestamp`, which serializes through `collect_str`, and a `u64`, and `serde_json` writes either into a `Vec<u8>` for every value")]
    let bytes = serde_json::to_vec(&next).expect("a record of plain fields");
    let path = file.to_owned();
    let wrote = task::spawn_blocking(move || staged(&path, 0o600, bytes.as_slice())).await;
    wrote.map_err(io::Error::from).flatten().map_err(DockerError::from)?;
    Ok(Some(next))
}
