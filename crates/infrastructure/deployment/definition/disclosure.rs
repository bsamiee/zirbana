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
use zirbana::file::ProgramFile;
use zirbana::machine::upkeep::{HostFile, Upkeep};
use zirbana::machine::{Capacity, Machine, Retirement};
use zirbana::monitoring::{Heartbeat, Monitoring, Objective};
use zirbana::names::{Endpoint, HttpsEndpoint, redacted_url};
use zirbana::overrides::{Binding, ExternalEndpoint, Override};
use zirbana::provider::{CompatibleBucket, DatabaseUrl, Store, incus};
use zirbana::reference::Address;
use zirbana::route::{Acme, Ingress};
use zirbana::secrets::{Source, Sources};
use zirbana::telemetry::{AlertReceiver, AlertTransport, Collection, Exporter, ObservationStore, Scrape, Telemetry};
use zirbana::values::{Expression, Join, LocalValue, SettingValue, Tree};
use zirbana_accounts::ProviderError;
use zirbana_backup::Unread;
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
use crate::machines::configuration::{Permissions, Recorded};

// --- [VALUES] --------------------------------------------------------------------------

const WITHHELD: &str = "<withheld>";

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

printed_as_errors! { AccountError, DeliveryError, DeploymentError, DockerError, MachineError, PlanError, PostgresError, ProviderError, ScrapeError, Unread, ValkeyError }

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
    fn disclosed(self) -> Self { WITHHELD.to_owned() }
}

impl Disclose for Expression {
    fn disclosed(self) -> Self {
        match self {
            Self::Literal(SettingValue::Text(text)) => Self::from(text.disclosed()),
            Self::LocalValue(held) => {
                let LocalValue { value, local } = *held;
                Self::LocalValue(Box::new(LocalValue { value: value.disclosed(), local: local.disclosed() }))
            }
            Self::Join(Join { parts }) => Self::Join(Join { parts: parts.disclosed() }),
            Self::Json { value } => Self::Json { value: value.disclosed() },
            Self::Toml { value } => Self::Toml { value: value.disclosed() },
            Self::Base64 { value } => Self::Base64 { value: value.disclosed() },
            Self::Literal(SettingValue::Integer(_) | SettingValue::Boolean(_)) | Self::Output(_) | Self::Secret(_) => self,
        }
    }
}

impl Disclose for Tree {
    fn disclosed(self) -> Self {
        match self {
            Self::Object(fields) => Self::Object(fields.disclosed()),
            Self::Array(items) => Self::Array(items.disclosed()),
            Self::Leaf(value) => Self::Leaf(value.disclosed()),
            Self::Number(_) | Self::Null => self,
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
                                    let value = Expression::deserialize(expression).and_then(|value| serde_json::to_value(value.disclosed()));
                                    (variable, value.unwrap_or_else(|_| Self::from(WITHHELD)))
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
    ($($holder:ty $(where $($parameter:ident),+)? => $($private:ident),+ $(| $($public:ident),+)?;)+) => {$(
        impl$(<$($parameter),+>)? Disclose for $holder {
            fn disclosed(self) -> Self {
                let Self { $($private,)+ $($($public,)+)? } = self;
                Self { $($private: $private.disclosed(),)+ $($($public,)+)? }
            }
        }
    )+};
}

disclosing! {
    Acme => directory | email;
    AlertReceiver => transport | name, minimum, timeout;
    Backups => store | schedule, sanitized, lock, deletion;
    Collection => store | every, retention;
    CompatibleBucket => endpoint | bucket, region, credential;
    Container<Keep, On, Image> where Keep, On, Image => env, files
        | id, image, command, memory, cpus, after, mounts, lifetime, run, timeout, keep, keep_running, port, logs, origin, options, on;
    Daemon<Keep, Scope, On> where Keep, Scope, On => env, files | id, command, binary, scope, cwd, user, limits, after, logs, keep, schedule, timeout, origin, options, on;
    Environment => machines, retire_machines, secrets, backup, ingress, telemetry, collection, prometheus, receivers, objectives, monitoring, overrides, containers, daemons
        | id, preview, preview_routes, postgres, zone, label, maintenance, operators, disks, volumes, snapshots, addresses, images, billing_exports, networks, hosted, self_hosted, registry,
          instances, apps, place, routes, alerts, grants;
    Exporter => endpoint | protocol;
    ExternalEndpoint => fields | owner, schema, account;
    Heartbeat => endpoint | every;
    HostFile => content | mode;
    Ingress => certificates | machine, addresses, ttl;
    Machine => capacity, upkeep | id, connection, boot, origin, options;
    Monitoring => heartbeat | on, probe_from, disabled, retain, rehearsals;
    Objective => endpoint | name, target, window, every, timeout, on, alerts;
    ObservationStore => endpoint | on, listen;
    Override => settings, resources | app;
    ProgramFile => content | owner, mode, change;
    Retirement => capacity | machine, provider_id, storage;
    Scrape => endpoint | service, instance, timeout, maximum;
    Sources => application, suppliers, state, exchange;
    Telemetry => endpoint, metrics, logs, traces | protocol, headers, request, response;
    Upkeep => files | packages, sysctls, firewall;
    incus::Launch => remote | image, network, profiles;
    incus::Machine => endpoint, launch | project, cpus, memory, pool, credential;
}

impl Disclose for Change<Address, Value> {
    fn disclosed(self) -> Self { Self { work: self.work.disclosed(), observed: self.observed.disclosed(), ..self } }
}

impl Disclose for Request<Address> {
    fn disclosed(self) -> Self { Self { work: self.work.disclosed(), receipt: self.receipt.disclosed(), ..self } }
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

impl Disclose for Binding {
    fn disclosed(self) -> Self {
        match self {
            Self::Endpoint(endpoint) => Self::Endpoint(endpoint.disclosed()),
            Self::Existing(_) | Self::Adopt(_) | Self::Granted(_) => self,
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
