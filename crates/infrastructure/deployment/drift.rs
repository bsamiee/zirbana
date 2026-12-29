use core::{fmt, mem::take};
use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::{errors::grouped, names::Name, project::Document, reference::Address};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::selection::Selection;

use crate::DeploymentError;
use crate::disclosure::Disclose;
use crate::host::{Host, Run};

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod resources;
mod services;
mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", content = "value", rename_all = "camelCase")]
pub enum Reading {
    Unknown,
    Absent,
    Value(Value),
}

impl Reading {
    pub(crate) fn differs(&self, other: &Self) -> bool { *self != Self::Unknown && *other != Self::Unknown && self != other }
}

impl From<Value> for Reading {
    fn from(value: Value) -> Self { Self::Value(value.disclosed()) }
}

impl From<Option<Value>> for Reading {
    fn from(value: Option<Value>) -> Self { value.map_or(Self::Absent, Self::from) }
}

impl fmt::Display for Reading {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => out.write_str("unknown"),
            Self::Absent => out.write_str("absent"),
            Self::Value(value) => write!(out, "{value}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    #[serde(rename = "field")]
    pub name: String,
    pub declared: Reading,
    pub recorded: Reading,
    pub observed: Reading,
}

impl Field {
    pub(crate) fn compared(field: impl Into<String>, [declared, recorded, observed]: [Reading; 3]) -> Option<Self> {
        (declared.differs(&recorded) || recorded.differs(&observed) || declared.differs(&observed)).then(|| Self { name: field.into(), declared, recorded, observed })
    }

    #[must_use]
    pub fn is_drifted(&self) -> bool { self.recorded.differs(&self.observed) }
}

impl fmt::Display for Field {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, declared, recorded, observed } = self;
        write!(out, "{name}: recorded {recorded}, observed {observed}, declared {declared}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Difference {
    pub address: Address,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub fields: Vec<Field>,
}

impl Difference {
    pub(crate) fn of(address: Address, subject: Option<String>, fields: impl IntoIterator<Item = Field>) -> Option<Self> {
        let fields = fields.into_iter().collect::<Vec<_>>();
        (!fields.is_empty()).then_some(Self { address, subject, fields })
    }

    pub(crate) fn coalesced(readings: Vec<Self>) -> impl Iterator<Item = Self> {
        let readings = readings.into_iter().map(|Self { address, subject, fields }| ((address, subject), fields));
        grouped::<_, _, Vec<_>>(readings).into_iter().map(|((address, subject), mut fields)| {
            fields.sort_by(|left, right| left.name.cmp(&right.name));
            fields.dedup();
            Self { address, subject, fields }
        })
    }
}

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
        inventory: &crate::inventory::Inventory,
        machines: &std::collections::BTreeMap<Name, crate::inventory::Reached>,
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
            let recorded = state.record(&change.address).and_then(|record| record.standing.as_ref());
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
    let named = crate::plan::environment(document, environment)?;
    let observing = crate::monitoring::enabled(named).then(async || {
        let report = Box::pin(observe(run, document, environment, host)).await?;
        crate::monitoring::drift(run, document, environment, host, report).await
    });
    futures::future::OptionFuture::from(observing).await.transpose().map(|healthy| healthy.unwrap_or(true))
}

pub(crate) fn private_readings<T: PartialEq>(declared: Option<&T>, recorded: Option<&T>, missing: Reading, observed: Option<&T>, absent: Reading) -> [Reading; 3] {
    let label = |value: &T| match Some(value) {
        current if current == declared => Value::from("declared"),
        prior if prior == recorded => Value::from("recorded"),
        _ => Value::from("changed"),
    };
    [declared.map(label).into(), recorded.map_or(missing, |value| label(value).into()), observed.map_or(absent, |value| label(value).into())]
}

pub(crate) fn fields(field: &str, values: [Option<&Value>; 3]) -> Vec<Field> {
    let nested = values.into_iter().flatten().all(Value::is_object);
    let keys = values.into_iter().flatten().filter_map(Value::as_object).flat_map(serde_json::Map::keys).collect::<BTreeSet<_>>();
    match keys.first() {
        Some(_) if nested => keys
            .into_iter()
            .flat_map(|key| {
                let field = if field.is_empty() { key.clone() } else { format!("{field}.{key}") };
                fields(&field, values.map(|value| value.and_then(|value| value.get(key))))
            })
            .collect(),
        _ => Field::compared(field, values.map(|value| Reading::from(value.cloned()))).into_iter().collect(),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::{Inventory, Object, inventory};
