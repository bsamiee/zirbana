use core::error::Error;
use core::fmt;
use std::collections::BTreeMap;

use secrecy::SecretString;
use serde::Serialize;
use url::Url;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::Backups;
use zirbana::network::{Endpoint, HttpsEndpoint};
use zirbana::provider::{CompatibleBucket, DatabaseUrl, Store};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::record::{Record, Request};

use crate::DeploymentError;
use crate::record;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub auto trait Printable {}

impl !Printable for SecretString {}

impl !Printable for DatabaseUrl {}

impl !Printable for Endpoint {}

impl !Printable for HttpsEndpoint {}

impl<Keep, On, Image> !Printable for Container<Keep, On, Image> {}

impl<Keep, Scope, On> !Printable for Daemon<Keep, Scope, On> {}

impl Printable for DeploymentError {}

impl Printable for dyn Error + Send + Sync {}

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

impl Disclose for Backups {
    fn disclosed(self) -> Self {
        let store = match self.store {
            Store::Compatible(bucket) => Store::Compatible(CompatibleBucket { endpoint: bucket.endpoint.disclosed(), ..bucket }),
            store => store,
        };
        Self { store, ..self }
    }
}

fn named<Variable: Ord>(variables: BTreeMap<Variable, String>) -> BTreeMap<Variable, String> { variables.into_keys().map(|name| (name, "<withheld>".to_owned())).collect() }

// --- [STATE]

impl Disclose for Outputs {
    fn disclosed(self) -> Self { Self { secrets: BTreeMap::new(), ..self } }
}

impl<Address> Disclose for Request<Address> {
    fn disclosed(self) -> Self { Self { inputs: self.inputs.disclosed(), outcome: self.outcome.map(|outcome| outcome.map(Disclose::disclosed)), ..self } }
}

impl<Address> Disclose for Record<Address> {
    fn disclosed(self) -> Self { Self { standing: self.standing.map(Disclose::disclosed), latest: self.latest.map(Disclose::disclosed) } }
}

impl Disclose for Snapshot {
    fn disclosed(self) -> Self {
        let instances = self.services.instances.into_iter().map(|(name, held)| (name, record::Instance { secrets: BTreeMap::new(), shares: BTreeMap::new(), ..held }));
        let (services, records) = (record::Record { instances: instances.collect() }, self.records.into_iter().map(|(address, record)| (address, record.disclosed())).collect());
        Self { records, services, declared: None, release_key: None, ..self }
    }
}
