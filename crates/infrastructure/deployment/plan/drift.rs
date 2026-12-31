use core::fmt;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::chain;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::errors::Subject;
use zirbana::reference::Kind;
use zirbana::{names::Name, reference::Address};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{Graph, Reason};
use zirbana_state::StateFailure;

use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field, Reading, fields};
use crate::changes::observation::ResourceObservation;
use crate::definition::disclosure::disclosed;
use crate::observation::monitoring;
use crate::operator::Operator;
use crate::plan::inventory::Unresolved;
use crate::plan::{Draft, Purpose, Review};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod routes;
mod servers;
mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

type Evidence = Result<Option<Difference>, DeploymentError>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Unread {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    pub reason: String,
}

impl From<Unresolved> for Unread {
    fn from(unresolved: Unresolved) -> Self { Self { address: unresolved.address().cloned(), reason: unresolved.reason } }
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
    pub unread: BTreeSet<Unread>,
    #[serde(skip)]
    pub(crate) changing: BTreeSet<Address>,
}

impl Report {
    pub fn is_drifted(&self) -> bool { self.differences.iter().flat_map(|difference| &difference.fields).any(Field::is_drifted) }

    fn withheld(self) -> Self {
        let Self { differences, unread, changing, .. } = self;
        let is_settled = |address: &Address| !changing.iter().any(|claim| claim.contains(address));
        let differences = differences.into_iter().filter(|difference| is_settled(&difference.address)).collect();
        let unread = unread.into_iter().filter(|unread| unread.address.as_ref().is_none_or(is_settled));
        let open = changing.iter().map(|address| Unread { address: Some(address.clone()), reason: "it was being changed during the review".to_owned() });
        let unread = unread.chain(open).collect();
        Self { differences: Difference::coalesced(differences).collect(), unread, changing, ..self }
    }

    pub(super) fn declaring(self, graph: &Graph<Infrastructure>, state: &Snapshot) -> Self {
        let changes = graph.iter().filter(|change| !matches!(change.address.kind(), Kind::Artifacts | Kind::Release)).filter_map(|change| {
            let recorded = state.record(&change.address).and_then(|record| record.current.as_ref());
            let fields: Vec<Field> = match &change.reason {
                Reason::Declared(_) => {
                    let declared = disclosed(change.work.clone()).settings();
                    let prior = recorded.map(|request| disclosed(request.work.clone()).settings());
                    fields("settings", [Reading::known(Some(declared)), Reading::known(prior), Reading::Unknown])
                }
                Reason::Undeclared if change.recorded => Field::compared("resource", [Reading::Absent, Reading::from(Value::Bool(true)), Reading::Unknown]).into_iter().collect(),
                Reason::Missing if recorded.is_none() && change.recorded => Field::compared("resource", [Reading::from(Value::Bool(true)), Reading::Absent, Reading::Unknown]).into_iter().collect(),
                _ => Vec::new(),
            };
            Difference::of(change.address.clone(), None, fields)
        });
        Self { differences: self.differences.into_iter().chain(changes).collect(), ..self }.withheld()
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

impl ResourceObservation {
    fn differences(&self, address: &Address, is_recorded: bool) -> impl Iterator<Item = Difference> {
        let present = |is_present: bool| is_present.then_some(Value::Bool(true)).into();
        let absence = matches!(self.state, ObservedState::Absent).then(|| Field::compared("resource", [present(true), present(is_recorded), Reading::Absent])).flatten();
        let fields = self.fields.iter().map(|(subject, fields)| (subject.clone(), fields.clone()));
        fields.chain([(None, Vec::from_iter(absence))]).filter_map(|(subject, fields)| Difference::of(address.clone(), subject, fields))
    }
}

impl Draft<'_> {
    pub(super) async fn compare(&self, state: &Snapshot) -> Vec<Evidence> {
        let (routes, logins, volumes) = tokio::join!(Box::pin(self.compare_routes(state)), Box::pin(self.compare_logins(state)), self.compare_volumes(state));
        chain!(routes, logins, volumes).collect()
    }

    pub(super) async fn report(&self) -> Report {
        let state = self.state.as_ref();
        let observed = || self.inventory.observations.iter().filter(|(address, _)| self.covers(&Subject::Declared((*address).clone())));
        let observations = observed().flat_map(|(address, observation)| observation.differences(address, state.is_some_and(|state| state.work(address).is_some())));
        let silent = observed().filter_map(|(address, observation)| match &observation.state {
            ObservedState::Unread(reason) => Some(Unread { address: Some(address.clone()), reason: reason.clone() }),
            ObservedState::Absent | ObservedState::Current | ObservedState::Differs(_) => None,
        });
        let later = OptionFuture::from(self.review.is_drift().then(|| self.operator.state())).await;
        let changing = state.zip(later.as_ref()).map_or_default(|(earlier, later)| earlier.changing(later.as_ref().unwrap_or(earlier)));
        let failed = self.differences.iter().filter_map(|compared| compared.as_ref().err());
        let failed = failed.chain(later.as_ref().and_then(|later| later.as_ref().err()));
        Report {
            backend: self.document.backend.clone(),
            environment: self.name().clone(),
            observed_at: jiff::Timestamp::now(),
            release: state.and_then(|state| state.releases.whole()).map(|release| release.revision.id),
            differences: self.differences.iter().flatten().flatten().cloned().chain(observations).collect(),
            unread: self.inventory.unresolved().chain(failed.flat_map(Unresolved::of)).map(Unread::from).chain(silent).collect(),
            changing,
        }
        .withheld()
    }
}

impl Operator<'_> {
    pub async fn drift(&self) -> Result<Report, DeploymentError> {
        let intended = self.intended().await?;
        let proposal = self.plan(&intended, Review { purpose: Purpose::Drift, ..Review::default() }).await?;
        proposal.plan.drift.ok_or_else(|| DeploymentError::Unplanned { name: self.name().clone() })
    }

    pub(crate) async fn follow_drift(&self) -> Result<(), DeploymentError> {
        if !monitoring::enabled(self.environment) {
            return Ok(());
        }
        let report = Box::pin(self.drift()).await?;
        let is_silent = report.unread.iter().any(|unread| !unread.address.as_ref().is_some_and(|address| report.changing.contains(address)));
        let changing = report.changing.first().filter(|_| !is_silent).map(ToString::to_string);
        let is_reviewed = self.review_drift(report).await?;
        match changing {
            _ if is_reviewed => Ok(()),
            Some(address) => Err(StateFailure::Changed { partition: self.name().to_string(), address }.into()),
            None => Err(DeploymentError::Unresolved("resources the drift review could not read")),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::{Inventory, Object};
