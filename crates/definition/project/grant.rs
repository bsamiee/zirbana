use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::environment::Scope;
use crate::errors::{InvalidValue, Refusal, repeated};
use crate::names::Key;
use crate::overrides::Binding;
use crate::reference::{Address, EnvironmentAddress, Id, Kind, ProcessReference, Segment};
use crate::resource::connection::{Encoding, Interface, Property};
use crate::route::Visibility;
use crate::schema::{Annotation, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Object of this environment that environments of other backends can use. Each gets a login of its own.", transform = builder(&["from"]))]
pub struct Grant {
    #[schemars(description = "Database, cache, key-value store or bucket of an app, a shared bucket, or a process, container or machine.")]
    #[schemars(transform = Annotation::Reference(vec!["resource", "process", "container", "machine"]))]
    pub from: Address,
    #[schemars(description = "Environments that can use it, as `<backend>/<environment>`.")]
    pub to: BTreeSet<EnvironmentAddress>,
    #[schemars(description = "What they can do with the data. Defaults to `read`.")]
    pub access: Access = Access::Read,
    #[schemars(description = "Fields they can read. Omit to grant the whole connection, which a request of another backend needs. A process or container gives \
        its `publicUrl`, a machine its `host`.")]
    pub fields: BTreeSet<Property> = BTreeSet::new(),
}

#[words(Default)]
pub enum Access {
    #[default]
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

impl Grant {
    #[must_use]
    pub fn terms(&self) -> Terms {
        let kind = self.from.kind();
        let granted = offered(kind).iter().filter(|field| self.fields.is_empty() || self.fields.contains(field));
        Terms { access: self.access, fields: granted.filter_map(|&field| Some((field, Encoding::of(kind, field)?))).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn offered(kind: Kind) -> &'static [Property] {
    match kind {
        Kind::Database => Interface::RelationalDatabase.properties(),
        Kind::Bucket => Interface::ObjectStorage.properties(),
        Kind::Cache => Interface::Cache.properties(),
        Kind::Kv => Interface::KeyValue.properties(),
        Kind::Process | Kind::Container => &[Property::PublicUrl],
        Kind::Machine => &[Property::Host],
        _ => &[],
    }
}

fn check_object(scope: &Scope<'_>, from: &Address) -> Result<(), String> {
    let Scope { environment, running, routes, .. } = scope;
    let is_foreign = |app: &App, key: &Key| matches!(scope.evaluation.view.binding(app, key), Some((_, Binding::Granted(_) | Binding::Endpoint(_))));
    let requested = || {
        let requests = running.iter().flat_map(|app| app.resources.iter().filter(move |(key, request)| request.address(&app.id, key) == *from).map(move |(key, _)| is_foreign(app, key)));
        match requests.reduce(|one, other| one || other) {
            None => Err(format!("no app of `{}` requests `{from}`", environment.id)),
            Some(true) => Err(format!("`{from}` is bound to an object elsewhere. Whoever owns that object can grant it")),
            Some(false) => Ok(()),
        }
    };
    let published = || {
        let answering = routes.iter().filter(|(_, held)| held.route.visibility == Visibility::Public && held.route.target.declared() == Some(from));
        match answering.map(|(_, held)| format!("`{}`", held.address.fqdn)).collect_vec().as_slice() {
            [_] => Ok(()),
            [] => Err(format!("a grant gives the public URL of `{from}`, which no public route reaches")),
            several => Err(format!("a grant gives one public URL, and `{from}` answers at {}", several.iter().join(" and "))),
        }
    };
    let reason = |invalid: InvalidValue| invalid.to_string();
    match from.segments() {
        [Segment::App(name), Segment::Database(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Bucket(_)] => scope.app(&Id::try_from(name.clone()).map_err(reason)?).and_then(|_| requested()),
        [Segment::Bucket(_)] => requested(),
        [Segment::App(_), Segment::Process(_)] => scope.process(&ProcessReference::try_from(from).map_err(reason)?).and_then(|_| published()),
        [Segment::Container(_)] => scope.absent(from.clone()).map_or_else(published, Err),
        [Segment::Machine(_)] => scope.absent(from.clone()).map_or(Ok(()), Err),
        _ => Err(format!("a grant covers a database, cache, key-value store, bucket, process, container or machine, and `{from}` is none")),
    }
}

pub(crate) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { document, environment, site, .. } = scope;
    let rows = site.rows("grants", &environment.grants);
    let own = EnvironmentAddress { backend: document.backend.clone(), environment: environment.id.clone() };
    let refused = rows.clone().flat_map(|(at, Grant { from, to, access, fields })| {
        let (kind, offer) = (from.kind(), offered(from.kind()));
        let ungranted =
            fields.iter().filter(|field| !offer.is_empty() && !offer.contains(field)).map(|field| at.key("fields").refuse(format!("a grant of the kind {kind} gives no `{}`", field.member())));
        let unwritable = (*access == Access::Write && matches!(kind, Kind::Process | Kind::Container | Kind::Machine))
            .then(|| at.key("access").refuse(format!("a grant of the kind {kind} gives an address and no data to change")));
        let unnamed = [to.is_empty().then(|| "names no environment".to_owned()), to.contains(&own).then(|| format!("`{own}` owns it"))];
        let unnamed = unnamed.into_iter().flatten().map(|reason| at.key("to").refuse(reason));
        check_object(scope, from).err().map(|reason| at.key("from").refuse(reason)).into_iter().chain(ungranted).chain(unwritable).chain(unnamed).collect_vec()
    });
    let twice = rows.flat_map(|(at, Grant { from, to, .. })| to.iter().map(move |consumer| ((from, consumer), at.key("to"))));
    refused.chain(repeated(twice, |(from, consumer)| format!("another grant already gives `{from}` to `{consumer}`"))).collect()
}
