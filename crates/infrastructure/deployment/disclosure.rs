use core::fmt;
use std::collections::BTreeMap;

use secrecy::SecretBox;
use secrecy::zeroize::Zeroize;
use serde::Serialize;
use url::Url;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::{Backups, Environment};
use zirbana::network::{Endpoint, HttpsEndpoint};
use zirbana::provider::{CompatibleBucket, DatabaseUrl, Store};
use zirbana::route::{Acme, Ingress};
use zirbana::telemetry::Scrape;
use zirbana_accounts::ProviderError;
use zirbana_docker::DockerError;
use zirbana_docker::statistics::SampleError;
use zirbana_machine::MachineError;
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_registry::PinnedImage;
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

printed_as_errors! { AccountError, DeliveryError, DeploymentError, DockerError, MachineError, PlanError, PostgresError, ProviderError, SampleError, ScrapeError, ValkeyError }

pub trait Disclose {
    #[must_use]
    fn disclosed(self) -> Self;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Deref, derive_more::Display)]
#[serde(transparent)]
pub struct Withheld<T>(T);

impl<T> Printable for Withheld<T> {}

impl<T: Disclose> From<T> for Withheld<T> {
    fn from(value: T) -> Self { Self(value.disclosed()) }
}

#[derive(Default)]
pub struct Kept<T>(pub(crate) T);

impl<T> Printable for Kept<T> {}

impl<T> fmt::Debug for Kept<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str("Kept") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Disclose> Disclose for Option<T> {
    fn disclosed(self) -> Self { self.map(Disclose::disclosed) }
}

// --- [DEFINITION]

impl<Keep, On, Image> Disclose for Container<Keep, On, Image> {
    fn disclosed(self) -> Self { Self { env: named(self.env), ..self } }
}

impl<Keep, Scope, On> Disclose for Daemon<Keep, Scope, On> {
    fn disclosed(self) -> Self { Self { env: named(self.env), ..self } }
}

impl Disclose for Endpoint {
    fn disclosed(self) -> Self { address(self.as_ref()).parse().unwrap_or(self) }
}

impl Disclose for HttpsEndpoint {
    fn disclosed(self) -> Self { address(self.as_ref()).parse().unwrap_or(self) }
}

impl Disclose for Ingress {
    fn disclosed(self) -> Self { Self { certificates: self.certificates.map(|acme| Acme { directory: acme.directory.disclosed(), ..acme }), ..self } }
}

impl Disclose for PinnedImage {
    fn disclosed(self) -> Self { Self { credential: None, ..self } }
}

impl Disclose for Store {
    fn disclosed(self) -> Self {
        match self {
            Self::Compatible(bucket) => Self::Compatible(CompatibleBucket { endpoint: bucket.endpoint.disclosed(), ..bucket }),
            store => store,
        }
    }
}

impl Disclose for Scrape {
    fn disclosed(self) -> Self { Self { endpoint: self.endpoint.disclosed(), ..self } }
}

impl Disclose for Environment {
    fn disclosed(self) -> Self {
        let Self { containers, daemons, prometheus, backup, ingress, .. } = self.clone();
        Self {
            containers: containers.into_iter().map(Disclose::disclosed).collect(),
            daemons: daemons.into_iter().map(Disclose::disclosed).collect(),
            prometheus: prometheus.into_iter().map(Disclose::disclosed).collect(),
            backup: backup.disclosed(),
            ingress: ingress.disclosed(),
            ..self
        }
    }
}

impl Disclose for Backups {
    fn disclosed(self) -> Self { Self { store: self.store.disclosed(), ..self } }
}

fn address(url: &Url) -> String { format!("{}{}", url.origin().ascii_serialization(), url.path()) }

fn named<Variable: Ord>(variables: BTreeMap<Variable, String>) -> BTreeMap<Variable, String> { variables.into_keys().map(|name| (name, "<withheld>".to_owned())).collect() }
