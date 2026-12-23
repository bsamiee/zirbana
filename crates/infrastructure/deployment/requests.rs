use core::num::NonZero;
use core::str::FromStr;

use http::{Method, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use url::Url;
use uuid::Uuid;
use zirbana::quantities::Duration;
use zirbana_monitoring::Probe;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_monitoring::probes::ProbeIdentity;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String", description = "An RFC 3339 timestamp or Unix seconds"))]
pub struct Moment(pub Timestamp);

impl FromStr for Moment {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse::<i64>().map_or_else(|_| text.parse(), Timestamp::from_second).map(Self) }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String", description = "An archive UUID or latest"))]
pub enum ArchiveId {
    Exact(Uuid),
    Latest,
}

impl FromStr for ArchiveId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "latest" => Ok(Self::Latest),
            _ => text.parse().map(Self::Exact),
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String", description = "An alert budget, short window and long window as budget:short:long"))]
pub struct AlertArgument(pub AlertRule);

impl FromStr for AlertArgument {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (budget, windows) = text.split_once(':').ok_or("expected budget:short-window:long-window, such as 0.02:5m:1h")?;
        let (short, long) = windows.split_once(':').ok_or("expected budget:short-window:long-window, such as 0.02:5m:1h")?;
        let window = |stated: &str| stated.parse::<Duration>().map(core::time::Duration::from).map_err(|error| error.to_string());
        Ok(Self(AlertRule { budget: budget.parse::<f64>().map_err(|error| error.to_string())?, short: window(short)?, long: window(long)? }))
    }
}

#[derive(Debug, Clone)]
pub struct HeaderArgument(pub http::HeaderName, pub http::HeaderValue);

impl FromStr for HeaderArgument {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, value) = text.split_once(':').ok_or("expected a header name followed by a colon and value")?;
        Ok(Self(name.parse::<http::HeaderName>().map_err(|error| error.to_string())?, value.trim().parse::<http::HeaderValue>().map_err(|error| error.to_string())?))
    }
}

macro_rules! deserialize_text {
    ($($name:ident),+) => {$(
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> { String::deserialize(reader)?.parse().map_err(serde::de::Error::custom) }
        }
    )+};
}

deserialize_text!(Moment, ArchiveId, AlertArgument, HeaderArgument);

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::Args))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProbeArguments {
    #[cfg_attr(feature = "clap", arg(long))]
    pub name: String,
    #[cfg_attr(feature = "clap", arg(long))]
    pub location: String,
    #[cfg_attr(feature = "clap", arg(long))]
    pub namespace: String,
    #[cfg_attr(feature = "clap", arg(long))]
    pub environment: String,
    #[cfg_attr(feature = "clap", arg(long, default_value_t = ProbeArguments::cadence()))]
    #[serde(default = "ProbeArguments::cadence")]
    pub every: Duration,
}

impl ProbeArguments {
    const fn cadence() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }

    #[must_use]
    pub fn identity(&self) -> ProbeIdentity<'_> { ProbeIdentity { namespace: &self.namespace, environment: &self.environment, name: &self.name, location: &self.location } }
}

#[derive(Debug)]
pub struct ProbeRequest {
    pub identity: ProbeArguments,
    pub endpoint: Url,
    pub method: Option<Method>,
    pub headers: Vec<HeaderArgument>,
    pub timeout: Option<Duration>,
    pub expect_from: Option<StatusCode>,
    pub expect_to: Option<StatusCode>,
}

impl ProbeRequest {
    #[must_use]
    pub fn probe(&self) -> Probe<'_> {
        let declared = Probe::new(self.identity.identity(), self.endpoint.clone(), self.identity.every.into());
        let expected = self.expect_from.unwrap_or(*declared.expected.start())..=self.expect_to.unwrap_or(*declared.expected.end());
        Probe {
            method: self.method.clone().unwrap_or(declared.method),
            headers: self.headers.iter().map(|HeaderArgument(name, value)| (name.clone(), value.clone())).collect(),
            timeout: self.timeout.map_or(declared.timeout, Into::into),
            expected,
            ..declared
        }
    }
}
