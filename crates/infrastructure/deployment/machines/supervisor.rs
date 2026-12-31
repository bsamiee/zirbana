use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use nonempty_collections::NEVec;
use sd_notify::{NotifyState, notify, watchdog_enabled};
use serde::{Deserialize, Serialize};
use tokio::time::interval;
use zirbana::app::process::{Live, Liveness, Ready};
use zirbana::daemon::{HostDuty, Readiness};
use zirbana::decoding::read;
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::liveness::Containers;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::placement::Placement;
use zirbana_service_manager::liveness::{self, Probes, Question, Record, Records, Restarted, Services, Start, Supervised, Watchdog};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Service, Trigger};

use super::daemons::{UnitName, settings_path};
use crate::DeploymentError;
use crate::containers::volumes::shared::SharedDirectory;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{NAMESPACE, ingress_project};
use crate::host::paths::{EngineHome, Location};
use crate::network::ingress::served;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Settings {
    pub(crate) project: String,
    pub(crate) services: BTreeMap<String, Supervised>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) volumes: BTreeMap<PathBuf, SharedDirectory>,
}

impl Settings {
    pub(crate) fn new(project: &Project, placement: &Placement, machine: &Id<{ Kind::Machine }>) -> Option<Self> {
        let resources = &placement.resources;
        let services = resources.daemons.iter().filter(|daemon| daemon.on == *machine).filter_map(|daemon| {
            let Some(Liveness::Probe(live)) = &daemon.keep.live else { return None };
            let probes = match &daemon.keep.ready {
                Some(Readiness::Probe(Ready { probe, within })) => Probes { liveness: declared(live), readiness: Some(probe.into()), starts_within: (*within).into() },
                Some(Readiness::Notify) | None => Probes { liveness: declared(live), starts_within: Ready::within().into(), .. },
            };
            Some((UnitName::Daemon(daemon.id.clone()).service_name(project), Supervised { user: daemon.user.as_ref().map(ToString::to_string), probes }))
        });
        let services = services.collect::<BTreeMap<_, _>>();
        let containers = resources.containers.iter().filter(|container| container.on == *machine).map(|container| &container.keep);
        let mut programs = containers.chain(placement.runs_on(machine).map(|(run, _)| &run.keep));
        let mut routed = placement.routes.iter().filter_map(|route| served(placement, route.route.target.declared()?));
        let is_needed = !services.is_empty()
            || programs.any(|keep| keep.live.is_some())
            || routed.any(|(machines, _)| machines.contains(&machine))
            || placement.entrances.contains(machine) && !placement.routes.is_empty()
            || resources.volumes.iter().any(|volume| volume.storage.is_some() && volume.on.machines().any(|on| on == machine));
        is_needed.then(|| Self { project: project.name.clone(), services, volumes: BTreeMap::new() })
    }

    pub(crate) fn service(&self, project: &Project, version: &str) -> Result<Service, DeploymentError> {
        const LONGEST_TURN: Duration = Duration::from_mins(1);
        let unit = self.unit(UnitName::from(HostDuty::Supervisor).place(project), &EngineHome::System.path(Location::Engine { version }))?;
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, watchdog: Some(LONGEST_TURN), .. }, ..unit })
    }
}

impl Duty for Settings {
    const NAME: &'static str = HostDuty::Supervisor.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let Self { project, services: programs, volumes } = self;
        let project = Project::new(NAMESPACE, project);
        let entrance = Some(ingress_project(&project).into_owned()).filter(|entrance| *entrance != project);
        let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
        let services = Services { manager: EngineHome::System.services(), scope: Scope::System, programs };
        let containers = Containers::new(&docker, NEVec::from((project.clone(), entrance.into_iter().collect())), async |device, starting| match volumes.get(device) {
            Some(volume) => Ok(volume.while_here(&Machine::LOCAL, async { Ok(starting.await?) }).await?.is_some()),
            None => Ok(starting.await.map(|()| true)?),
        });
        let watchdog = Watchdog::from(recorded(&Machine::LOCAL, &project).await?);
        let recording = async {
            let mut records = watchdog.records();
            while records.changed().await.is_ok() {
                let current = records.borrow_and_update().clone();
                if let Err(error) = record(&project, &current).await {
                    tracing::warn!(error = %Report::new(&error), "could not record which programs were restarted");
                }
            }
        };
        let supervising = async || {
            tokio::join!(watchdog.supervise(&services), watchdog.supervise(&containers), recording, notify_systemd());
            Ok(())
        };
        run.serve(supervising).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::infinite_loop, reason = "it ends with the run that watches beside it")]
async fn notify_systemd() {
    let Some(limit) = watchdog_enabled() else { return };
    let mut clock = interval(limit / 2);
    loop {
        clock.tick().await;
        if let Err(error) = notify(&[NotifyState::Watchdog]) {
            tracing::warn!(%error, "systemd did not take the notification of its watchdog");
        }
    }
}

pub(crate) fn declared(Live { probe, every, within, failures }: &Live<NonZero<u16>>) -> liveness::Liveness {
    liveness::Liveness { question: Question::Check(probe.into()), every: (*every).into(), within: (*within).into(), failures: *failures }
}

// --- [RECORDS]

fn path(project: &Project) -> PathBuf { settings_path(project, "programs") }

pub(crate) async fn recorded(machine: &Machine, project: &Project) -> Result<Records, DeploymentError> {
    let recorded = machine.root().read(&path(project)).await?;
    let decoded = recorded.map(|recorded| read(&recorded)).transpose();
    Ok(decoded.inspect_err(|error| tracing::warn!(error = %Report::new(error), "nobody can read what the supervisor recorded, so it begins anew")).ok().flatten().unwrap_or_default())
}

async fn record(project: &Project, records: &Records) -> Result<(), DeploymentError> {
    let content = Content::file(serde_json::to_vec(records)?, 0o600);
    Machine::LOCAL.root().place([(path(project), content)]).await?;
    Ok(())
}

pub(crate) fn note(name: &str, record: Option<&Record>, start: Start, since: Option<Timestamp>, probes: Option<&Probes>) -> Option<String> {
    let restarted = record.and_then(|record| Some((record.restarts, record.last.as_ref().filter(|last| last.start == start)?)));
    let is_unproven = |Probes { liveness, starts_within, .. }: &&Probes| {
        let age = since.and_then(|since| Duration::try_from(Timestamp::now().duration_since(since)).ok());
        record.is_none_or(|record| record.passed != *liveness) && age.is_some_and(|age| age > *starts_within + liveness.every)
    };
    restarted.map(|(restarts, Restarted { at, reason, .. })| format!("{name} hung and was restarted by its machine at {at}, as {reason}. Restarts so far: {restarts}")).or_else(|| {
        let Probes { liveness, .. } = probes.filter(is_unproven)?;
        Some(format!("{name} has not passed its liveness probe once, so its machine leaves it running when it hangs. The probe asks every {:?}", liveness.every))
    })
}
