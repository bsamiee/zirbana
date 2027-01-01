use std::collections::BTreeSet;

use rust_decimal::Decimal;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use url::Url;

use crate::names::{Endpoint, Name};
use crate::quantities::{Duration, Interval};
use crate::reference::{Address, Id, Kind};
use crate::schema::{Annotation, builder, record, words};
use crate::telemetry::Severity;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Unattended alert policy and placement.", transform = builder(&[]))]
pub struct Monitoring {
    #[schemars(description = "Machine that probes routes and objectives from outside their entrances. Omit to use the first shared store that is no entrance and answers, or the first other machine \
        in name order.")]
    pub probe_from: Option<Id<{ Kind::Machine }>> = None,
    #[schemars(description = "Default rules to disable. A metric alert can also replace a default rule by name.")]
    pub disabled: BTreeSet<DefaultAlert> = BTreeSet::new(),
    #[schemars(description = "Time to keep recovered alerts and their evidence. Omit for 90 days.")]
    pub keep: Option<Duration> = None,
    #[schemars(description = "Ping an external uptime receiver after a successful evaluation.")]
    pub heartbeat: Option<Heartbeat> = None,
    #[schemars(description = "Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals.")]
    pub rehearsals: Option<Rehearsals> = None,
}

#[words(strum::VariantArray)]
pub enum DefaultAlert {
    RouteUnreachable,
    BackupLate,
    RecoveryPointLate,
    CertificateExpiring,
    MachineSilent,
    CollectionLate,
    DiskFull,
    DeadJob,
    RelayStuck,
    RestartLoop,
    DatabaseUnreachable,
    RehearsalLate,
    Drift,
    DutyFailing,
    ControllerSilent,
    DemandUnmet,
}

impl DefaultAlert {
    pub const fn severity(self) -> Severity {
        match self {
            Self::RouteUnreachable | Self::DatabaseUnreachable => Severity::Critical,
            Self::BackupLate
            | Self::RecoveryPointLate
            | Self::MachineSilent
            | Self::DeadJob
            | Self::RelayStuck
            | Self::RestartLoop
            | Self::RehearsalLate
            | Self::DutyFailing
            | Self::ControllerSilent => Severity::Error,
            Self::CertificateExpiring | Self::CollectionLate | Self::DiskFull | Self::Drift | Self::DemandUnmet => Severity::Warning,
        }
    }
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
    #[schemars(description = "Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. \
        Continuous archives are replayed on the disk of their own server.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
}

#[record]
#[schemars(description = "Share of answers that has to be good, with error budget thresholds.", transform = builder(&["name", "of", "target", "window"]))]
pub struct Objective {
    pub name: Name,
    #[schemars(description = "Answers it counts: those of a probe, or those to the requests of visitors.")]
    pub of: Indicator,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize", deserialize_with = "fraction::<_, false>")]
    #[schemars(with = "f64", extend("exclusiveMinimum" = 0, "exclusiveMaximum" = 1), description = "Expected fraction of good answers over the window, such as 0.999.")]
    pub target: Decimal,
    pub window: Duration,
    pub alerts: Vec<BurnRate> = Vec::new(),
}

#[record]
#[schemars(description = "Answers that an objective counts.")]
pub enum Indicator {
    #[schemars(description = "Checks of an endpoint, one in each interval. Any failure in an interval counts once.", transform = builder(&["endpoint", "every"]))]
    Probe {
        #[schemars(description = "An HTTP, HTTPS, TCP, or TLS endpoint, or one of the gRPC health protocol such as `grpcs://api.example.com/shop.Orders`. TCP endpoints include the port.")]
        endpoint: Url,
        every: Duration,
        #[schemars(description = "Maximum time to wait for an answer. Defaults to the check interval.")]
        timeout: Option<Duration>,
        #[schemars(description = "Machine that runs this probe. Defaults to the machine that probes routes.")]
        on: Option<Id<{ Kind::Machine }>>,
    },
    #[schemars(description = "Requests that visitors send to a process or container over its routes, counted by the proxy. An answer with status 500 or above is bad.", transform = builder(&["to"]))]
    Requests {
        #[schemars(transform = Annotation::Reference(vec!["process", "container"]))]
        to: Address,
        #[schemars(description = "Time within which an answer is good, such as `300ms`. Omit to count failures alone.")]
        within: Option<Duration>,
    },
}

impl Indicator {
    pub const fn pinned(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Probe { on, .. } => on.as_ref(),
            Self::Requests { .. } => None,
        }
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fraction<'de, D: Deserializer<'de>, const INCLUDES_ONE: bool>(deserializer: D) -> Result<Decimal, D::Error> {
    let value = Decimal::try_from(f64::deserialize(deserializer)?).map_err(Error::custom)?;
    let in_range = value > Decimal::ZERO && (value < Decimal::ONE || INCLUDES_ONE && value == Decimal::ONE);
    let end = if INCLUDES_ONE { "inclusive" } else { "exclusive" };
    in_range.then_some(value).ok_or_else(|| Error::custom(format_args!("expected a fraction above zero and up to one ({end})")))
}
