use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_document::{Document, Environment, Source};
use zirbana_drivers::docker::{guest, observed};
use zirbana_drivers::secrets::downloaded;
use zirbana_drivers::supervisor::{self, On};
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Steps, endpoint};
use zirbana_planner::plan::{Local, Plan, unheld};
use zirbana_planner::supervisor::{located, path};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{DOCKER_AUTH_CONFIG, Form, Kind, Name, Os, Subject, reserved};

use super::emit::{Written, emitted};
use crate::error::{EngineError, Unbucketed};
use crate::host::{Host, SYSTEM, printed, processors, runtime};
use crate::local::{agent, changes, docker, install, needed, pulls, steps};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(environment: &Name, json: bool, host: &Host) -> Result<(), EngineError> {
    async fn here(written: &Written, document: &Document, environment: &Name, host: &Host, bound: NonZero<usize>) -> Result<Plan, EngineError> {
        let refused = |refusals| written.refused(None, refusals);
        let Resources { containers, daemons: stated, instances: _ } = resolved(document, SYSTEM).map_err(refused)?;
        let found = supervisor::found(On::Here(SYSTEM), path(SYSTEM), &stated).await?;
        let supervised = located(stated, &found, &Subject::Local).map_err(refused)?;
        let guest = needed(document, host, !containers.is_empty()).await?;
        let answering = match SYSTEM {
            Os::Macos => matches!(guest, Some(Guest::Made { running: true, edits: _ })),
            Os::Linux => fs_err::tokio::try_exists(endpoint(SYSTEM, &host.home.home)).await?,
        };
        let reached = if answering { docker(host).await? } else { None };
        let restarted = match (&guest, &reached) {
            (Some(Guest::Made { running: true, edits: Some(_) }), Some((docker, _))) => guest::running(docker).await?,
            (Some(Guest::Make | Guest::Made { running: _, edits: _ }) | None, _) => Vec::new(),
        };
        let stepped = match (&reached, containers.is_empty()) {
            (Some((docker, daemon)), _) => {
                let held = observed(docker, &document.backend, bound).await?;
                Some(steps(host, &document.backend, &containers, &[], &held, daemon.gateway, bound).await?)
            }
            (None, true) => Some(Steps::default()),
            (None, false) => None,
        };
        let install = install(host, &supervised).await?;
        let daemons = iter::chain(changes(refused, host, document, environment, &supervised).await?, agent(host, document).await?).collect();
        Ok(Plan::Local(Local { guest, restarted, install, containers: stepped, daemons }))
    }
    async fn placed(written: &Written, document: &Document, named: &Environment, host: &Host, bound: NonZero<usize>) -> Result<Plan, EngineError> {
        let refused = |refusals| written.refused(Some(named), refusals);
        let placement = zirbana_resolver::placed(document, named).map_err(refused)?;
        let token = match (document.bucketed(), &host.cloudflare_token) {
            (true, Some(token)) => Some(token),
            (true, None) => return Err(EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless }),
            (false, _) => None,
        };
        let wanted = zirbana_resolver::secrets(document, named, &placement);
        let doppler = iter::chain(&named.forms, &document.forms).any(|form| *form == Form::DopplerProject);
        let (held, within) = if doppler && !wanted.is_empty() {
            let (project, config) = (document.backend.to_string(), &named.id.name);
            (downloaded(&project, config, host.doppler_token.as_ref()).await?, Subject::Config { project, config: config.clone() })
        } else {
            (BTreeMap::new(), Subject::Backend)
        };
        unheld(wanted, &held.keys().cloned().collect(), &within).map_err(refused)?;
        if let Some(token) = token {
            zirbana_store::checked(&zirbana_store::r2(document.backend.clone(), token).await?).await?;
        }
        let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let apps = document.apps.iter().filter(|app| running.contains(&app.id)).filter_map(|app| match &app.source {
            Source::Image(zirbana_document::Image { reference }) => Some(reference),
            Source::Base(_) | Source::Files(_) => None,
        });
        let references = iter::chain(placement.resources.containers.iter().map(|container| &container.image), apps);
        let images = pulls(references, held.get(DOCKER_AUTH_CONFIG), bound).await?.into_values().collect();
        Ok(Plan::Placed { placement, images })
    }
    let (written, document) = emitted(&host.home.home)?;
    let local = reserved(Kind::Environment).is_some_and(|word| environment.as_ref() == word);
    let (bound, runtime) = (processors()?, runtime()?);
    let plan = match (local, document.environment(environment)) {
        (true, _) => runtime.block_on(here(&written, &document, environment, host, bound))?,
        (false, Some(named)) => runtime.block_on(placed(&written, &document, named, host, bound))?,
        (false, None) => return Err(EngineError::Absent { environment: environment.clone(), held: document.environments.iter().map(|held| held.id.name.clone()).collect() }),
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    printed("the plan", text.as_bytes())
}
