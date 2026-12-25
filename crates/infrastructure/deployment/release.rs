use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use oci_spec::image::Digest;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};
use zirbana::app::{App, Setting};
use zirbana::environment::{Environment, Override};
use zirbana::hosting::{Place, Workload};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment};
use zirbana::route::{Route, Target};
use zirbana_docker::DockerError;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::Builds;
use crate::ingress::Publication;
use crate::report::Schema;
use crate::state::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: &str = "release";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contents {
    pub app: App,
    pub place: Vec<Place>,
    pub overrides: Vec<Override>,
    pub routes: Vec<Route>,
    pub schemas: Vec<Schema>,
    pub identity: Fingerprint,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replica {
    #[serde_as(as = "TryFromInto<Id<{ Kind::Machine }>>")]
    pub machine: Name,
    pub process: ProcessReference,
    pub number: Option<NonZero<usize>>,
    pub id: String,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Running {
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    pub images: BTreeMap<Name, Digest>,
    pub containers: BTreeMap<String, Replica>,
    pub routes: Option<Publication>,
    pub last_runs: BTreeMap<Address, String>,
    pub volumes: BTreeMap<String, Mounted>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mounted {
    #[serde_as(as = "TryFromInto<Id<{ Kind::Machine }>>")]
    pub machine: Name,
    pub process: ProcessReference,
    pub number: Option<NonZero<usize>>,
    pub path: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTENTS]

impl Contents {
    pub(crate) fn new(
        app: &App,
        named: &Environment,
        placement: &Placement,
        schemas: &[Schema],
        builds: &Builds<'_>,
        secrets: &BTreeMap<String, SecretString>,
        state: &mut Snapshot,
    ) -> Result<Self, DeploymentError> {
        if let Some((contents, _)) = builds.restored.get(app.id.name()) {
            return Ok(contents.clone());
        }
        let id = Address::from(&app.id);
        let schemas = schemas.iter().filter(|schema| id.contains(&schema.owner)).cloned().collect::<Vec<_>>();
        let secrets = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {})).map(|(key, _)| {
            let key = app_variable(&app.id, key);
            let value = secrets.get(key.as_ref()).map(ExposeSecret::expose_secret);
            (key, value)
        });
        let on = placement.processes.iter().filter(|run| run.process.app == app.id).map(|run| (&run.process, &run.on)).collect::<Vec<_>>();
        let is_own = |target: &Address| id.contains(target);
        let place = named.place.iter().filter(|rule| matches!(&rule.workload, Workload::Declared(address) if is_own(address))).cloned().collect::<Vec<_>>();
        let overrides = named.overrides.iter().filter(|stated| stated.app == app.id).cloned().collect::<Vec<_>>();
        let routes = named.routes.iter().filter(|route| matches!(&route.target, Target::Declared(address) if is_own(address)));
        let routes = routes.map(|route| Route { options: ResourceOptions::default(), ..route.clone() }).collect::<Vec<_>>();
        let (built, app, secrets) = (builds.identities(app.id.name())?, app.stated(), secrets.collect::<BTreeMap<_, _>>());
        let identities = built.into_iter().map(|built| state.fingerprint(&(&app, &place, &overrides, &routes, &schemas, &on, &secrets, built))).collect::<Result<Vec<_>, _>>()?;
        let recorded = state.record(&id.child(Segment::Release)).into_iter().flat_map(|record| record.open().into_iter().chain(&record.standing));
        let held = recorded.filter_map(|request| Self::read(request).ok()).find(|held| identities.contains(&held.identity));
        let identity = identities.first().copied().ok_or_else(|| DockerError::Missing { subject: id.to_string() })?;
        Ok(held.unwrap_or(Self { app, place, overrides, routes, schemas, identity }))
    }

    pub(crate) fn read(request: &Request<Address>) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&request.work) }
}

pub(crate) fn without_apps(named: &Environment) -> Environment {
    let is_app = |address: &Address| matches!(address.segments(), [Segment::App(_), ..]);
    let place = named.place.iter().filter(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_app(address))).cloned().collect();
    let routes = named.routes.iter().filter(|route| !matches!(&route.target, Target::Declared(address) if is_app(address))).cloned().collect();
    Environment { apps: None, overrides: Vec::new(), place, routes, ..named.clone() }
}

// --- [EVIDENCE]

impl Running {
    pub(crate) fn read(request: &Request<Address>) -> Result<Option<Self>, DeploymentError> { evidence(request, RELEASE) }

    pub(crate) fn outputs(&self) -> Result<Outputs, serde_json::Error> { Outputs::default().with(RELEASE, self) }

    pub(crate) fn on<'running>(&'running self, machine: &Name) -> impl Iterator<Item = &'running str> {
        self.containers.values().filter(move |replica| replica.machine == *machine).map(|replica| replica.id.as_str())
    }

    pub(crate) fn volume(&self, wanted: &Mounted) -> Option<&str> { self.volumes.iter().find(|(_, held)| *held == wanted).map(|(volume, _)| volume.as_str()) }

    pub(crate) fn former(&self, unit: &str, machine: &Name, process: &ProcessReference, number: Option<NonZero<usize>>) -> Option<&str> {
        let is_former = |(held, replica): &(&String, &Replica)| held.as_str() != unit && (&replica.machine, &replica.process, replica.number) == (machine, process, number);
        self.containers.iter().find(is_former).map(|(_, replica)| replica.id.as_str())
    }
}

pub(crate) fn evidence<T: DeserializeOwned>(request: &Request<Address>, name: &str) -> Result<Option<T>, DeploymentError> {
    let held = match &request.outcome {
        Some(Ok(outputs)) => outputs.values.get(name),
        Some(Err(_)) => None,
        None => request.receipt.as_ref(),
    };
    Ok(held.map(serde_path_to_error::deserialize).transpose()?)
}

pub(crate) fn is_resumed(record: &Record<Address>, contents: Option<&Contents>) -> Result<bool, DeploymentError> {
    let wanted = contents.map(serde_json::to_value).transpose()?;
    Ok(record.open().is_some_and(|open| wanted.map_or(open.action == Action::Remove, |wanted| open.action != Action::Remove && open.work == wanted)))
}

pub(crate) fn is_switched(record: &Record<Address>) -> Result<bool, DeploymentError> {
    let routes = |request: Option<&Request<Address>>| Ok::<_, DeploymentError>(request.map(Running::read).transpose()?.flatten().and_then(|running| running.routes));
    let (open, standing) = (routes(record.open())?, routes(record.standing.as_ref())?);
    Ok(open.is_some() && open != standing)
}

pub(crate) fn kept(state: &Snapshot) -> Result<Vec<Running>, DeploymentError> {
    let returnable = state.earlier().map_or_default(|committed| committed.apps.into_values().collect::<BTreeSet<_>>());
    let standing = |app: &Address| state.record(&app.child(Segment::Release)).and_then(|record| record.standing.as_ref());
    let replaced = state.released().filter(|(app, request)| standing(app).map_or_else(|| returnable.contains(&request.id), |standing| request.work != standing.work)).unique_by(|(app, _)| *app);
    state.releasing().chain(replaced.map(|(_, request)| request)).filter_map(|request| Running::read(request).transpose()).collect()
}
