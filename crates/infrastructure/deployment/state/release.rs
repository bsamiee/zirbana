use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::Name;
use zirbana::overrides::Override;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedAddress, ResourceOptions, Segment};
use zirbana::registry::ImageRepository;
use zirbana::resource::connection::Property;
use zirbana::route::{Addressed, Route, Target};
use zirbana_build::BuildInputs;
use zirbana_docker::DockerError;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::procedure::{Cause, Stage, Undo, Withdrawal};
use zirbana_provisioning::record::Request;
use zirbana_rollouts::copies::{Split, Versions, Weight};
use zirbana_rollouts::rollout::{self, Rollout, Strategy};
use zirbana_state::exchange::Receipt;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::definition::values::Values;
use crate::state::replicas::Placed;
use crate::state::work::workloads::Generation;
use crate::state::work::{Infrastructure, Rewrite, stored};
use crate::state::{Snapshot, sealed};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RELEASES]

#[stored]
pub struct Contents {
    pub app: App,
    pub repository: Option<Box<ImageRepository>> = None,
    pub place: Vec<Place> = Vec::new(),
    pub overrides: Vec<Override> = Vec::new(),
    pub routes: Vec<Route> = Vec::new(),
    pub schemas: BTreeMap<Address, String> = BTreeMap::new(),
    pub identity: Fingerprint,
    pub credentials: BTreeSet<Generation> = BTreeSet::new(),
    pub imports: BTreeMap<RecordedAddress, Receipt> = BTreeMap::new(),
}

impl Contents {
    pub(crate) fn new(
        app: &App,
        values: Values<'_>,
        schemas: &BTreeMap<Address, String>,
        built: Vec<Value>,
        (credentials, imports): (BTreeSet<Generation>, BTreeMap<RecordedAddress, Receipt>),
        (state, key): (&Snapshot, &SecretString),
    ) -> Result<Self, DeploymentError> {
        let (id, named) = (Address::from(&app.id), values.view.environment);
        let schemas = schemas.iter().filter(|(owner, _)| id.contains(owner)).map(|(owner, digest)| (owner.clone(), digest.clone())).collect::<BTreeMap<_, _>>();
        let is_own = |target: &Address| id.contains(target);
        let place = named.place.iter().filter(|rule| matches!(&rule.workload, Workload::Declared(address) if is_own(address))).filter_map(sizes).collect::<Vec<_>>();
        let overrides = named.overrides.iter().filter(|stated| stated.app == app.id).cloned().collect::<Vec<_>>();
        let routes = values.routes().map(|routed| &routed.route).filter(|route| matches!(&route.target, Target::Declared(address) if is_own(address)));
        let routes = routes.map(|route| Route { options: ResourceOptions::default(), ..route.clone() }).collect::<Vec<_>>();
        let environments = app.processes().map(|process| Ok((process.name, values.process(app, process.name).specification(key)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
        let [arguments, _] = values.build(app);
        let (arguments, app) = (arguments.specification(key)?, app.stated());
        let (program, stated) = (app.without_documents(), overrides.iter().filter_map(Override::without_rollout).collect::<Vec<_>>());
        let identities = built.into_iter().map(|built| sealed(key, &(&program, &place, &stated, &routes, &schemas, &environments, &arguments, built))).collect::<Result<Vec<_>, _>>()?;
        let recorded = state.record(&id.child(Segment::Release)).into_iter().flat_map(|record| record.open().into_iter().chain(&record.current)).filter(|request| request.action != Action::Remove);
        let repository = values.repository().filter(|_| !matches!(app.source, Source::Image(_))).cloned().map(Box::new);
        let is_repeated = |contents: &&Self| (&contents.repository, &contents.credentials, &contents.imports) == (&repository, &credentials, &imports) && identities.contains(&contents.identity);
        let repeated = recorded.filter_map(|request| request.work_of::<Self>()).find(is_repeated).cloned();
        let identity = identities.first().copied().ok_or_else(|| DockerError::Missing { subject: id.to_string() })?;
        Ok(repeated.unwrap_or(Self { app, repository, place, overrides, routes, schemas, identity, credentials, imports }))
    }

    pub(crate) fn schema(&self, database: &Address) -> Option<&str> { self.schemas.get(database).map(String::as_str) }
    pub(crate) fn strategy(&self) -> Option<&Strategy<Duration>> { self.overrides.iter().find_map(|stated| stated.rollout.as_ref()) }

    pub(crate) fn addressed(&self, environment: &Environment) -> impl Iterator<Item = Addressed> {
        self.routes.iter().filter_map(move |route| Some(Addressed { hostname: environment.hostname(route).ok()??, zone: environment.route_zone(route)?.clone(), route: route.clone() }))
    }

    pub(crate) fn registry_images<'images>(&self, digests: impl IntoIterator<Item = &'images Digest>) -> impl Iterator<Item = Reference> {
        match &self.app.source {
            Source::Image(image) => Either::Left(core::iter::once(image.reference.reference.clone())),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) =>
                Either::Right(digests.into_iter().filter_map(|digest| self.repository.as_deref().map(|repository| repository.as_ref().clone_with_digest(digest.to_string())))),
        }
    }
}

#[stored(PartialOrd, Ord, schemars::JsonSchema)]
pub struct Replica {
    pub owner: Address,
    pub target: Option<ComputeTarget>,
    pub number: Option<NonZero<usize>>,
}

impl Replica {
    pub fn machine(&self) -> Option<&Name> { self.target.as_ref()?.try_as_machine_ref().map(Id::name) }

    pub(crate) fn selected(&self, address: &Address) -> bool {
        match (self.owner.kind(), address.segments().strip_prefix(self.owner.segments())) {
            (Kind::Container | Kind::Process, Some([])) => true,
            (Kind::Process, Some([Segment::Replica(copy)])) => self.number == Some(*copy),
            (Kind::Process, Some([on @ (Segment::Machine(_) | Segment::Cluster(_)), Segment::Replica(copy)])) =>
                self.target.as_ref().is_some_and(|target| Address::from(target).segments() == [on.clone()]) && self.number == Some(*copy),
            _ => false,
        }
    }
}

impl fmt::Display for Replica {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.owner)?;
        self.number.iter().try_for_each(|number| write!(out, " replica {number}"))?;
        self.target.iter().try_for_each(|target| write!(out, " on {target}"))
    }
}

#[stored(Default)]
pub struct Running {
    pub images: BTreeMap<ComputeTarget, Digest> = BTreeMap::new(),
    pub inputs: Option<BuildInputs> = None,
    pub last_runs: BTreeMap<Address, String> = BTreeMap::new(),
}

impl Running {
    pub(crate) fn read(request: &Request<Infrastructure>) -> Option<&Self> { request.outputs_of::<Contents>().or_else(|| Some(&request.receipt_of::<Contents>()?.running)) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Release {
    pub contents: Contents,
    pub running: Running,
}

impl Release {
    pub(crate) fn read(request: &Request<Infrastructure>) -> Option<Self> { Some(Self { contents: request.work_of::<Contents>()?.clone(), running: Running::read(request)?.clone() }) }
}

#[stored(schemars::JsonSchema)]
pub struct RefusedStart {
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub reasons: BTreeMap<Address, String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitingVersion {
    pub request: Request<Infrastructure>,
    pub placed: BTreeMap<Address, BTreeMap<ComputeTarget, usize>>,
    pub imports: BTreeMap<RecordedAddress, BTreeSet<Property>>,
    pub refused: Option<RefusedStart>,
}

impl WaitingVersion {
    pub(crate) fn copies(&self) -> BTreeMap<ComputeTarget, usize> {
        let placed = self.placed.values().flatten().map(|(target, copies)| (target.clone(), *copies));
        placed.into_grouping_map().sum().into_iter().collect()
    }
}

// --- [ROLLOUTS]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RolloutStage {
    pub rollout: Rollout = Rollout::Beginning,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub obstacles: Vec<String> = Vec::new(),
    pub strategy: Strategy<Duration>,
    pub running: Running,
    pub parts: BTreeMap<Address, Request<Infrastructure>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub placed: BTreeMap<Address, Placed> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub former: BTreeMap<Address, Placed> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub is_replaced: bool = false,
}

impl RolloutStage {
    pub(crate) const fn split(&self) -> Split { if self.is_replaced { Split::Both(Weight::WHOLE) } else { self.rollout.split() } }

    pub(crate) fn renewed(self, next: Self) -> Self {
        let running = Running { images: self.running.images.into_iter().chain(next.running.images).collect(), inputs: self.running.inputs.or(next.running.inputs), .. };
        let former = if self.former.is_empty() { next.former } else { self.former };
        Self { running, parts: next.parts, placed: next.placed, former, ..self }
    }

    pub(super) const fn stage(&self) -> &'static str {
        match &self.rollout {
            _ if self.is_replaced => "replaced",
            Rollout::Beginning => "beginning",
            rollout if rollout.since().is_some() => "comparing",
            Rollout::Advancing { .. } | Rollout::Returning(_) => "shifting",
        }
    }
}

impl Stage<Infrastructure> for RolloutStage {
    fn undo(self, _: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        let is_blocked = matches!(self.rollout, Rollout::Advancing { .. }) && !self.obstacles.is_empty();
        let cause = match cause {
            _ if self.is_replaced => return Undo::Stage(self),
            _ if self.rollout == Rollout::Beginning => return Undo::Nothing,
            Cause::Withdrawn(Withdrawal::Superseded) if is_blocked => return Undo::Stage(Self { is_replaced: true, ..self }),
            Cause::Withdrawn(Withdrawal::Superseded) => return Undo::Nothing,
            Cause::Withdrawn(Withdrawal::Requested(reason)) => rollout::Cause::Requested(reason.clone()),
            Cause::Failed(failure) => rollout::Cause::Failed(Report::new(failure).to_string()),
        };
        let placed = if self.former.is_empty() { self.placed } else { self.former };
        match self.rollout.undo(cause, &self.obstacles) {
            Some(rollout) => Undo::Stage(Self { rollout, placed, former: BTreeMap::new(), ..self }),
            None => Undo::Irreversible,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReleaseVersion<'state> {
    pub release: Uuid,
    pub contents: &'state Contents,
    pub images: &'state BTreeMap<ComputeTarget, Digest>,
}

impl<'state> ReleaseVersion<'state> {
    pub(crate) fn read(request: &'state Request<Infrastructure>) -> Option<Self> {
        let contents = request.work_of::<Contents>().filter(|_| request.action != Action::Remove)?;
        Some(Self { release: release_id(request), contents, images: &Running::read(request)?.images })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: BuildInputs, Rollout }

impl Snapshot {
    pub(crate) fn versions(&self, app: &Id<{ Kind::App }>) -> (Split, Versions<Option<ReleaseVersion<'_>>>) {
        let release = Address::from(app).child(Segment::Release);
        let open = self.open(&release).and_then(|request| Some((request.receipt_of::<Contents>()?.split(), ReleaseVersion::read(request))));
        let (split, candidate) = open.unwrap_or((Split::Stable, None));
        (split, Versions { candidate, stable: self.current(&release).and_then(ReleaseVersion::read) })
    }

    pub(crate) fn rollouts(&self) -> impl Iterator<Item = (Id<{ Kind::App }>, &Request<Infrastructure>, &RolloutStage)> {
        self.apps().filter_map(|(app, record)| record.open().and_then(|request| Some((app, request, request.receipt_of::<Contents>()?))))
    }

    pub(crate) fn rolling_apps(&self) -> impl Iterator<Item = Id<{ Kind::App }>> { self.rollouts().map(|(app, ..)| app) }
}

pub(crate) fn release_id(request: &Request<Infrastructure>) -> Uuid { request.release.unwrap_or(request.id) }

pub(crate) fn without_apps(named: &Environment, omit: impl Fn(&Name) -> bool) -> Environment {
    let is_app = |address: &Address| address.root().try_as_app_ref().is_some_and(&omit);
    let mut retained = Environment { apps: None, ..named.clone() };
    retained.place.retain(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_app(address)));
    retained.routes.retain(|route| !matches!(&route.target, Target::Declared(address) if is_app(address)));
    retained.overrides.retain(|stated| !omit(stated.app.name()));
    retained
}

fn sizes(rule: &Place) -> Option<Place> {
    let sized = Place { on: None, replicas: Replicas::default(), ..rule.clone() };
    (sized != Place { workload: rule.workload.clone(), .. }).then_some(sized)
}
