use core::{fmt, mem::take};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::{names::Name, project::Document, reference::Address};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::selection::Selection;

use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field, Reading, fields};
use crate::definition::disclosure::Disclose;
use crate::host::{Host, Run};

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod resources;
mod services;
mod workloads;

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
}

impl Report {
    pub(crate) fn new(backend: Name, environment: Name) -> Self { Self { backend, environment, observed_at: jiff::Timestamp::now(), release: None, differences: Vec::new(), unread: Vec::new() } }

    #[must_use]
    pub fn is_drifted(&self) -> bool { self.differences.iter().flat_map(|difference| &difference.fields).any(Field::is_drifted) }

    pub(crate) fn sort(&mut self) {
        self.differences = Difference::coalesced(take(&mut self.differences)).collect();
        self.unread.sort_by(|left, right| (&left.address, &left.reason).cmp(&(&right.address, &right.reason)));
        self.unread.dedup();
    }

    pub(crate) async fn read(
        &mut self,
        planner: &crate::plan::Planner<'_>,
        intent: &Intent,
        (placement, selected): (Option<&Placement>, &Selection),
        inventory: &crate::plan::inventory::Inventory,
        machines: &std::collections::BTreeMap<Name, crate::plan::inventory::Reached>,
        state: Option<&crate::state::Snapshot>,
    ) {
        self.release = state.and_then(crate::state::Snapshot::whole_release).map(|release| release.revision.id);
        self.unread.extend(inventory.unscheduled.iter().map(accounts::failure));
        self.unread.extend(inventory.unresolved().map(|(address, reason)| Unread { address, reason }));
        let reached = placement.map_or(selected, |placed| &placed.selection);
        let read = futures::future::OptionFuture::from(state.map(|snapshot| resources::read(planner, intent, (placement, reached), inventory, machines, snapshot)));
        self.extend(read.await.into_iter().flatten());
        self.sort();
    }

    pub(crate) fn extend(&mut self, evidence: impl IntoIterator<Item = Result<Option<Difference>, DeploymentError>>) {
        evidence.into_iter().for_each(|result| match result {
            Ok(difference) => self.differences.extend(difference),
            Err(error) => self.unread.push(accounts::failure(&error)),
        });
    }

    pub(crate) fn declarations(&mut self, graph: &zirbana_provisioning::graph::Graph<Address, Value>, state: &crate::state::Snapshot) {
        use zirbana_provisioning::graph::Reason;

        let changes = graph.iter().filter(|change| !matches!(change.address.kind(), zirbana::reference::Kind::Artifacts | zirbana::reference::Kind::Release)).filter_map(|change| {
            let recorded = state.record(&change.address).and_then(|record| record.current.as_ref());
            let fields: Vec<Field> = match &change.reason {
                Reason::Declared(_) => {
                    let declared = change.work.clone().disclosed();
                    let prior = recorded.map(|request| request.work.clone().disclosed());
                    fields("settings", [Some(&declared), prior.as_ref(), prior.as_ref()]).into_iter().map(|field| Field { observed: Reading::Unknown, ..field }).collect()
                }
                Reason::Undeclared if change.recorded => Field::compared("resource", [Reading::Absent, Reading::from(Value::Bool(true)), Reading::Unknown]).into_iter().collect(),
                Reason::Missing if recorded.is_none() && change.recorded => Field::compared("resource", [Reading::from(Value::Bool(true)), Reading::Absent, Reading::Unknown]).into_iter().collect(),
                _ => Vec::new(),
            };
            Difference::of(change.address.clone(), None, fields)
        });
        self.differences.extend(changes);
        self.sort();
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

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<bool, DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let observing = crate::observation::monitoring::enabled(named).then(async || {
        let report = Box::pin(observe(run, document, environment, host)).await?;
        crate::observation::monitoring::drift(run, document, environment, host, report).await
    });
    futures::future::OptionFuture::from(observing).await.transpose().map(|healthy| healthy.unwrap_or(true))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::{Inventory, Object, inventory};
