use core::iter;
use core::time::Duration;

use itertools::Itertools;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zirbana_monitoring::comparison::{Limits, Sample, Share};

use crate::copies::{Split, Weight, Workload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StrategyError {
    #[error("steps grow and end below 1, as the whole follows by itself")]
    Steps,
    #[error("`within` begins with the step, so it is no shorter than `time`")]
    Within,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "Vec<Weight>")]
pub struct Steps(Vec<Weight>);

impl Steps {
    pub fn weights(&self) -> impl Iterator<Item = Weight> { self.0.iter().copied().chain([Weight::WHOLE]) }

    const fn is_empty(&self) -> bool { self.0.is_empty() }
}

impl TryFrom<Vec<Weight>> for Steps {
    type Error = StrategyError;

    fn try_from(weights: Vec<Weight>) -> Result<Self, Self::Error> {
        let is_growing = weights.iter().chain([&Weight::WHOLE]).tuple_windows().all(|(earlier, later)| earlier < later);
        is_growing.then_some(Self(weights)).ok_or(StrategyError::Steps)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(rename = "Bake", description = "How long each step is watched, and what it is judged by.")]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct Bake<Time = Duration> {
    #[schemars(description = "Time both versions serve at least before the next step, such as `10m`.")]
    time: Time,
    #[schemars(description = "Time from the beginning of a step within which its limits have to be decided, such as `2h`. The step goes on as soon as they are, and waits for a person after it. \
            Defaults to `time`. Few requests reach the new version in a small step, so it needs the longest.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    within: Option<Time>,
    #[schemars(description = "How much worse the new version may run. Above a limit the former one returns. Without limits the time alone passes.")]
    #[serde(default)]
    limits: Limits,
}

impl<Time: PartialOrd> Bake<Time> {
    pub fn new(time: Time, within: Option<Time>, limits: Limits) -> Result<Self, StrategyError> {
        let is_shorter = within.as_ref().is_some_and(|within| *within < time);
        (!is_shorter).then_some(Self { time, within, limits }).ok_or(StrategyError::Within)
    }
}

impl<Time> Bake<Time> {
    pub const fn time(&self) -> &Time { &self.time }
    pub fn within(&self) -> &Time { self.within.as_ref().unwrap_or(&self.time) }
    pub const fn limits(&self) -> &Limits { &self.limits }
}

impl<'de, Time: Deserialize<'de> + PartialOrd> Deserialize<'de> for Bake<Time> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Self { time, within, limits } = Self::deserialize(deserializer)?;
        Self::new(time, within, limits).map_err(D::Error::custom)
    }
}

impl<Time: Serialize> Serialize for Bake<Time> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { Self::serialize(self, serializer) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(rename = "Rollout", description = "How a new version takes over from the one that runs.")]
#[serde(rename_all = "camelCase", deny_unknown_fields, bound(deserialize = "Time: Deserialize<'de> + PartialOrd"))]
pub struct Strategy<Time = Duration> {
    #[schemars(with = "Vec<Weight>", description = "Growing parts of the copies, and of the visitors of a routed process, that the new version gets before it gets all, such as `[0.1, 0.5]`.")]
    #[serde(default, skip_serializing_if = "Steps::is_empty")]
    pub steps: Steps,
    #[schemars(description = "Copies that may run beyond the declared number meanwhile, as a share of it. By default every former copy stays until the last step has passed. \
            At 0, one former copy stops before each new one starts.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surge: Option<Share>,
    #[schemars(description = "Watch every step, the last one included, before the release goes on.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bake: Option<Bake<Time>>,
}

impl<Time> Strategy<Time> {
    pub const fn is_gradual(&self) -> bool { self.bake.is_some() || !self.steps.is_empty() }

    pub fn surge(&self, desired: usize) -> usize { self.surge.map_or(desired, |surge| Weight::try_from(f64::from(surge)).map_or(0, |weight| weight.of(desired))) }

    pub fn weights<'fleet, Key: Ord + 'fleet, Id: Ord + 'fleet>(&self, fleet: impl IntoIterator<Item = &'fleet Workload<Key, Id>>) -> Vec<Weight> {
        self.following(Split::Stable, &fleet.into_iter().collect_vec())
    }

    pub(crate) fn following<Key: Ord, Id: Ord>(&self, reached: Split, fleet: &[&Workload<Key, Id>]) -> Vec<Weight> {
        let (has_former, is_short) = (fleet.iter().any(|workload| workload.has_former()), fleet.iter().any(|workload| workload.is_short()));
        let later = self.steps.weights().filter(|&weight| Split::Both(weight) > reached && (has_former || weight == Weight::WHOLE));
        let splits = iter::once((None, reached)).chain(later.map(|weight| (Some(weight), Split::Both(weight))));
        let steps = splits.map(|(weight, split)| (weight, fleet.iter().map(|workload| workload.outlook(split)).collect_vec()));
        steps.dedup_by(|(_, earlier), (_, later)| !is_short && earlier == later).filter_map(|(weight, _)| weight).collect()
    }
}

impl<Time: Copy + Into<Duration>> Strategy<Time> {
    pub fn undecidable<'fleet, Key: Ord + 'fleet, Id: Ord + 'fleet>(
        &self,
        fleet: impl IntoIterator<Item = &'fleet Workload<Key, Id>>,
        stable: &[Sample],
        every: Duration,
    ) -> Vec<(Weight, Option<Duration>)> {
        let fleet = fleet.into_iter().collect_vec();
        let compared = self.bake.iter().filter(|bake| fleet.iter().any(|workload| workload.has_former()) && (bake.limits.errors.is_some() || bake.limits.latency.is_some()));
        let undecidable = compared.cartesian_product(self.following(Split::Stable, &fleet)).filter_map(|(bake, weight)| {
            let share = Share::try_from(f64::from(Split::Both(weight).share(fleet.iter().copied())?)).ok()?;
            let needed = bake.limits.needed(stable, share).map(|periods| every.saturating_mul(periods));
            let is_enough = needed.is_some_and(|needed| needed <= (*bake.within()).into());
            (!is_enough).then_some((weight, needed))
        });
        undecidable.collect()
    }
}

impl<Time> Default for Strategy<Time> {
    fn default() -> Self { Self { steps: Steps::default(), surge: None, bake: None } }
}
