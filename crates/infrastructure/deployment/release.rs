use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::hosting::Workload;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, ProcessReference, ResourceOptions, Segment};
use zirbana::route::{Route, Target};
use zirbana_docker::DockerError;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::{PinnedImage, platforms};
use zirbana_state::records::{Fingerprint, Revision};

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::{Builds, Engine, Runnable};
use crate::host::Host;
use crate::record::Identified;
use crate::ingress::Publication;
use crate::report::Schema;
use crate::state::{DeploymentIdentity, ReleaseSource, Snapshot, environment};

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: &str = "release";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [APPS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contents {
    pub app: Value,
    pub rules: BTreeMap<String, Vec<Value>>,
    pub schemas: Vec<Schema>,
    pub identity: Fingerprint,
}

impl Contents {
    pub(crate) fn new(
        app: &App,
        (named, placement, schemas): (&Environment, &Placement, &[Schema]),
        (builds, secrets): (&Builds<'_>, &BTreeMap<String, SecretString>),
        state: &mut Snapshot,
    ) -> Result<Self, DeploymentError> {
        if let Some((contents, _)) = builds.restored.get(app.id.name()) {
            return Ok(contents.clone());
        }
        let id = Address::from(&app.id);
        let (app, rules) = (&app.stated(), rules(named, &id)?);
        let schemas = schemas.iter().filter(|schema| id.contains(&schema.owner)).cloned().collect::<Vec<_>>();
        let secrets = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {})).map(|(key, _)| {
            let key = app_variable(&app.id, key);
            let value = secrets.get(key.as_ref()).map(ExposeSecret::expose_secret);
            (key, value)
        });
        let on = placement.processes.iter().filter(|run| run.process.app == app.id).map(|run| (&run.process, &run.on)).collect::<Vec<_>>();
        let (built, app, secrets) = (builds.identities(app.id.name())?, serde_json::to_value(app)?, secrets.collect::<BTreeMap<_, _>>());
        let identities = built.into_iter().map(|built| state.fingerprint(&(&app, &rules, &schemas, &on, &secrets, built)));
        let identities = identities.collect::<Result<Vec<_>, _>>()?;
        let record = state.record(&id.child(Segment::Release));
        let held = record.into_iter().flat_map(|record| record.open().into_iter().chain(&record.standing)).filter_map(Self::read);
        let held = held.into_iter().find(|held| identities.contains(&held.identity));
        let identity = identities.first().copied().ok_or_else(|| DockerError::Missing { subject: id.to_string() })?;
        Ok(held.unwrap_or(Self { app, rules, schemas, identity }))
    }

    pub(crate) fn read(request: &Request<Address>) -> Option<Self> { Self::deserialize(&request.work).ok() }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replica {
    #[serde_as(as = "Identified<{ Kind::Machine }>")]
    pub machine: Name,
    pub process: ProcessReference,
    pub number: Option<NonZero<usize>>,
    pub id: String,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Running {
    #[serde_as(as = "BTreeMap<Identified<{ Kind::Machine }>, _>")]
    pub images: BTreeMap<Name, Digest>,
    pub containers: BTreeMap<String, Replica>,
    pub routes: Option<Publication>,
}

impl Running {
    pub(crate) fn read(request: &Request<Address>) -> Result<Option<Self>, DeploymentError> { evidence(request, RELEASE) }

    pub(crate) fn outputs(&self) -> Result<Outputs, DeploymentError> { Ok(Outputs::default().with(RELEASE, self)?) }
}

// --- [ENVIRONMENT]

pub(crate) struct Release<'definition> {
    pub(crate) identity: DeploymentIdentity,
    builds: Builds<'definition>,
}

impl<'definition> Release<'definition> {
    pub(crate) fn begin(
        host: &Host,
        (contents, beside): (&BTreeMap<Name, Contents>, BTreeMap<Name, Fingerprint>),
        (stated, source): (&impl Serialize, Option<ReleaseSource>),
        (builds, covered): (Builds<'definition>, &BTreeSet<Address>),
        state: &mut Snapshot,
    ) -> Result<Self, DeploymentError> {
        let identities = contents.iter().map(|(app, held)| (app.clone(), held.identity)).chain(beside).collect::<BTreeMap<_, _>>();
        let fingerprint = state.fingerprint(&(stated, identities, builds.repository.map(ToString::to_string)))?;
        let held = state.resumed(covered).filter(|held| held.fingerprint == fingerprint && source.is_none_or(|source| held.source == Some(source)));
        let identity = held.cloned().unwrap_or_else(|| DeploymentIdentity { revision: Revision::new(host.started), fingerprint, source });
        let is_covered = |address: &Address| covered.contains(&environment()) || covered.iter().any(|app| app.contains(address));
        for (address, record) in state.records.iter_mut().filter(|(address, _)| is_covered(address)) {
            let [Segment::App(app), Segment::Release] = address.segments() else { continue };
            if !is_resumed(record, contents.get(app))? && !is_switched(record)? {
                record.reject(format!("release {} replaced it", identity.revision));
            }
        }
        state.begin_release(&identity, covered)?;
        Ok(Self { identity, builds })
    }

    pub(crate) async fn artifact(
        &self,
        app: &App,
        engines: &NEVec<Engine<'_>>,
        (images, bound): (&HashMap<Reference, PinnedImage>, NonZero<usize>),
    ) -> Result<BTreeMap<Name, (Runnable, Digest)>, DeploymentError> {
        let declared = match &app.source {
            Source::Image(source) => Some(images.get(source.reference()).ok_or_else(|| DockerError::Missing { subject: source.reference().to_string() })?),
            Source::Base(_) | Source::Files(_) => None,
        };
        let is_shared = declared.is_some() || self.builds.repository.is_some();
        let groups = engines.iter().into_group_map_by(|engine| match self.builds.restored.get(app.id.name()) {
            Some(_) => Some(engine.machine.to_string()),
            None => (!is_shared).then(|| platforms::display(engine.platform).to_string()),
        });
        let acquired = join_all(groups.into_values().filter_map(|group| NEVec::try_from_vec(group.into_iter().copied().collect())).map(async |group| {
            let image = match declared {
                Some(image) => image.clone(),
                None => Box::pin(self.builds.image(app, &group)).await?,
            };
            let acquiring = stream::iter(&group).map(async |engine| {
                let runnable = Runnable::from(engine.docker.acquire(&image, Some(engine.platform)).await?);
                Ok::<_, DeploymentError>((engine.machine.name().clone(), (runnable, image.digest.clone())))
            });
            acquiring.buffered(bound.get()).try_collect::<Vec<_>>().await
        }));
        acquired.await.into_iter().flatten_ok().collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn without_apps(named: &Environment) -> Environment {
    let is_app = |address: &Address| matches!(address.segments(), [Segment::App(_), ..]);
    let place = named.place.iter().filter(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_app(address))).cloned().collect();
    let routes = named.routes.iter().filter(|route| !matches!(&route.target, Target::Declared(address) if is_app(address))).cloned().collect();
    Environment { apps: None, overrides: Vec::new(), place, routes, ..named.clone() }
}

fn rules(named: &Environment, app: &Address) -> Result<BTreeMap<String, Vec<Value>>, DeploymentError> {
    let place = named.place.iter().filter(|rule| matches!(&rule.workload, Workload::Declared(address) if app.contains(address))).map(serde_json::to_value);
    let overrides = named.overrides.iter().filter(|stated| Address::from(&stated.app) == *app).map(serde_json::to_value);
    let routes = named.routes.iter().filter(|route| matches!(&route.target, Target::Declared(address) if app.contains(address))).map(|route| serde_json::to_value(Route { options: ResourceOptions::default(), ..route.clone() }));
    Ok(BTreeMap::from([
        ("place".to_owned(), place.collect::<Result<_, _>>()?),
        ("overrides".to_owned(), overrides.collect::<Result<_, _>>()?),
        ("routes".to_owned(), routes.collect::<Result<_, _>>()?),
    ]))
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

pub(crate) fn recorded(state: &Snapshot) -> Result<Vec<Running>, DeploymentError> {
    let records = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(_), Segment::Release]));
    records.flat_map(|(_, record)| record.standing.iter().chain(record.open())).filter_map(|request| Running::read(request).transpose()).collect()
}

pub(crate) fn kept(state: &Snapshot) -> Result<Vec<Running>, DeploymentError> {
    let replaced = state.replaced().filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(recorded(state)?.into_iter().chain(replaced).collect())
}

pub(crate) fn containers<'running>(kept: &'running [Running], machine: &Name) -> BTreeSet<&'running str> {
    kept.iter().flat_map(|running| running.containers.values()).filter(|replica| replica.machine == *machine).map(|replica| replica.id.as_str()).collect()
}

pub(crate) fn images<'running>(running: impl IntoIterator<Item = &'running Running>, machine: &Name) -> Vec<Digest> {
    running.into_iter().filter_map(|running| running.images.get(machine)).cloned().collect()
}
