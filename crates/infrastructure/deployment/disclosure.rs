use core::fmt;
use core::str::FromStr;
use std::collections::BTreeMap;

use secrecy::zeroize::Zeroize;
use secrecy::{SecretBox, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use url::form_urlencoded::Serializer;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::{Backups, Environment};
use zirbana::machine::{Capacity, Machine, Retirement};
use zirbana::network::{Endpoint, HttpsEndpoint};
use zirbana::provider::{CompatibleBucket, DatabaseUrl, Store, incus};
use zirbana::reference::Address;
use zirbana::route::{Acme, Ingress};
use zirbana::telemetry::{Exporter, Scrape, Telemetry};
use zirbana_accounts::ProviderError;
use zirbana_docker::DockerError;
use zirbana_machine::MachineError;
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_provisioning::graph::{Change, Graph};
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::PinnedImage;
use zirbana_registry::credentials::{Credential, HostCredential};
use zirbana_telemetry::export::DeliveryError;
use zirbana_telemetry::prometheus::ScrapeError;
use zirbana_valkey::ValkeyError;

use crate::DeploymentError;
use crate::accounts::AccountError;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Deref, derive_more::Display)]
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

impl Disclose for Endpoint {
    fn disclosed(self) -> Self { address(&self) }
}

impl Disclose for HttpsEndpoint {
    fn disclosed(self) -> Self { address(&self) }
}

impl Disclose for Value {
    fn disclosed(self) -> Self {
        match self {
            Self::String(text) => Self::String(text.parse::<Endpoint>().map_or(text, |stated| address(&stated).to_string())),
            Self::Array(items) => Self::Array(items.disclosed()),
            Self::Object(fields) => fields.into_iter().map(|(name, held)| (name, held.disclosed())).collect(),
            plain => plain,
        }
    }
}

#[expect(clippy::expect_used, reason = "The origin, path and names of an HTTP address are an HTTP address")]
fn address<Stated: AsRef<Url> + FromStr<Err: fmt::Debug>>(stated: &Stated) -> Stated {
    let url = stated.as_ref();
    let withheld = url.query_pairs().filter(|(_, value)| !value.is_empty()).map(|(name, _)| name).collect::<Vec<_>>();
    let query = if withheld.is_empty() { String::new() } else { format!("?{}", Serializer::new(String::new()).extend_pairs(withheld.iter().map(|name| (name, "withheld"))).finish()) };
    format!("{}{}{query}", url.origin().ascii_serialization(), url.path()).parse().expect("an HTTP address")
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
    Backups => store;
    Change<Address, Value> => work, observed;
    CompatibleBucket => endpoint;
    Container<Keep, On, Image> where Keep, On, Image => env;
    Daemon<Keep, Scope, On> where Keep, Scope, On => env;
    Environment => machines, retire_machines, backup, ingress, telemetry, prometheus, containers, daemons;
    Exporter => endpoint;
    Ingress => certificates;
    Machine => capacity;
    Request<Address> => work, receipt;
    Retirement => capacity;
    Scrape => endpoint;
    Telemetry => endpoint, metrics, logs, traces;
    incus::Machine => endpoint, remote;
}

impl Disclose for Record<Address> {
    fn disclosed(self) -> Self {
        let Self { standing, latest } = self.redacted();
        Self { standing: standing.disclosed(), latest: latest.disclosed() }
    }
}

impl Disclose for Graph<Address, Value> {
    #[expect(clippy::expect_used, reason = "The changes of a graph keep their addresses and what each needs")]
    fn disclosed(self) -> Self { Self::try_from(self.into_iter().map(Disclose::disclosed).collect::<Vec<_>>()).expect("the changes of a graph") }
}

// --- [CHOICES]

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

impl Disclose for Store {
    fn disclosed(self) -> Self {
        match self {
            Self::Compatible(bucket) => Self::Compatible(bucket.disclosed()),
            store => store,
        }
    }
}

impl Disclose for PinnedImage {
    fn disclosed(self) -> Self { Self { credential: self.credential.map(|held| HostCredential { credential: Credential::Bearer(SecretString::default()), ..held }), ..self } }
}
