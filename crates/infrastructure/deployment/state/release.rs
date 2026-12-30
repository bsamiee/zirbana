use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::Name;
use zirbana::overrides::Override;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedAddress, RecordedName, ResourceOptions, Segment};
use zirbana::registry::ImageRepository;
use zirbana::resource::connection::Property;
use zirbana::route::{Addressed, Route, Target};
use zirbana_build::Sources;
use zirbana_docker::DockerError;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::procedure::{Cause, Undo, Withdrawal};
use zirbana_provisioning::record::{Record, Request};
use zirbana_rollouts::copies::{Split, Versions, Weight};
use zirbana_rollouts::rollout::{Rollback, Rollout, Strategy};
use zirbana_state::exchange::Receipt;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::image::Builds;
use crate::definition::values::Values;
use crate::state::replicas::Placed;
use crate::state::work::workloads::Generation;
use crate::state::work::{Infrastructure, Resource, Rewrite, Settled, Staged};
use crate::state::{Snapshot, sealed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<RecordedName>,
    pub owner: Address,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Contents {
    pub app: App,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<Box<ImageRepository>>,
    pub place: Vec<Place>,
    pub overrides: Vec<Override>,
    pub routes: Vec<Route>,
    pub schemas: Vec<Schema>,
    pub identity: Fingerprint,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub credentials: BTreeSet<Generation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<RecordedAddress, Receipt>,
}

impl Contents {
    pub(crate) fn new(
        app: &App,
        named: &Environment,
        placement: &Placement,
        schemas: &[Schema],
        builds: &Builds<'_>,
        (values, imports): (Values<'_>, BTreeMap<RecordedAddress, Receipt>),
        (state, key): (&Snapshot, &SecretString),
    ) -> Result<Self, DeploymentError> {
        let credentials = state.app_generations(values, app, &placement.resources.instances);
        let id = Address::from(&app.id);
        let schemas = schemas.iter().filter(|schema| id.contains(&schema.owner)).cloned().collect::<Vec<_>>();
        let is_own = |target: &Address| id.contains(target);
        let place = named.place.iter().filter(|rule| matches!(&rule.workload, Workload::Declared(address) if is_own(address))).filter_map(sizes).collect::<Vec<_>>();
        let overrides = named.overrides.iter().filter(|stated| stated.app == app.id).cloned().collect::<Vec<_>>();
        let (routed, _) = named.addressed_routes(&values.document.apps);
        let routes = routed.into_iter().map(|(_, routed)| routed.route).filter(|route| matches!(&route.target, Target::Declared(address) if is_own(address)));
        let routes = routes.map(|route| Route { options: ResourceOptions::default(), ..route }).collect::<Vec<_>>();
        let environments = app.processes().map(|process| Ok((process.0, values.process(app, process).specification(key)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
        let [arguments, _] = values.build(app);
        let (built, arguments, app) = (builds.identities(app.id.name())?, arguments.specification(key)?, app.stated());
        let (program, stated) = (app.without_documents(), overrides.iter().filter_map(Override::without_rollout).collect::<Vec<_>>());
        let identities = built.into_iter().map(|built| sealed(key, &(&program, &place, &stated, &routes, &schemas, &environments, &arguments, built))).collect::<Result<Vec<_>, _>>()?;
        let recorded = state.record(&id.child(Segment::Release)).into_iter().flat_map(|record| record.open().into_iter().chain(&record.current)).filter(|request| request.action != Action::Remove);
        let repository = values.document.registry(named).filter(|_| !matches!(app.source, Source::Image(_))).cloned().map(Box::new);
        let is_repeated = |contents: &&Self| (&contents.repository, &contents.credentials, &contents.imports) == (&repository, &credentials, &imports) && identities.contains(&contents.identity);
        let repeated = recorded.filter_map(|request| Self::work(&request.work)).find(is_repeated).cloned();
        let identity = identities.first().copied().ok_or_else(|| DockerError::Missing { subject: id.to_string() })?;
        Ok(repeated.unwrap_or(Self { app, repository, place, overrides, routes, schemas, identity, credentials, imports }))
    }

    pub(crate) fn supplied(&self, credentials: BTreeSet<Generation>, imports: BTreeMap<RecordedAddress, Receipt>) -> Self { Self { credentials, imports, ..self.clone() } }

    pub(crate) fn schema(&self, database: &Address) -> Option<&str> { self.schemas.iter().find(|schema| schema.owner == *database).map(|schema| schema.digest.as_str()) }

    pub(crate) fn addressed(&self, environment: &Environment) -> impl Iterator<Item = Addressed> {
        self.routes.iter().filter_map(move |route| Some(Addressed { hostname: environment.hostname(route).ok()??, zone: environment.route_zone(route)?.clone(), route: route.clone() }))
    }

    pub(crate) fn strategy(&self) -> Option<&Strategy<Duration>> { self.overrides.iter().find_map(|stated| stated.rollout.as_ref()) }

    pub(crate) fn registry_images<'images>(&self, digests: impl IntoIterator<Item = &'images Digest>) -> impl Iterator<Item = Reference> {
        match &self.app.source {
            Source::Image(image) => Either::Left(core::iter::once(image.reference.reference.clone())),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) =>
                Either::Right(digests.into_iter().filter_map(|digest| self.repository.as_deref().map(|repository| repository.as_ref().clone_with_digest(digest.to_string())))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Replica {
    pub owner: Address,
    pub target: Option<ComputeTarget>,
    pub number: Option<NonZero<usize>>,
}

impl Replica {
    #[must_use]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildInputs {
    pub capture: Digest,
    #[serde(default, skip_serializing_if = "Sources::is_empty")]
    pub sources: Sources,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Running {
    pub images: BTreeMap<ComputeTarget, Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<BuildInputs>,
    pub last_runs: BTreeMap<Address, String>,
}

impl Running {
    pub(crate) fn read(request: &Request<Infrastructure>) -> Option<&Self> { request.settled()?.outputs_of::<Contents>() }

    pub(crate) fn image(&self, machine: &Name) -> Option<&Digest> {
        self.images.iter().find(|(target, _)| target.try_as_machine_ref().is_some_and(|on| on.name() == machine)).map(|(_, digest)| digest)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Release {
    pub contents: Contents,
    pub running: Running,
}

impl Release {
    pub(crate) fn read(request: &Request<Infrastructure>) -> Option<Self> { Some(Self { contents: Contents::work(&request.work)?.clone(), running: Running::read(request)?.clone() }) }

    pub(crate) fn published(&self) -> impl Iterator<Item = Reference> { self.contents.registry_images(self.running.images.values()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
    pub(crate) fn release(&self) -> Option<Release> {
        let ReleaseVersion { contents, images, inputs, .. } = ReleaseVersion::read(&self.request)?;
        Some(Release { contents: contents.clone(), running: Running { images: images.clone(), inputs: inputs.cloned(), ..Running::default() } })
    }

    pub(crate) fn copies(&self) -> BTreeMap<ComputeTarget, usize> {
        let placed = self.placed.values().flatten().map(|(target, copies)| (target.clone(), *copies));
        placed.into_grouping_map().sum().into_iter().collect()
    }
}

// --- [ROLLOUTS]

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RolloutStage {
    pub rollout: Option<Rollout>,
    pub strategy: Strategy<Duration>,
    pub images: BTreeMap<ComputeTarget, Digest>,
    pub inputs: Option<BuildInputs>,
    pub parts: BTreeMap<Address, Request<Infrastructure>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub placed: BTreeMap<Address, Placed> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub former: BTreeMap<Address, Placed> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub is_replaced: bool = false,
}

impl RolloutStage {
    pub(crate) fn split(&self) -> Split { if self.is_replaced { Split::Both(Weight::WHOLE) } else { self.rollout.as_ref().map_or(Split::Stable, Rollout::split) } }

    pub(crate) fn renewed(self, next: Self) -> Self {
        let images = self.images.into_iter().chain(next.images).collect();
        let former = if self.former.is_empty() { next.former } else { self.former };
        Self { images, inputs: self.inputs.or(next.inputs), parts: next.parts, placed: next.placed, former, ..self }
    }

    pub(crate) fn with_rollback(self, rollback: Rollback) -> Self { Self { rollout: self.rollout.map(|rollout| rollout.with_rollback(rollback)), ..self } }

    pub(crate) fn undo(self, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        let is_superseded = matches!(cause, Cause::Withdrawn(Withdrawal::Superseded));
        match self.rollout {
            _ if self.is_replaced => Undo::Stage(self),
            None => Undo::Nothing,
            Some(rollout) if is_superseded && matches!(rollout.rollback(), Some(Rollback::Blocked(_))) => Undo::Stage(Self { rollout: Some(rollout), is_replaced: true, ..self }),
            Some(rollout) => match rollout.undo_step(cause) {
                Undo::Stage(rollout) => {
                    let placed = if self.former.is_empty() { self.placed } else { self.former };
                    Undo::Stage(Self { rollout: Some(rollout), placed, former: BTreeMap::new(), ..self })
                }
                Undo::Nothing => Undo::Nothing,
                Undo::Irreversible => Undo::Irreversible,
            },
        }
    }
}

impl Staged for RolloutStage {
    fn stage(&self) -> &'static str {
        match &self.rollout {
            _ if self.is_replaced => "replaced",
            None => "beginning",
            Some(Rollout::Shift(_)) => "shifting",
            Some(Rollout::Analysis(_)) => "comparing",
        }
    }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReleaseVersion<'state> {
    pub release: Uuid,
    pub contents: &'state Contents,
    pub images: &'state BTreeMap<ComputeTarget, Digest>,
    pub inputs: Option<&'state BuildInputs>,
}

impl<'state> ReleaseVersion<'state> {
    pub(crate) fn read(request: &'state Request<Infrastructure>) -> Option<Self> {
        let (images, inputs) = match request.settled() {
            Some(outputs) => outputs.outputs_of::<Contents>().map(|running| (&running.images, &running.inputs)),
            None => Contents::receipt(request.receipt.as_ref()?).map(|stage| (&stage.images, &stage.inputs)),
        }?;
        let contents = Contents::work(&request.work).filter(|_| request.action != Action::Remove)?;
        Some(Self { release: request.release.unwrap_or(request.id), contents, images, inputs: inputs.as_ref() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn versions(&self, app: &Id<{ Kind::App }>) -> (Split, Versions<Option<ReleaseVersion<'_>>>) {
        let record = self.record(&Address::from(app).child(Segment::Release));
        let stable = record.and_then(|record| ReleaseVersion::read(record.current.as_ref()?));
        let open = record.and_then(Record::open).and_then(|request| Some((Contents::receipt(request.receipt.as_ref()?)?.split(), ReleaseVersion::read(request))));
        open.map_or((Split::Stable, Versions { candidate: None, stable }), |(split, candidate)| (split, Versions { candidate, stable }))
    }

    pub(crate) fn rollouts(&self) -> impl Iterator<Item = (Id<{ Kind::App }>, &Request<Infrastructure>, &RolloutStage)> {
        self.apps().filter_map(|(app, record)| {
            let request = record.open()?;
            Some((app, request, Contents::receipt(request.receipt.as_ref()?)?))
        })
    }

    pub(crate) fn rolling_apps(&self) -> impl Iterator<Item = Id<{ Kind::App }>> { self.rollouts().map(|(app, ..)| app) }
}

fn sizes(rule: &Place) -> Option<Place> {
    let sized = Place { on: None, replicas: Replicas::default(), ..rule.clone() };
    (sized != Place { workload: rule.workload.clone(), .. }).then_some(sized)
}

pub(crate) fn without_apps(named: &Environment, omit: impl Fn(&Name) -> bool) -> Environment {
    let is_app = |address: &Address| address.root().try_as_app_ref().is_some_and(&omit);
    let mut retained = Environment { apps: None, ..named.clone() };
    retained.place.retain(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_app(address)));
    retained.routes.retain(|route| !matches!(&route.target, Target::Declared(address) if is_app(address)));
    retained.overrides.retain(|stated| !omit(stated.app.name()));
    retained
}
