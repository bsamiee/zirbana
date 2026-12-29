use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::{ImageRepository, Source};
use zirbana::environment::Environment;
use zirbana::hosting::{Place, Workload};
use zirbana::names::Name;
use zirbana::overrides::Override;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, RecordedAddress, ResourceOptions, Segment};
use zirbana::route::{Route, Target};
use zirbana_docker::DockerError;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::image::Builds;
use crate::definition::values::Values;
use crate::network::ingress::Publication;
use crate::plan::report::Schema;
use crate::state::record::Replica;
use crate::state::renames::rekey;
use crate::state::{Snapshot, sealed};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RELEASE: &str = "release";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contents {
    pub app: App,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<ImageRepository>,
    pub place: Vec<Place>,
    pub overrides: Vec<Override>,
    pub routes: Vec<Route>,
    pub schemas: Vec<Schema>,
    pub identity: Fingerprint,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) credentials: BTreeSet<crate::rotation::Generation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) imports: BTreeMap<RecordedAddress, Option<Uuid>>,
}

impl Rename for Contents {
    fn renamed(self, renames: &Renames) -> Self {
        let schemas = self.schemas.into_iter().map(|schema| Schema { owner: schema.owner.renamed(renames), ..schema }).collect();
        Self { app: self.app.renamed(renames), place: self.place.renamed(renames), overrides: self.overrides.renamed(renames), routes: self.routes.renamed(renames), schemas, ..self }
    }
}

impl Contents {
    pub(crate) fn new(
        app: &App,
        named: &Environment,
        placement: &Placement,
        schemas: &[Schema],
        builds: &Builds<'_>,
        (values, imports): (Values<'_>, BTreeMap<RecordedAddress, Option<Uuid>>),
        (state, key): (&Snapshot, &SecretString),
    ) -> Result<Self, DeploymentError> {
        let credentials = crate::rotation::generations(values, app, &placement.resources.instances, state);
        if let Some((contents, _)) = builds.restored.get(app.id.name()) {
            return Ok(Self { credentials, imports, ..contents.clone() });
        }
        let id = Address::from(&app.id);
        let schemas = schemas.iter().filter(|schema| id.contains(&schema.owner)).cloned().collect::<Vec<_>>();
        let on = placement.processes.iter().filter(|run| run.process.app == app.id).map(|run| (&run.process, &run.on)).collect::<Vec<_>>();
        let is_own = |target: &Address| id.contains(target);
        let place = named.place.iter().filter(|rule| matches!(&rule.workload, Workload::Declared(address) if is_own(address))).cloned().collect::<Vec<_>>();
        let overrides = named.overrides.iter().filter(|stated| stated.app == app.id).cloned().collect::<Vec<_>>();
        let routes = named.routes.iter().filter(|route| matches!(&route.target, Target::Declared(address) if is_own(address)));
        let routes = routes.map(|route| Route { options: ResourceOptions::default(), ..route.clone() }).collect::<Vec<_>>();
        let environments = app.processes().map(|process| Ok((process.0, values.process(app, process).specification(key)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
        let [arguments, _] = values.build(app);
        let (built, arguments, app) = (builds.identities(app.id.name())?, arguments.specification(key)?, app.stated());
        let identities = built.into_iter().map(|built| sealed(key, &(&app, &place, &overrides, &routes, &schemas, &on, &environments, &arguments, built))).collect::<Result<Vec<_>, _>>()?;
        let recorded = state.record(&id.child(Segment::Release)).into_iter().flat_map(|record| record.open().into_iter().chain(&record.current));
        let repository = values.document.registry(named).filter(|_| !matches!(app.source, Source::Image(_))).cloned();
        let held = recorded
            .filter(|request| request.action != Action::Remove)
            .map(Self::read)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .find(|held| held.repository == repository && held.credentials == credentials && held.imports == imports && identities.contains(&held.identity));
        let identity = identities.first().copied().ok_or_else(|| DockerError::Missing { subject: id.to_string() })?;
        Ok(held.unwrap_or(Self { app, repository, place, overrides, routes, schemas, identity, credentials, imports }))
    }

    pub(crate) fn read(request: &Request<Address>) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&request.work) }

    pub(crate) fn registry_images<'images>(&self, digests: impl IntoIterator<Item = &'images Digest>) -> impl Iterator<Item = Reference> {
        match &self.app.source {
            Source::Image(image) => Either::Left(core::iter::once(image.reference.reference.clone())),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) =>
                Either::Right(digests.into_iter().filter_map(|digest| self.repository.as_ref().map(|repository| repository.as_ref().clone_with_digest(digest.to_string())))),
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Running {
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    pub images: BTreeMap<Name, Digest>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub containers: BTreeMap<Replica, String>,
    pub routes: Option<Publication>,
    pub last_runs: BTreeMap<Address, String>,
}

impl Running {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        Ok(Self {
            images: rekey(self.images, |name| renames.name::<{ Kind::Machine }>(name))?,
            containers: rekey(self.containers, |replica| replica.renamed(renames))?,
            routes: self.routes.map(|routes| routes.renamed(renames)).transpose()?,
            last_runs: rekey(self.last_runs, |address| address.renamed(renames))?,
        })
    }

    pub(crate) fn read(request: &Request<Address>) -> Result<Option<Self>, DeploymentError> { evidence(request, RELEASE) }

    pub(crate) fn outputs(&self) -> Result<Outputs, serde_json::Error> { Outputs::default().with(RELEASE, self) }

    pub(crate) fn on<'running>(&'running self, machine: &Name) -> impl Iterator<Item = &'running str> {
        self.containers.iter().filter(move |(replica, _)| replica.machine.as_ref() == Some(machine)).map(|(_, id)| id.as_str())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Release {
    pub contents: Contents,
    pub running: Running,
}

impl Release {
    pub(crate) fn read(request: &Request<Address>) -> Result<Option<Self>, DeploymentError> {
        let Some(running) = Running::read(request)? else { return Ok(None) };
        Ok(Some(Self { contents: Contents::read(request)?, running }))
    }

    pub(crate) fn published(&self) -> impl Iterator<Item = Reference> { self.contents.registry_images(self.running.images.values()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn without_apps(named: &Environment, omit: impl Fn(&Name) -> bool) -> Environment {
    let is_app = |address: &Address| address.root().try_as_app_ref().is_some_and(&omit);
    let mut retained = Environment { apps: None, ..named.clone() };
    retained.place.retain(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_app(address)));
    retained.routes.retain(|route| !matches!(&route.target, Target::Declared(address) if is_app(address)));
    retained.overrides.retain(|stated| !omit(stated.app.name()));
    retained
}

pub(crate) fn evidence<T: DeserializeOwned>(request: &Request<Address>, name: &str) -> Result<Option<T>, DeploymentError> {
    Ok(request.outputs().map_or_else(|| request.receipt(), |outputs| outputs.read(name))?)
}

pub(crate) fn is_resumed(record: &Record<Address>, contents: Option<&Contents>) -> Result<bool, DeploymentError> {
    let wanted = contents.map(serde_json::to_value).transpose()?;
    Ok(record.open().is_some_and(|open| wanted.map_or(open.action == Action::Remove, |wanted| open.action != Action::Remove && open.work == wanted)))
}

pub(crate) fn is_switched(record: &Record<Address>) -> Result<bool, DeploymentError> {
    let routes = |request: Option<&Request<Address>>| Ok::<_, DeploymentError>(request.map(Running::read).transpose()?.flatten().and_then(|running| running.routes));
    let (open, standing) = (routes(record.open())?, routes(record.current.as_ref())?);
    Ok(open.is_some() && open != standing)
}

pub(crate) fn kept(state: &Snapshot) -> Result<Vec<Running>, DeploymentError> {
    let returnable = state.earlier().map_or_default(|committed| committed.apps.into_values().collect::<BTreeSet<_>>());
    let standing = |app: &Address| state.record(&app.child(Segment::Release)).and_then(|record| record.current.as_ref());
    let replaced = state.released().filter(|(app, request)| standing(app).map_or_else(|| returnable.contains(&request.id), |standing| request.work != standing.work)).unique_by(|(app, _)| *app);
    state.releasing().chain(replaced.map(|(_, request)| request)).filter_map(|request| Running::read(request).transpose()).collect()
}
