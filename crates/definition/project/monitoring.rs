use std::collections::BTreeSet;

use rust_decimal::Decimal;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use url::Url;

use crate::names::{Endpoint, Name};
use crate::quantities::{Duration, Interval};
use crate::reference::{Id, Kind};
use crate::schema::{builder, record, words};
use crate::telemetry::Severity;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Unattended alert policy and placement.", transform = builder(&[]))]
pub struct Monitoring {
    #[schemars(description = "Machine that keeps environment-wide alerts. Omit to use the shared observation store or the first reachable machine in name order.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
    #[schemars(description = "Machine that probes routes from outside their ingress. Omit to use a different reachable machine in name order.")]
    pub probe_from: Option<Id<{ Kind::Machine }>> = None,
    #[schemars(description = "Default rules to disable. A metric alert can also replace a default rule by name.")]
    pub disabled: BTreeSet<DefaultAlert> = BTreeSet::new(),
    #[schemars(description = "Time to retain recovered alerts and their evidence. Omit to keep alert history for 90 days.")]
    pub retain: Option<Duration> = None,
    #[schemars(description = "Ping an external uptime receiver after a successful evaluation.")]
    pub heartbeat: Option<Heartbeat> = None,
    #[schemars(description = "Restore scheduled copies into disposable instances and report stale rehearsals.")]
    pub rehearsals: Option<Rehearsals> = None,
}

#[words]
pub enum DefaultAlert {
    RouteUnreachable,
    BackupLate,
    CertificateExpiring,
    DiskFull,
    DeadJob,
    RelayStuck,
    RestartLoop,
    DatabaseUnreachable,
    RehearsalLate,
    Drift,
}

#[record]
pub struct Heartbeat {
    #[schemars(description = "External endpoint that accepts an HTTP POST and reports missed pings.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Minimum time between successful pings.")]
    pub every: Duration,
}

#[record]
pub struct Rehearsals {
    #[schemars(description = "Time between rehearsal attempts for each archive subject.")]
    pub every: Interval,
    #[schemars(description = "Time since the last successful rehearsal before the alert fires.")]
    pub fresh_for: Duration,
    #[schemars(description = "Maximum time for one rehearsal. Defaults to the interval between attempts.")]
    pub within: Option<Duration> = None,
    #[schemars(description = "Machine that runs disposable restorations. Defaults to the monitoring machine.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
}

#[record]
#[schemars(description = "Availability objective for a probe, with error budget thresholds.", transform = builder(&["name", "endpoint", "target", "window", "every"]))]
pub struct Objective {
    pub name: Name,
    #[schemars(description = "An HTTP, HTTPS, TCP, or TLS endpoint. TCP endpoints include the port.")]
    pub endpoint: Url,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize", deserialize_with = "fraction::<_, false>")]
    #[schemars(with = "f64", extend("exclusiveMinimum" = 0, "exclusiveMaximum" = 1), description = "Expected available fraction over the window, such as 0.999.")]
    pub target: Decimal,
    pub window: Duration,
    pub every: Duration,
    #[schemars(description = "Maximum time to wait for an answer. Defaults to the check interval.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Machine that runs this probe. Defaults to the public route probe machine, then the monitoring machine.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
    pub alerts: Vec<BurnRate> = Vec::new(),
}

#[record]
pub struct BurnRate {
    pub name: Name,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize", deserialize_with = "fraction::<_, true>")]
    #[schemars(with = "f64", extend("exclusiveMinimum" = 0, "maximum" = 1), description = "Fraction of the objective's error budget that can be used in both windows.")]
    pub budget: Decimal,
    pub short: Duration,
    pub long: Duration,
    pub severity: Severity = Severity::Warning,
}

fn fraction<'de, D: Deserializer<'de>, const INCLUDES_ONE: bool>(deserializer: D) -> Result<Decimal, D::Error> {
    let value = Decimal::try_from(f64::deserialize(deserializer)?).map_err(Error::custom)?;
    let in_range = value > Decimal::ZERO && (value < Decimal::ONE || INCLUDES_ONE && value == Decimal::ONE);
    let end = if INCLUDES_ONE { "inclusive" } else { "exclusive" };
    in_range.then_some(value).ok_or_else(|| Error::custom(format_args!("expected a fraction above zero and up to one ({end})")))
}
