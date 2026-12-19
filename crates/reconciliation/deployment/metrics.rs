use std::collections::BTreeMap;
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::Serialize;
use zirbana_document::{Document, Environment, LOCAL, Name, SYSTEM, literal};
use zirbana_metrics::{Snapshot, observe};
use zirbana_plan::EngineHome;

use crate::host::{Host, Run, printed, processors};
use crate::{DeploymentError, Printed, Target, inventory, remote};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Sample {
    Sampled(Snapshot),
    Failed { error: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn metrics(run: &mut Run, document: &Document, environment: &Target, host: &Host, json: bool, otlp: bool) -> Result<(), DeploymentError> {
    run.bounded(async || match environment.environment(document)? {
        Some(environment) => named(document, environment, host, json, otlp).await,
        None => {
            let project = zirbana_docker::project(&document.backend, &literal!(Name, LOCAL));
            let docker = zirbana_docker::local(SYSTEM, EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
            let snapshot = observe(&docker, &project).await?;
            let text = if json { format!("{}\n", serde_json::to_string(&snapshot)?) } else { snapshot.to_string() };
            printed(Printed::Metrics, text.as_bytes())?;
            export(otlp, [(&snapshot, None)]).await?;
            (!snapshot.has_failures()).ok_or(DeploymentError::PartialMetrics)
        }
    })
    .await
}

async fn named(document: &Document, named: &Environment, host: &Host, json: bool, otlp: bool) -> Result<(), DeploymentError> {
    let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) };
    let placement = zirbana_plan::placed(document, named).map_err(refused)?;
    let (held, _, native) = inventory::inputs(document, named, &placement, host).await;
    let bound = processors()?;
    let accounts = zirbana_vendors::Accounts::new(&held.names, native);
    let (mut connections, unavailable) = match remote::access(document, named, host, &held, &accounts, &named.machines, bound).await {
        Ok((connections, _)) => (connections, None),
        Err(error) => (BTreeMap::new(), Some(Report::new(error).to_string())),
    };
    let project = zirbana_docker::project(&document.backend, named.id.name());
    let machines = stream::iter(&named.machines)
        .map(|machine| {
            let name = machine.id.name();
            let reached = connections.remove(name);
            let blocked = unavailable.as_deref().filter(|_| machine.uses_ssh());
            let project = &project;
            async move {
                if let Some(error) = blocked {
                    return (name, Sample::Failed { error: error.to_owned() });
                }
                let sampled = async {
                    let connection = reached
                        .unwrap_or_else(|| Err(DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no SSH transport for Docker metrics", machine.capacity) }))?
                        .connected(name)?;
                    let docker = zirbana_docker::dialed(&connection)?;
                    Ok::<_, DeploymentError>(observe(&docker, project).await?)
                }
                .await;
                let sample = match sampled {
                    Ok(snapshot) => Sample::Sampled(snapshot),
                    Err(error) => Sample::Failed { error: Report::new(error).to_string() },
                };
                (name, sample)
            }
        })
        .buffer_unordered(bound.get())
        .collect::<BTreeMap<&Name, _>>()
        .await;
    let text = if json {
        format!("{}\n", serde_json::to_string(&machines)?)
    } else {
        machines
            .iter()
            .format_with("", |(name, sample), out| match sample {
                Sample::Sampled(snapshot) => out(&format_args!("Machine {name}\n{snapshot}")),
                Sample::Failed { error } => out(&format_args!("Machine {name}\n  Metrics failed: {error}\n")),
            })
            .to_string()
    };
    printed(Printed::Metrics, text.as_bytes())?;
    export(
        otlp,
        machines.iter().filter_map(|(name, sample)| match sample {
            Sample::Sampled(snapshot) => Some((snapshot, Some(name.as_ref()))),
            Sample::Failed { .. } => None,
        }),
    )
    .await?;
    machines
        .values()
        .all(|sample| match sample {
            Sample::Sampled(snapshot) => !snapshot.has_failures(),
            Sample::Failed { .. } => false,
        })
        .then_some(())
        .ok_or(DeploymentError::PartialMetrics)
}

async fn export<'sample>(enabled: bool, snapshots: impl IntoIterator<Item = (&'sample Snapshot, Option<&'sample str>)>) -> Result<(), DeploymentError> {
    let warning = OptionFuture::from(enabled.then(|| zirbana_metrics::export(zirbana_metrics::ExportOptions::from_env(), snapshots))).await.transpose()?.flatten();
    if let Some(warning) = warning {
        tracing::warn!(%warning, "OTLP receiver accepted metrics with a warning");
    }
    Ok(())
}
