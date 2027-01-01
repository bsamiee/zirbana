use core::iter;
use std::{borrow::Cow, collections::BTreeMap};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "signals")]
mod points;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Instrument {
    Counter,
    UpDownCounter,
    Gauge,
    Delta,
    UpDownDelta,
}

impl Instrument {
    pub fn integer(self, name: impl Into<Cow<'static, str>>, unit: impl Into<Cow<'static, str>>, count: impl Into<Option<u64>>) -> Option<Measurement> {
        Some(Measurement { name: name.into(), unit: unit.into(), instrument: self, value: count.into()?.into(), .. })
    }

    pub fn double(self, name: impl Into<Cow<'static, str>>, unit: impl Into<Cow<'static, str>>, number: impl Into<Option<f64>>) -> Option<Measurement> {
        Some(Measurement { name: name.into(), unit: unit.into(), instrument: self, value: Number::from_f64(number.into()?)?, .. })
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measurement {
    pub name: Cow<'static, str>,
    pub unit: Cow<'static, str>,
    pub instrument: Instrument,
    pub value: Number,
    pub attributes: BTreeMap<String, Value> = BTreeMap::new(),
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub start: Option<Timestamp> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn with_attributes(
    attributes: impl IntoIterator<Item = (impl Into<String>, impl Into<Value>)>,
    measurements: impl IntoIterator<Item = Option<Measurement>>,
) -> impl Iterator<Item = Option<Measurement>> {
    let attributes = attributes.into_iter().map(|(name, value)| (name.into(), value.into())).collect::<BTreeMap<_, _>>();
    measurements.into_iter().map(move |measurement| measurement.map(|own| Measurement { attributes: iter::chain(own.attributes, attributes.clone()).collect(), ..own }))
}

pub fn states<'state>(name: &'static str, unit: &'static str, key: &'static str, known: &[&'state str], current: impl IntoIterator<Item = &'state str>) -> impl Iterator<Item = Option<Measurement>> {
    let mut counts = known.iter().map(|state| (*state, 0)).collect::<BTreeMap<_, u64>>();
    current.into_iter().for_each(|state| *counts.entry(state).or_default() += 1);
    counts.into_iter().flat_map(move |(state, count)| with_attributes([(key, state)], [Instrument::UpDownCounter.integer(name, unit, count)]))
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "signals")]
pub(crate) use self::points::metric_data_points;
#[cfg(feature = "signals")]
pub use self::points::{Point, Reading, families, metrics, points};
