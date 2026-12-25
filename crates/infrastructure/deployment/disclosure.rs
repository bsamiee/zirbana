use core::fmt;
use std::collections::BTreeMap;

use secrecy::SecretBox;
use secrecy::zeroize::Zeroize;
use serde::Serialize;
use url::Url;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::Backups;
use zirbana::network::{Endpoint, HttpsEndpoint};
use zirbana::provider::{CompatibleBucket, DatabaseUrl, Store};
use zirbana_accounts::ProviderError;
use zirbana_placement::PlanError;
use zirbana_telemetry::prometheus::ScrapeError;

use crate::DeploymentError;
use crate::record;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub auto trait Printable {}

impl<Held: Zeroize + ?Sized> !Printable for SecretBox<Held> {}

impl !Printable for DatabaseUrl {}

impl !Printable for Endpoint {}

impl !Printable for HttpsEndpoint {}

impl<Keep, On, Image> !Printable for Container<Keep, On, Image> {}

impl<Keep, Scope, On> !Printable for Daemon<Keep, Scope, On> {}

impl Printable for DeploymentError {}

impl Printable for PlanError {}

impl Printable for ProviderError {}

impl Printable for ScrapeError {}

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
    fn disclosed(self) -> Self {
        let mut shown = Url::clone(self.as_ref());
        shown.set_query(None);
        shown.set_fragment(None);
        let is_shown = shown.set_username("").and_then(|()| shown.set_password(None)).is_ok();
        shown.as_str().parse().ok().filter(|_| is_shown).unwrap_or(self)
    }
}

impl Disclose for Store {
    fn disclosed(self) -> Self {
        match self {
            Self::Compatible(bucket) => Self::Compatible(CompatibleBucket { endpoint: bucket.endpoint.disclosed(), ..bucket }),
            store => store,
        }
    }
}

impl Disclose for Backups {
    fn disclosed(self) -> Self { Self { store: self.store.disclosed(), ..self } }
}

fn named<Variable: Ord>(variables: BTreeMap<Variable, String>) -> BTreeMap<Variable, String> { variables.into_keys().map(|name| (name, "<withheld>".to_owned())).collect() }

// --- [STATE]

impl Disclose for Snapshot {
    fn disclosed(self) -> Self {
        let instances = self.services.instances.into_iter().map(|(name, held)| (name, record::Instance { secrets: BTreeMap::new(), shares: BTreeMap::new(), ..held }));
        let (services, records) = (record::Record { instances: instances.collect() }, self.records.into_iter().map(|(address, record)| (address, record.redacted())).collect());
        Self { records, services, declared: None, release_key: None, ..self }
    }
}
