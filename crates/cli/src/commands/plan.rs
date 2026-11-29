use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use clap::builder::ValueParser;
use zirbana_document::{Document, Environment, Source};
use zirbana_drivers::docker::{Docker, guest, observed};
use zirbana_drivers::locked;
use zirbana_drivers::secrets::{Downloaded, downloaded};
use zirbana_drivers::supervisor::{self, On};
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Steps, project};
use zirbana_planner::folder::{Home, Own, kept};
use zirbana_planner::plan::{Local, Plan, unheld};
use zirbana_planner::supervisor::{located, path};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Form, Kind, LOCAL, Name, Os, Served, Slot, Subject, literal, reserved};

use super::apply::carried_guest;
use super::emit::{Written, emitted};
use super::tend::tended;
use crate::error::{EngineError, Printed, Unbucketed};
use crate::host::{Host, SYSTEM, printed, processors, runtime};
use crate::local::{agent, changes, docker, install, needed, pulls, steps};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Mode {
    Plan,
    Apply,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Target {
    Local,
    Named(Name),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn targeted() -> ValueParser {
    ValueParser::new(|text: &str| {
        text.parse::<Name>().map(|name| match reserved(Kind::Environment) {
            Some(word) if word == name.as_ref() => Target::Local,
            Some(_) | None => Target::Named(name),
        })
    })
}

pub(crate) async fn local(written: &Written, document: &Document, host: &Host, bound: NonZero<usize>, mode: Mode) -> Result<(Local, Option<Docker>), EngineError> {
    let (home, environment, refused) = (&host.home.home, literal!(Name, LOCAL), |refusals| written.refused(document, None, refusals));
    let Resources { containers, daemons: stated, instances: _ } = resolved(document, SYSTEM).map_err(refused)?;
    let found = supervisor::found(On::Here(SYSTEM), path(SYSTEM), &stated, bound).await?;
    let supervised = located(stated, &found, &Subject::Local).map_err(refused)?;
    let install = install(host, &supervised).await?;
    let applying = matches!(mode, Mode::Apply);
    if applying {
        tended(home, bound).await;
    }
    let guarding = applying && matches!(SYSTEM, Os::Macos);
    let lock = if guarding { Some(locked(kept(Home::User(home), Own::GuestLock), fs_err::File::lock).await?) } else { None };
    let guest = needed(document, host, !containers.is_empty()).await?;
    let restarting = matches!(guest, Some(Guest::Made { running: true, edits: Some(_) }));
    let held = if restarting { docker(host).await? } else { None };
    let restarted = match &held {
        Some((docker, _)) => guest::running(docker).await?,
        None => Vec::new(),
    };
    let opening = Local { guest, restarted, install, containers: None, daemons: Vec::new() };
    if applying {
        printed(Printed::Plan, opening.to_string().as_bytes())?;
        carried_guest(document, host, opening.guest.as_ref()).await?;
    }
    drop(lock);
    let reach = match (SYSTEM, mode, &opening.guest) {
        (Os::Linux, Mode::Plan | Mode::Apply, _) | (Os::Macos, Mode::Plan, Some(Guest::Made { running: true, edits: _ })) | (Os::Macos, Mode::Apply, Some(_)) => true,
        (Os::Macos, Mode::Plan, Some(Guest::Make | Guest::Made { running: false, edits: _ }) | None) | (Os::Macos, Mode::Apply, None) => false,
    };
    let reached = match (mode, held) {
        (Mode::Plan, Some(answered)) => Some(answered),
        (Mode::Plan, None) | (Mode::Apply, _) if reach => docker(host).await?,
        (Mode::Plan | Mode::Apply, _) => None,
    };
    let containers = match (&reached, containers.is_empty()) {
        (Some((docker, daemon)), _) => {
            let named = project(&document.backend, &environment);
            let seen = observed(docker, &named, bound).await?;
            Some(steps(host, &named, &containers, &[], &seen, daemon.gateway, bound).await?)
        }
        (None, true) => Some(Steps::default()),
        (None, false) => None,
    };
    let daemons = iter::chain(changes(refused, host, document, &environment, &supervised, bound).await?, agent(host, document.local.docker.start).await?).collect();
    Ok((Local { containers, daemons, ..opening }, reached.map(|(docker, _)| docker)))
}

pub(crate) fn run(environment: &Target, json: bool, host: &Host) -> Result<(), EngineError> {
    async fn placed(written: &Written, document: &Document, named: &Environment, host: &Host, bound: NonZero<usize>) -> Result<Plan, EngineError> {
        let refused = |refusals| written.refused(document, Some(named), refusals);
        let placement = zirbana_resolver::placed(document, named).map_err(refused)?;
        let cloudflare = match (document.bucketed(), &host.cloudflare_token) {
            (true, Some(token)) => Some(token),
            (true, None) => return Err(EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless }),
            (false, _) => None,
        };
        let wanted = zirbana_resolver::secrets(document, named, &placement);
        let doppler = matches!(zirbana_resolver::form(document, named, Served::Slot(Slot::SecretStore)), Some(Form::DopplerProject));
        let (held, within) = if doppler && !wanted.is_empty() {
            let (project, config) = (&document.backend, named.id.name());
            let token = host.doppler_token.as_ref().ok_or_else(|| EngineError::Secretless { project: project.clone(), config: config.clone() })?;
            (downloaded(project, config, token).await?, Subject::Config { project: project.clone(), config: config.clone() })
        } else {
            (Downloaded { docker_auth_config: None, names: BTreeMap::new() }, Subject::Backend)
        };
        unheld(wanted, &held.names.keys().cloned().collect(), &within).map_err(refused)?;
        if let Some(token) = cloudflare {
            zirbana_store::checked(&zirbana_store::r2(document.backend.clone(), token).await?).await?;
        }
        let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let apps = document.apps.iter().filter(|app| running.contains(&app.id)).filter_map(|app| match &app.source {
            Source::Image(zirbana_document::Image { reference }) => Some(reference),
            Source::Base(_) | Source::Files(_) => None,
        });
        let references = iter::chain(placement.resources.containers.iter().map(|container| &container.image), apps);
        let images = pulls(references, held.docker_auth_config.as_ref(), bound).await?.into_values().collect();
        Ok(Plan::Placed { placement, images })
    }
    let (written, document) = emitted(&host.home.home)?;
    let (bound, runtime) = (processors()?, runtime()?);
    let plan = match environment {
        Target::Local => Plan::Local(runtime.block_on(local(&written, &document, host, bound, Mode::Plan))?.0),
        Target::Named(name) => match document.environment(name) {
            Some(named) => runtime.block_on(placed(&written, &document, named, host, bound))?,
            None => return Err(EngineError::Absent { environment: name.clone(), held: document.environments.iter().map(|held| held.id.name().clone()).collect() }),
        },
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    printed(Printed::Plan, text.as_bytes())
}
