use core::fmt;
use std::collections::BTreeMap;

use secrecy::zeroize::Zeroize;
use secrecy::{SecretBox, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::{Backups, Environment};
use zirbana::machine::upkeep::{HostFile, Upkeep};
use zirbana::machine::{Capacity, Machine, Retirement};
use zirbana::monitoring::{Heartbeat, Monitoring, Objective};
use zirbana::names::{Endpoint, HttpsEndpoint, redacted_url};
use zirbana::provider::{CompatibleBucket, DatabaseUrl, Store, incus};
use zirbana::reference::Address;
use zirbana::route::{Acme, Ingress};
use zirbana::secrets::{Source, Sources};
use zirbana::telemetry::{AlertReceiver, AlertTransport, Collection, Exporter, ObservationStore, Scrape, Telemetry};
use zirbana::values::ProgramValue;
use zirbana_accounts::ProviderError;
use zirbana_docker::DockerError;
use zirbana_machine::MachineError;
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::graph::{Change, Graph};
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::{Credential, PinnedImage};
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::prometheus::ScrapeError;
use zirbana_valkey::ValkeyError;

use crate::DeploymentError;
use crate::accounts::AccountError;
use crate::upkeep::configuration::{Permissions, Recorded};

// --- [TYPES] ---------------------------------------------------------------------------

pub auto trait Printable {}

impl<Held: Zeroize + ?Sized> !Printable for SecretBox<Held> {}

impl !Printable for DatabaseUrl {}

impl !Printable for Endpoint {}

impl !Printable for HttpsEndpoint {}

impl<Keep, On, Image> !Printable for Container<Keep, On, Image> {}

impl<Keep, Scope, On> !Printable for Daemon<Keep, Scope, On> {}

macro_rules! printed_as_errors {
    ($($error:ty),+ $(,)?) => { $(impl Printable for $error {})+ };
}

printed_as_errors! { AccountError, DeliveryError, DeploymentError, DockerError, MachineError, PlanError, PostgresError, ProviderError, ScrapeError, ValkeyError }

pub trait Disclose {
    #[must_use]
    fn disclosed(self) -> Self;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Deref, derive_more::Display, schemars::JsonSchema)]
#[serde(from = "T", bound(deserialize = "T: Disclose + Deserialize<'de>"))]
pub struct Withheld<T>(T);

impl<T> Printable for Withheld<T> {}

impl<T: Disclose> From<T> for Withheld<T> {
    fn from(value: T) -> Self { Self(value.disclosed()) }
}

#[derive(Default)]
pub struct Kept<T>(pub T);

impl<T> Printable for Kept<T> {}

impl<T> fmt::Debug for Kept<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str("Kept") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Disclose> Disclose for Option<T> {
    fn disclosed(self) -> Self { self.map(Disclose::disclosed) }
}

impl<T: Disclose> Disclose for Box<T> {
    fn disclosed(self) -> Self { Self::new((*self).disclosed()) }
}

impl<T: Disclose> Disclose for Vec<T> {
    fn disclosed(self) -> Self { self.into_iter().map(Disclose::disclosed).collect() }
}

impl<Key: Ord, T: Disclose> Disclose for BTreeMap<Key, T> {
    fn disclosed(self) -> Self { self.into_iter().map(|(key, held)| (key, held.disclosed())).collect() }
}

// --- [VALUES]

impl Disclose for String {
    fn disclosed(self) -> Self { "<withheld>".to_owned() }
}

impl Disclose for ProgramValue {
    fn disclosed(self) -> Self {
        match self {
            Self::Text(text) => Self::Text(text.disclosed()),
            Self::PublicUrl { domain, local } => Self::PublicUrl { domain, local: local.disclosed() },
            Self::MachineAddress { machine, .. } => Self::MachineAddress { machine, local: None },
            Self::Join { parts } => Self::Join { parts: parts.disclosed() },
            Self::ConnectionField { .. } | Self::AppSetting { .. } | Self::NamedSecret { .. } => self,
        }
    }
}

impl Disclose for Endpoint {
    fn disclosed(self) -> Self { Self::disclosed(&self) }
}

impl Disclose for HttpsEndpoint {
    fn disclosed(self) -> Self { Self::disclosed(&self) }
}

impl Disclose for Url {
    fn disclosed(self) -> Self { redacted_url(&self) }
}

impl Disclose for Value {
    fn disclosed(self) -> Self {
        match self {
            Self::String(text) => Self::String(text.parse::<Endpoint>().map_or(text, |stated| stated.to_string())),
            Self::Array(items) => Self::Array(items.disclosed()),
            Self::Object(fields) => fields
                .into_iter()
                .map(|(name, held)| {
                    let held = match (name.as_str(), held) {
                        ("env", Self::Object(variables)) => Self::Object(
                            variables
                                .into_iter()
                                .map(|(variable, expression)| {
                                    let value = ProgramValue::deserialize(expression).and_then(|value| serde_json::to_value(value.disclosed())).unwrap_or_default();
                                    (variable, value)
                                })
                                .collect(),
                        ),
                        ("upkeep", held @ Self::Object(_)) => Recorded::<Permissions>::deserialize(held).and_then(serde_json::to_value).unwrap_or_default(),
                        (_, held) => held.disclosed(),
                    };
                    (name, held)
                })
                .collect(),
            plain => plain,
        }
    }
}

// --- [RECORDS]

macro_rules! disclosing {
    ($($holder:ty $(where $($parameter:ident),+)? => $($field:ident),+;)+) => {$(
        impl$(<$($parameter),+>)? Disclose for $holder {
            fn disclosed(self) -> Self { Self { $($field: self.$field.disclosed(),)+ ..self } }
        }
    )+};
}

disclosing! {
    Acme => directory;
    AlertReceiver => transport;
    Backups => store;
    Change<Address, Value> => work, observed;
    Collection => store;
    CompatibleBucket => endpoint;
    Container<Keep, On, Image> where Keep, On, Image => env;
    Daemon<Keep, Scope, On> where Keep, Scope, On => env;
    Environment => machines, retire_machines, secrets, backup, ingress, telemetry, collection, prometheus, receivers, objectives, monitoring, containers, daemons;
    Exporter => endpoint;
    Heartbeat => endpoint;
    HostFile => content;
    Ingress => certificates;
    Machine => capacity, upkeep;
    Monitoring => heartbeat;
    Objective => endpoint;
    ObservationStore => endpoint;
    Request<Address> => work, receipt;
    Retirement => capacity;
    Scrape => endpoint;
    Telemetry => endpoint, metrics, logs, traces;
    Upkeep => files;
    incus::Launch => remote;
    incus::Machine => endpoint, launch;
}

impl Disclose for Sources {
    fn disclosed(self) -> Self { Self { application: self.application.disclosed(), suppliers: self.suppliers.disclosed(), state: self.state.disclosed() } }
}

impl Disclose for Record<Address> {
    fn disclosed(self) -> Self { self.map(|request| request.redacted().disclosed()) }
}

impl Disclose for Graph<Address, Value> {
    #[expect(clippy::expect_used, reason = "The changes of a graph keep their addresses and what each needs")]
    fn disclosed(self) -> Self { Self::try_from(self.into_iter().map(Disclose::disclosed).collect::<Vec<_>>()).expect("the changes of a graph") }
}

// --- [CHOICES]

impl Disclose for AlertTransport {
    fn disclosed(self) -> Self {
        match self {
            Self::Webhook { endpoint, headers } => Self::Webhook { endpoint: endpoint.disclosed(), headers },
            Self::PagerDuty { routing_key, endpoint } => Self::PagerDuty { routing_key, endpoint: endpoint.disclosed() },
            Self::Slack { .. } | Self::Mail { .. } => self,
        }
    }
}

impl Disclose for Capacity {
    fn disclosed(self) -> Self {
        match self {
            Self::Incus(machine) => Self::Incus(machine.disclosed()),
            capacity => capacity,
        }
    }
}

impl Disclose for incus::Endpoint {
    fn disclosed(self) -> Self {
        match self {
            Self::Https(url) => Self::Https(url.disclosed()),
            Self::Unix(socket) => Self::Unix(socket),
        }
    }
}

impl Disclose for Source {
    fn disclosed(self) -> Self {
        match self {
            Self::GoogleSecretManager { secret, version, endpoint, credential } => Self::GoogleSecretManager { secret, version, endpoint: endpoint.disclosed(), credential },
            Self::AzureKeyVault { vault, secret, version, credential } => Self::AzureKeyVault { vault: vault.disclosed(), secret, version, credential },
            Self::OpenBao { endpoint, mount, path, version, namespace, token } => Self::OpenBao { endpoint: endpoint.disclosed(), mount, path, version, namespace, token },
            Self::Environment(_) | Self::Sealed { .. } | Self::Doppler { .. } | Self::AwsSecretsManager { .. } => self,
        }
    }
}

impl Disclose for Store {
    fn disclosed(self) -> Self {
        match self {
            Self::Compatible(bucket) => Self::Compatible(bucket.disclosed()),
            store => store,
        }
    }
}

impl Disclose for PinnedImage {
    fn disclosed(self) -> Self { Self { credential: self.credential.map(|_| Credential::Identity(SecretString::default())), ..self } }
}
