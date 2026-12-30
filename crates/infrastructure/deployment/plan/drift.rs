use core::{fmt, mem::take};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::reference::Kind;
use zirbana::route::Addressed;
use zirbana::{names::Name, project::Document, reference::Address};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::selection::Selection;
use zirbana_provisioning::graph::{Graph, Reason};
use zirbana_state::StateFailure;

use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field, Reading, fields};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::definition::disclosure::disclosed;
use crate::definition::target;
use crate::host::{Host, Run};
use crate::machines::hosts::Reached;
use crate::observation::monitoring;
use crate::plan::{Planner, Review, resources::includes_subject};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod resources;
mod services;
mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Unread {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub backend: Name,
    pub environment: Name,
    #[schemars(with = "String")]
    pub observed_at: jiff::Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<uuid::Uuid>,
    pub differences: Vec<Difference>,
    pub unread: Vec<Unread>,
    #[serde(skip)]
    pub(crate) changing: BTreeSet<Address>,
}

impl Report {
    #[must_use]
    pub fn is_drifted(&self) -> bool { self.differences.iter().flat_map(|difference| &difference.fields).any(Field::is_drifted) }

    pub(crate) fn sort(&mut self) {
        self.differences = Difference::coalesced(take(&mut self.differences)).collect();
        self.unread.sort_by(|left, right| (&left.address, &left.reason).cmp(&(&right.address, &right.reason)));
        self.unread.dedup();
    }

    fn is_changing(&self, address: &Address) -> bool { self.changing.iter().any(|claim| claim.contains(address)) }

    fn withhold(&mut self) {
        let (differences, unread) = (take(&mut self.differences), take(&mut self.unread));
        let open = self.changing.iter().map(|address| Unread { address: Some(address.clone()), reason: "it was being changed during the review".to_owned() }).collect_vec();
        self.differences = differences.into_iter().filter(|difference| !self.is_changing(&difference.address)).collect();
        self.unread = unread.into_iter().filter(|unread| !unread.address.as_ref().is_some_and(|address| self.is_changing(address))).chain(open).collect();
        self.sort();
    }

    pub(crate) fn declarations(&mut self, graph: &Graph<Infrastructure>, state: &Snapshot) {
        let changes = graph.iter().filter(|change| !matches!(change.address.kind(), Kind::Artifacts | Kind::Release)).filter_map(|change| {
            let recorded = state.record(&change.address).and_then(|record| record.current.as_ref());
            let fields: Vec<Field> = match &change.reason {
                Reason::Declared(_) => {
                    let declared = disclosed(change.work.clone()).settings();
                    let prior = recorded.map(|request| disclosed(request.work.clone()).settings());
                    fields("settings", [Some(&declared), prior.as_ref(), prior.as_ref()]).into_iter().map(|field| Field { observed: Reading::Unknown, ..field }).collect()
                }
                Reason::Undeclared if change.recorded => Field::compared("resource", [Reading::Absent, Reading::from(Value::Bool(true)), Reading::Unknown]).into_iter().collect(),
                Reason::Missing if recorded.is_none() && change.recorded => Field::compared("resource", [Reading::from(Value::Bool(true)), Reading::Absent, Reading::Unknown]).into_iter().collect(),
                _ => Vec::new(),
            };
            Difference::of(change.address.clone(), None, fields)
        });
        self.differences.extend(changes);
        self.withhold();
    }
}

pub(crate) struct Subjects<'plan> {
    planner: &'plan Planner<'plan>,
    placement: Option<&'plan Placement>,
    reached: &'plan Selection,
    routes: &'plan [Addressed],
}

impl<'plan> Subjects<'plan> {
    pub(crate) fn new(planner: &'plan Planner<'plan>, intent: &'plan Intent, (placement, selected): (Option<&'plan Placement>, &'plan Selection)) -> Self {
        let reached = placement.map_or(selected, |placed| &placed.selection);
        let routes = placement.map_or(intent.routes.as_slice(), |placed| placed.routes.as_slice());
        Self { planner, placement, reached, routes }
    }

    fn includes(&self, address: &Address) -> bool { self.planner.is_whole() || includes_subject(self.reached, self.placement.is_some(), (self.planner.named, self.routes), &address.clone().into()) }

    pub(crate) async fn read(&self, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Vec<Result<Option<Difference>, DeploymentError>> {
        resources::read(self.planner, (self.placement, self.routes), machines, state, |address| self.includes(address)).await
    }

    pub(crate) async fn report(&self, inventory: &crate::plan::inventory::Inventory, state: Option<&Snapshot>, compared: Vec<Result<Option<Difference>, DeploymentError>>) -> Report {
        let (differences, failed): (Vec<_>, Vec<_>) = compared.into_iter().partition_result();
        let observed = || inventory.observations.iter().filter(|(address, _)| self.includes(address));
        let observations = observed().flat_map(|(address, observation)| observation.differences(address, state.is_some_and(|state| state.work(address).is_some())));
        let silent = observed().filter_map(|(address, observation)| match &observation.state {
            ObservedState::Unread(reason) => Some(Unread { address: Some(address.clone()), reason: reason.clone() }),
            ObservedState::Absent | ObservedState::Current | ObservedState::Differs(_) => None,
        });
        let unresolved = inventory.unresolved().map(|unresolved| Unread { address: unresolved.address, reason: unresolved.reason });
        let operator = &self.planner.operator;
        let later = OptionFuture::from(matches!(self.planner.review, Review::Drift).then(|| operator.state())).await;
        let changing = state.zip(later.as_ref()).map_or_default(|(earlier, later)| earlier.changing(later.as_ref().unwrap_or(earlier)));
        let mut report = Report {
            backend: operator.document.backend.clone(),
            environment: self.planner.named.id.name().clone(),
            observed_at: jiff::Timestamp::now(),
            release: state.and_then(|state| state.releases.whole()).map(|release| release.revision.id),
            differences: differences.into_iter().flatten().chain(observations).collect(),
            unread: inventory.unscheduled.iter().chain(&failed).chain(later.as_ref().and_then(|later| later.as_ref().err())).map(accounts::failure).chain(silent).chain(unresolved).collect(),
            changing,
        };
        report.withhold();
        report
    }
}

impl ResourceObservation {
    fn differences(&self, address: &Address, is_recorded: bool) -> impl Iterator<Item = Difference> {
        let present = |is_present: bool| is_present.then_some(Value::Bool(true)).into();
        let absence = matches!(self.state, ObservedState::Absent).then(|| Field::compared("resource", [present(true), present(is_recorded), Reading::Absent])).flatten();
        let fields = self.fields.iter().map(|(subject, fields)| (subject.clone(), fields.clone()));
        fields.chain([(None, Vec::from_iter(absence))]).filter_map(|(subject, fields)| Difference::of(address.clone(), subject, fields))
    }
}

impl fmt::Display for Report {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Resource differences in {}/{} at {}", self.backend, self.environment, self.observed_at)?;
        self.release.iter().try_for_each(|release| writeln!(out, "Last whole release {release}"))?;
        self.differences.iter().try_for_each(|Difference { address, subject, fields }| {
            write!(out, "{address}")?;
            subject.iter().try_for_each(|subject| write!(out, " ({subject})"))?;
            writeln!(out)?;
            fields.iter().try_for_each(|field| writeln!(out, "  {field}"))
        })?;
        self.unread.iter().try_for_each(|Unread { address, reason }| {
            address.as_ref().map_or(Ok(()), |address| write!(out, "{address} "))?;
            writeln!(out, "unread: {reason}")
        })?;
        (self.differences.is_empty() && self.unread.is_empty()).then(|| writeln!(out, "No differences observed")).transpose().map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Report, DeploymentError> { crate::plan::drift(run, document, environment, host).await }

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let observing = monitoring::enabled(named).then(async || {
        let report = Box::pin(observe(run, document, environment, host)).await?;
        let is_silent = report.unread.iter().any(|unread| !unread.address.as_ref().is_some_and(|address| report.changing.contains(address)));
        let changing = report.changing.first().filter(|_| !is_silent).map(ToString::to_string);
        let is_reviewed = monitoring::drift(run, document, environment, host, report).await?;
        match changing {
            _ if is_reviewed => Ok(()),
            Some(address) => Err(StateFailure::Changed { partition: environment.to_string(), address }.into()),
            None => Err(DeploymentError::Unresolved("resources the drift review could not read")),
        }
    });
    OptionFuture::from(observing).await.unwrap_or(Ok(()))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::{Inventory, Object, inventory};
