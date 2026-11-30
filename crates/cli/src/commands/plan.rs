use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use clap::builder::ValueParser;
use zirbana_docker::{Docker, Guest, Steps, observe_project, project, running};
use zirbana_document::{Document, Environment, Form, Kind, LOCAL, Name, Os, SYSTEM, Served, Slot, Source, Subject, literal, reserved};
use zirbana_drivers::locked;
use zirbana_drivers::supervisor::{self, On};
use zirbana_image::acquisitions;
use zirbana_plan::{EngineHome, Own, Resources, kept, resolved, unheld};
use zirbana_planner::plan::{Local, Plan};
use zirbana_planner::supervisor::located;
use zirbana_vendors::doppler::{Secrets, download_secrets};

use super::apply::carried_guest;
use super::emit::Written;
use super::tend::tended;
use crate::error::{EngineError, Printed, Unbucketed};
use crate::host::{Host, printed, processors, ran};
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
    let found = supervisor::found(On::Here(SYSTEM), SYSTEM.default_path(), &stated, bound).await?;
    let supervised = located(stated, &found, &Subject::Local).map_err(refused)?;
    let install = install(host, &supervised).await?;
    let applying = matches!(mode, Mode::Apply);
    if applying {
        tended(home, bound).await;
    }
    let guarding = applying && matches!(SYSTEM, Os::Macos);
    let lock = if guarding { Some(locked(kept(EngineHome::User(home), Own::GuestLock), fs_err::File::lock).await?) } else { None };
    let guest = needed(document, host, !containers.is_empty()).await?;
    let restarting = matches!(guest, Some(Guest::Made { running: true, edits: Some(_) }));
    let held = if restarting { docker(host).await? } else { None };
    let restarted = match &held {
        Some((docker, _)) => running(docker).await?,
        None => Vec::new(),
    };
    let opening = Local { guest, restarted, install, acquisitions: Vec::new(), containers: None, daemons: Vec::new() };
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
    let (acquisitions, containers) = match (&reached, containers.is_empty()) {
        (Some((docker, daemon)), _) => {
            let named = project(&document.backend, &environment);
            let seen = observe_project(docker, &named, bound).await?;
            let (pulled, stepped) = steps(host, &named, &containers, &[], &seen, daemon.gateway, bound).await?;
            (acquisitions(&stepped, &pulled), Some(stepped))
        }
        (None, true) => (Vec::new(), Some(Steps::default())),
        (None, false) => (Vec::new(), None),
    };
    let daemons = iter::chain(changes(refused, host, document, &environment, &supervised, bound).await?, agent(host, document.local.docker.start).await?).collect();
    Ok((Local { acquisitions, containers, daemons, ..opening }, reached.map(|(docker, _)| docker)))
}

pub(crate) fn run(invoked: &'static str, environment: &Target, json: bool, host: &Host) -> Result<(), EngineError> {
    async fn placed(written: &Written, document: &Document, named: &Environment, host: &Host, bound: NonZero<usize>) -> Result<Plan, EngineError> {
        let refused = |refusals| written.refused(document, Some(named), refusals);
        let placement = zirbana_plan::placed(document, named).map_err(refused)?;
        let cloudflare = match (document.bucketed(), &host.cloudflare_token) {
            (true, Some(token)) => Some(token),
            (true, None) => return Err(EngineError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless }),
            (false, _) => None,
        };
        let wanted = zirbana_plan::secrets(document, named, &placement);
        let doppler = matches!(zirbana_plan::form(document, named, Served::Slot(Slot::SecretStore)), Some(Form::DopplerProject));
        let (held, within) = if doppler && !wanted.is_empty() {
            let (project, config) = (&document.backend, named.id.name());
            let token = host.doppler_token.as_ref().ok_or_else(|| EngineError::Secretless { project: project.clone(), config: config.clone() })?;
            (download_secrets(project, config, token).await?, Subject::Config { project: project.clone(), config: config.clone() })
        } else {
            (Secrets { docker_auth_config: None, names: BTreeMap::new() }, Subject::Backend)
        };
        unheld(wanted, &held.names.keys().cloned().collect(), &within).map_err(refused)?;
        if let Some(token) = cloudflare {
            super::bootstrap::r2(document.backend.clone(), token).await?.check().await?;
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
    let bound = processors()?;
    let plan = ran(invoked, host, async |run, written, document| match environment {
        Target::Local => Ok(Plan::Local(run.bounded(async || local(&written, &document, host, bound, Mode::Plan).await).await?.0)),
        Target::Named(name) => match document.environment(name) {
            Some(named) => run.bounded(async || placed(&written, &document, named, host, bound).await).await,
            None => Err(EngineError::Absent { environment: name.clone(), held: document.environments.iter().map(|held| held.id.name().clone()).collect() }),
        },
    })?;
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    printed(Printed::Plan, text.as_bytes())
}
