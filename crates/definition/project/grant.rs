use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use strum::VariantArray;

use crate::errors::{Refusal, Site};
use crate::reference::{Address, EnvironmentAddress, Kind};
use crate::resource::connection::{Encoding, Interface, Property};
use crate::schema::{Annotation, Outputs, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Object of this environment that environments of other backends can use. Each gets a login of its own.", transform = builder(&["from"]))]
pub struct Grant {
    #[schemars(description = "Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.")]
    #[schemars(transform = Annotation::Reference(vec!["resource", "process", "container", "machine"]))]
    pub from: Address,
    #[schemars(with = "BTreeSet<EnvironmentAddress>", length(min = 1), description = "Environments that can use it, as `<backend>/<environment>`.")]
    pub to: NEBTreeSet<EnvironmentAddress>,
    #[schemars(description = "What they can do with the data. Defaults to `read`.")]
    pub access: Access = Access::Read,
    #[schemars(description = "Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives \
        its `publicUrl`, a machine its `host`.")]
    pub fields: BTreeSet<Property> = BTreeSet::new(),
}

#[words]
pub enum Access {
    #[schemars(description = "Read the data.")]
    Read,
    #[schemars(description = "Read and change the data.")]
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    pub access: Access,
    pub fields: BTreeMap<Property, Encoding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownSince {
    Definition,
    Order,
    Login,
}

struct Offer {
    fields: &'static [Property],
    known: KnownSince,
}

impl KnownSince {
    #[must_use]
    pub fn of(kind: Kind) -> Option<Self> { offered(kind).map(|offer| offer.known) }
}

impl Grant {
    #[must_use]
    pub fn terms(&self) -> Terms {
        let kind = self.from.kind();
        let granted = offered(kind).into_iter().flat_map(|offer| offer.fields).filter(|field| self.fields.is_empty() || self.fields.contains(field));
        Terms { access: self.access, fields: granted.filter_map(|&field| Some((field, Encoding::of(kind, field)?))).collect() }
    }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let Self { from, access, fields, .. } = self;
        let kind = from.kind();
        let Some(offer) = offered(kind) else { return Vec::new() };
        let ungranted = fields.iter().filter(|field| !offer.fields.contains(field)).map(|field| format!("a grant of the kind {kind} gives no `{}`", field.member()));
        let ungranted = ungranted.map(|reason| at.key("fields").refuse(reason));
        let is_unwritable = *access == Access::Write && offer.known != KnownSince::Login;
        let unwritable = is_unwritable.then(|| at.key("access").refuse(format!("a grant of the kind {kind} gives an address and no data to change")));
        ungranted.chain(unwritable).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn offered(kind: Kind) -> Option<Offer> {
    Some(match kind {
        Kind::Database => Offer { fields: Interface::RelationalDatabase.properties(), known: KnownSince::Login },
        Kind::Bucket => Offer { fields: Interface::ObjectStorage.properties(), known: KnownSince::Login },
        Kind::Cache => Offer { fields: Interface::Cache.properties(), known: KnownSince::Login },
        Kind::Kv => Offer { fields: Interface::KeyValue.properties(), known: KnownSince::Login },
        Kind::Process | Kind::Container => Offer { fields: &[Property::PublicUrl], known: KnownSince::Definition },
        Kind::Machine => Offer { fields: &[Property::Host], known: KnownSince::Order },
        _ => return None,
    })
}

pub(crate) fn recorded() -> Annotation<'static> {
    let granted = Kind::VARIANTS.iter().filter_map(|&kind| Some((kind, offered(kind)?.fields)));
    let outputs = |kind: Kind, fields: &[Property]| Outputs { segment: kind.to_string(), fields: fields.iter().filter_map(|&field| Some((field.member(), Encoding::of(kind, field)?))).collect() };
    Annotation::Recorded {
        module: "granted",
        bound: granted.clone().filter(|(kind, _)| Interface::VARIANTS.iter().any(|interface| interface.segment() == Some(*kind))).map(|(kind, _)| kind.to_string()).collect(),
        kinds: granted.map(|(kind, fields)| (kind.to_string(), outputs(kind, fields))).collect(),
    }
}
