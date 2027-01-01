use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_accounts::ProviderError;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{Graph, Reason};

use crate::changes::observation::{Field, Reading, fields};
use crate::definition::disclosure::disclosed;
use crate::errors::failure::report;
use crate::operator::Operator;
use crate::plan::inventory::{Finding, Findings};
use crate::plan::{Draft, Extent, Purpose, Review};
use crate::state::Snapshot;
use crate::state::work::{Infrastructure, settings};
use crate::{Cause, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod routes;
mod servers;
mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Unread {
    pub address: Option<Address> = None,
    pub reason: String,
}

impl From<&Cause> for Unread {
    fn from(cause: &Cause) -> Self { Self { address: cause.part(), reason: cause.reason().to_string() } }
}

impl From<&ProviderError> for Unread {
    fn from(error: &ProviderError) -> Self { Self { reason: std::error::Report::new(error).to_string(), .. } }
}

#[report(Clone, PartialEq, Eq)]
pub struct Report {
    pub backend: Name,
    pub environment: Name,
    #[schemars(with = "String")]
    pub observed_at: jiff::Timestamp,
    pub release: Option<uuid::Uuid> = None,
    pub differences: BTreeMap<Address, Vec<Field>>,
    pub unread: BTreeSet<Unread>,
    #[serde(skip)]
    pub(crate) changing: BTreeSet<Address>,
}

impl Report {
    pub fn is_drifted(&self) -> bool { self.differences.values().flatten().any(Field::is_drifted) }

    pub(crate) fn subjects(&self) -> impl Iterator<Item = (&Address, Option<&str>, &[Field])> {
        self.differences.iter().flat_map(|(address, fields)| {
            let subjects = fields.chunk_by(|left, right| left.subject == right.subject);
            subjects.filter_map(move |fields| Some((address, fields.first()?.subject.as_deref(), fields)))
        })
    }

    pub(crate) fn into_failures(self) -> Option<DeploymentError> { (!self.unread.is_empty()).then_some(DeploymentError::unresolved("drift observations")) }

    pub(super) fn declaring(self, graph: &Graph<Infrastructure>, state: &Snapshot) -> Self {
        let changes = graph.iter().filter(|change| !matches!(change.address.kind(), Kind::Artifacts | Kind::Release)).map(|change| {
            let recorded = state.current(&change.address);
            let fields: Vec<Field> = match &change.reason {
                Reason::Declared(_) => {
                    let declared = settings(&disclosed(change.work.clone()));
                    let prior = recorded.map(|request| settings(&disclosed(request.work.clone())));
                    fields("settings", [Reading::known(Some(declared)), Reading::known(prior), Reading::Unknown])
                }
                Reason::Undeclared if change.recorded => Field::compared("resource", [Reading::Absent, Reading::from(Value::Bool(true)), Reading::Unknown]).into_iter().collect(),
                Reason::Missing if recorded.is_none() && change.recorded => Field::compared("resource", [Reading::from(Value::Bool(true)), Reading::Absent, Reading::Unknown]).into_iter().collect(),
                _ => Vec::new(),
            };
            (change.address.clone(), fields)
        });
        Self { differences: grouped(self.differences.into_iter().chain(changes)), ..self }
    }

    pub(super) fn withheld(self) -> Self {
        let Self { differences, unread, changing, .. } = self;
        let is_settled = |address: &Address| !changing.iter().any(|claim| claim.contains(address));
        let differences = differences.into_iter().filter(|(address, fields)| is_settled(address) && !fields.is_empty()).map(|(address, mut fields)| {
            fields.sort_by(|left, right| (&left.subject, &left.name).cmp(&(&right.subject, &right.name)));
            fields.dedup();
            (address, fields)
        });
        let differences = differences.collect();
        let unread = unread.into_iter().filter(|unread| unread.address.as_ref().is_none_or(is_settled));
        let open = changing.iter().map(|address| Unread { address: Some(address.clone()), reason: "it was being changed during the review".to_owned() });
        let unread = unread.chain(open).collect();
        Self { differences, unread, changing, ..self }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Resource differences in {}/{} at {}", self.backend, self.environment, self.observed_at)?;
        self.release.iter().try_for_each(|release| writeln!(out, "Last whole release {release}"))?;
        self.subjects().try_for_each(|(address, subject, fields)| {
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

impl Operator<'_> {
    pub async fn drift(&self) -> Result<Report, DeploymentError> {
        let intended = self.declared().await?;
        let proposal = self.plan(&intended, Review { extent: Extent::Apps(Purpose::Drift), .. }).await?;
        proposal.plan.drift.ok_or_else(|| DeploymentError::unplanned(self.name()))
    }

    pub(crate) async fn follow_drift(&self) -> Result<(), DeploymentError> {
        if !self.environment.is_monitored() {
            return Ok(());
        }
        let report = Box::pin(self.drift()).await?;
        let is_silent = report.unread.iter().any(|unread| !unread.address.as_ref().is_some_and(|address| report.changing.contains(address)));
        let changing = report.changing.first().filter(|_| !is_silent).map(ToString::to_string);
        let is_reviewed = self.review_drift(report.observed_at, report.subjects(), report.unread.iter().map(|unread| unread.address.as_ref())).await?;
        match changing {
            _ if is_reviewed => Ok(()),
            Some(address) => Err(DeploymentError::changed(self.name(), address)),
            None => Err(DeploymentError::unresolved("resources the drift review could not read")),
        }
    }
}

impl Draft<'_> {
    pub(super) async fn compare(&self, state: &Snapshot) -> Findings {
        let compared: [Findings; 3] = tokio::join!(Box::pin(self.compare_routes(state)), Box::pin(self.compare_logins(state)), self.compare_volumes(state)).into();
        compared.into_iter().collect()
    }

    pub(super) async fn report(&self, compared: &Findings) -> Report {
        let state = self.state.as_ref();
        let observed = || self.inventory.observations.iter().filter(|(address, _)| self.covers(address));
        let observations = observed().map(|(address, observation)| {
            let recorded = state.and_then(|state| state.work(address)).map(|_| Value::Bool(true));
            let absence = matches!(observation.state, ObservedState::Absent).then(|| Field::compared("resource", [Reading::from(Value::Bool(true)), recorded.into(), Reading::Absent]));
            (address.clone(), observation.fields.iter().cloned().chain(absence.flatten()).collect::<Vec<_>>())
        });
        let silent = observed().filter_map(|(address, observation)| match &observation.state {
            ObservedState::Unread(reason) => Some(Unread { address: Some(address.clone()), reason: reason.clone() }),
            ObservedState::Absent | ObservedState::Current | ObservedState::Differs(_) => None,
        });
        let later = OptionFuture::from(self.review.is_drift().then(|| self.operator.state())).await;
        let changing = state.zip(later.as_ref()).map_or_default(|(earlier, later)| earlier.changing(later.as_ref().unwrap_or(earlier)));
        let differing = compared.0.iter().filter_map(Finding::try_as_difference_ref).map(|(address, fields)| (address.clone(), fields.clone()));
        let failed = compared.0.iter().filter_map(Finding::try_as_failure_ref).chain(later.as_ref().and_then(|later| later.as_ref().err())).flat_map(DeploymentError::causes);
        Report {
            backend: self.document.backend.clone(),
            environment: self.name().clone(),
            observed_at: jiff::Timestamp::now(),
            release: state.and_then(|state| state.releases.whole()).map(|release| release.revision.id),
            differences: grouped(differing.chain(observations)),
            unread: self.inventory.unresolved().map(|cause| Unread::from(&cause)).chain(failed.map(Unread::from)).chain(silent).collect(),
            changing,
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::Inventory;
