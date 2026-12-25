use core::iter;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::generate::SchemaSettings;
use serde_json::Value;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::App;
use crate::app::source::ImageRepository;
use crate::decoding::read;
use crate::environment::{Environment, Local};
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use crate::hosting::HostedService;
use crate::names::Name;
use crate::network::Mesh;
use crate::provider::Store;
use crate::provider::github::Delivery;
use crate::quantities::Duration;
use crate::reference::{Address, Kind, Origin, ResourceOptions};
use crate::resource::Request;
use crate::resource::postgres::{InvalidSetting, check_settings};
use crate::schema::{Annotation, OmitNull, builder, record};
use crate::telemetry::Telemetry;
use crate::{app, environment, hosting};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{}", Self::VERSION)]
pub struct Version;

impl Version {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

impl FromStr for Version {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == Self::VERSION).then_some(Self).ok_or_else(|| InvalidValue::new(format!("the schema of this engine, `{}`", Self::VERSION), s)) }
}

#[record]
#[schemars(description = "Backend definition containing apps, environments, and defaults shared across deployments.", rename = "Backend", transform = builder(&["backend"]))]
pub struct Document {
    #[schemars(description = "Definition schema version emitted by the SDK.", with = "String", transform = Annotation::Version)]
    pub schema: Version,
    #[schemars(description = "Backend name used to identify its deployments and resources.")]
    pub backend: Name,
    #[schemars(description = "Private connectivity shared across machines and CI.")]
    pub network: Option<Mesh> = None,
    #[schemars(description = "Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.")]
    pub state: Option<Store> = None,
    #[schemars(description = "Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Default hosted services by resource category. Named environments can override individual categories.")]
    pub hosted: Vec<HostedService> = Vec::new(),
    #[schemars(description = "Configuration for running the backend on the development computer.")]
    pub local: Local = Local { .. },
    #[schemars(description = "Apps defined in this backend. Named environments run every app by default.")]
    pub apps: Vec<App> = Vec::new(),
    #[schemars(description = "Named deployment environments, such as staging and production.")]
    pub environments: Vec<Environment> = Vec::new(),
    #[schemars(description = "How a code host promotes revisions and manages previews for this backend.")]
    pub delivery: Option<Delivery> = None,
    #[schemars(description = "Default OpenTelemetry export destination for application processes.")]
    pub telemetry: Option<Telemetry> = None,
    #[schemars(description = "Maximum duration of an engine operation, measured from command start. Omit to use the caller's deadlines and cancellation.")]
    pub timeout: Option<Duration> = None,
}

impl Document {
    #[must_use]
    pub const fn new(backend: Name) -> Self { Self { schema: Version, backend, .. } }

    #[must_use]
    pub fn app(&self, name: &Name) -> Option<&App> { self.apps.iter().filter(|held| held.id.name() == name).at_most_one().ok().flatten() }

    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().filter(|held| held.id.name() == name).at_most_one().ok().flatten() }

    pub fn compile(self) -> Result<Project, DocumentError> {
        match NEVec::try_from_vec(self.check()) {
            Some(refusals) => Err(DocumentError::Rules { document: Box::new(self), refusals }),
            None => Ok(Project(self)),
        }
    }

    #[must_use]
    pub fn registry<'document>(&'document self, environment: &'document Environment) -> Option<&'document ImageRepository> { environment.registry.as_ref().or(self.registry.as_ref()) }

    #[must_use]
    pub fn declarations<'document>(&'document self, environment: Option<&'document Environment>) -> Vec<Declaration<'document>> {
        let root = &Site::from(Subject::Backend);
        let running = root.rows("apps", &self.apps).filter(|(_, app)| environment.is_none_or(|environment| environment.runs(&app.id)));
        let apps = running.flat_map(|(at, app)| iter::once(Declaration::new(Address::from(&app.id), at).managed(&Origin::Create, &app.options)).chain(app.declarations()));
        let environments = root.rows("environments", &self.environments).map(|(at, held)| Declaration::new(Address::from(&held.id), at));
        let local = environment.is_none().then(|| self.local.declarations());
        apps.chain(environments).chain(local.into_iter().flatten()).chain(environment.into_iter().flat_map(Environment::declarations)).collect()
    }

    #[must_use]
    pub fn renames(&self, environment: Option<&Environment>) -> Renames {
        Renames(self.declarations(environment).into_iter().flat_map(|declaration| declaration.aliases().iter().map(|former| (former.clone(), declaration.address.clone())).collect_vec()).collect())
    }

    fn check(&self) -> Vec<Refusal> {
        let root = Site::from(Subject::Backend);
        let apps = &index(self.apps.iter().map(|app| (&app.id, app)));
        let backups = || self.environments.iter().filter_map(|environment| Some((Site::from(&environment.id).keys(&["backup", "store"]), &environment.backup.as_ref()?.store)));
        let state = self.state.iter().flat_map(|store| {
            let stated = root.key("state");
            let unconditional = (!store.supports_conditional_writes()).then(|| stated.clone().refuse("Backblaze B2 lacks the conditional PutObject remote state needs"));
            let shared = backups().filter(|(_, backup)| backup.location() == store.location());
            unconditional.into_iter().chain(shared.map(move |(at, _)| Refusal { related: Box::new([stated.clone()]), ..at.refuse("backups need a bucket apart from the backend's state") }))
        });
        let relational = backups().filter(|(_, store)| matches!(store, Store::Postgres(_))).map(|(at, _)| at.refuse("backups need object storage"));
        let databases = self.apps.iter().flat_map(|app| {
            app.resources.iter().filter_map(move |(key, request)| match request {
                Request::Postgres(database) => Some((app.request_site(key).keys(&["postgres", "settings"]), &database.settings)),
                _ => None,
            })
        });
        let servers = self.environments.iter().map(|environment| (Site::from(&environment.id).key("postgres"), &environment.postgres));
        let configured = iter::once((Site::from(Subject::Local).key("postgres"), &self.local.postgres)).chain(servers).chain(databases);
        let settings = configured.flat_map(|(at, settings)| check_settings(settings).map(move |InvalidSetting { name, reason }| at.key(&name).refuse(reason)));
        let undelivered = self
            .delivery
            .iter()
            .flat_map(Delivery::targets)
            .filter(|(target, _)| self.environments.iter().all(|environment| environment.id != **target))
            .map(|(target, path)| path.iter().fold(root.key("delivery"), |at, key| at.key(*key)).refuse(format!("`{target}` is not declared")));
        let scopes = iter::chain([None], self.environments.iter().map(Some)).map(|scope| (scope, self.declarations(scope))).collect::<Vec<_>>();
        let unique = |address: &Address| address.parent().is_none() && !matches!(address.kind(), Kind::Bucket | Kind::Queue | Kind::Route | Kind::Zone);
        let stated = scopes.iter().flat_map(|(scope, declarations)| {
            let stated = declarations.iter().filter(|declaration| unique(&declaration.address));
            stated.map(|Declaration { address, at, .. }| ((scope.filter(|_| !address.kind().spans_environments()).map(|scope| &scope.id), address), at.clone()))
        });
        let stated = repeated(stated.sorted_unstable().dedup(), |(_, address)| format!("`{address}` is stated more than once"));
        let renamed = scopes.iter().flat_map(|(_, declarations)| check_aliases(declarations)).collect::<BTreeSet<_>>();
        environment::check_workloads(&Site::from(Subject::Local), &self.local.containers, &self.local.daemons)
            .chain(hosting::check_local(&self.local.instances, &self.apps))
            .chain(hosting::check_services(&root, &self.hosted, &[]))
            .chain(hosting::check_services(&Site::from(Subject::Local), &[], &self.local.self_hosted))
            .chain(app::check(&self.apps))
            .chain(app::check_processes(&self.apps, &self.environments, apps))
            .chain(state)
            .chain(relational)
            .chain(settings)
            .chain(undelivered)
            .chain(environment::check(self, apps))
            .chain(stated)
            .chain(renamed)
            .collect()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { read(bytes) }

    pub fn write_json(&self, destination: impl std::io::Write) -> serde_json::Result<()> { serde_json::to_writer(destination, self) }

    #[must_use]
    pub fn schema() -> schemars::Schema { SchemaSettings::draft2020_12().with_transform(OmitNull).into_generator().into_root_schema_for::<Self>() }
}

#[derive(Debug)]
pub struct Project(Document);

impl Project {
    pub fn from_json(bytes: &[u8]) -> Result<Self, DocumentError> { Document::decode(bytes)?.compile() }

    #[must_use]
    pub const fn document(&self) -> &Document { &self.0 }

    #[must_use]
    pub fn into_document(self) -> Document { self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration<'document> {
    pub address: Address,
    pub at: Site,
    pub options: Option<&'document ResourceOptions>,
    pub origin: &'document Origin,
}

impl<'document> Declaration<'document> {
    pub(crate) const fn new(address: Address, at: Site) -> Self { Self { address, at, options: None, origin: &Origin::Create } }

    pub(crate) fn managed(self, origin: &'document Origin, options: &'document ResourceOptions) -> Self { Self { options: Some(options), origin, ..self } }

    #[must_use]
    pub fn aliases(&self) -> &'document [Address] { self.options.map_or(&[], |options| &options.aliases) }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.options.is_some_and(|options| options.protect) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Renames(BTreeMap<Address, Address>);

impl Renames {
    pub fn iter(&self) -> impl Iterator<Item = (&Address, &Address)> { self.0.iter() }

    #[must_use]
    pub fn current(&self, recorded: &Address) -> Address {
        let moved = |held: &Address| {
            let (former, current) = self.0.iter().filter(|(former, _)| former.contains(held)).max_by_key(|(former, _)| former.segments().len())?;
            held.moved(former, current)
        };
        iter::successors(Some(recorded.clone()), moved).last().unwrap_or_else(|| recorded.clone())
    }

    #[must_use]
    pub fn rewritten(&self, recorded: Value) -> Value {
        let moved = |text: String| text.parse::<Address>().ok().filter(|address| self.current(address) != *address).map_or(text, |address| self.current(&address).to_string());
        match recorded {
            Value::String(text) => Value::String(moved(text)),
            Value::Array(items) => items.into_iter().map(|item| self.rewritten(item)).collect(),
            Value::Object(fields) => fields.into_iter().map(|(field, held)| (moved(field.clone()), if field == "aliases" { held } else { self.rewritten(held) })).collect(),
            value => value,
        }
    }
}

#[derive(derive_more::Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("{}", refusals.iter().format("\n"))]
    #[debug("{}", refusals.iter().format("\n"))]
    Rules { document: Box<Document>, refusals: NEVec<Refusal> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn index<'document, K: Ord, T>(rows: impl IntoIterator<Item = (&'document K, &'document T)>) -> BTreeMap<&'document K, Option<&'document T>> {
    rows.into_iter().fold(BTreeMap::new(), |mut held, (key, value)| {
        held.entry(key).and_modify(|repeated| *repeated = None).or_insert(Some(value));
        held
    })
}

fn check_aliases(declarations: &[Declaration<'_>]) -> Vec<Refusal> {
    let declared = declarations.iter().rev().map(|declaration| (&declaration.address, declaration)).collect::<BTreeMap<_, _>>();
    let aliases = || declarations.iter().flat_map(|declaration| declaration.aliases().iter().enumerate().map(move |(index, former)| (former, declaration, declaration.at.key("aliases").index(index))));
    let single = aliases().filter_map(|(former, Declaration { address, .. }, at)| match declared.get(former) {
        Some(live) if live.address == *address => Some(at.refuse(format!("`{address}` lists its own address"))),
        Some(live) => {
            let reason = match live.aliases() {
                [] => format!("`{former}` is still declared, so `{address}` cannot take its place"),
                [earlier, ..] => format!("`{address}` was `{former}`, which was `{earlier}` and is still declared. Give one declaration every former address"),
            };
            Some(Refusal { related: Box::new([live.at.clone()]), ..at.refuse(reason) })
        }
        None if address.kind() == Kind::Zone => Some(at.refuse("a zone's domain is its identity")),
        None => (former.kind() != address.kind()).then(|| at.refuse(format!("`{former}` was no {}", address.kind()))),
    });
    let implied = aliases().filter_map(|(former, declaration, at)| {
        let moved = aliases().filter(|(above, ..)| *above != former).find_map(|(above, parent, _)| declared.get(&former.moved(above, &parent.address)?).copied())?;
        (moved.address != declaration.address).then(|| (former, [(&moved.address, moved.at.clone()), (&declaration.address, at)]))
    });
    let explicit = aliases().map(|(former, declaration, at)| (former, [(&declaration.address, at)]));
    let claims = grouped::<_, _, BTreeMap<_, _>>(explicit.map(|(former, claim)| (former, claim.to_vec())).chain(implied.map(|(former, claims)| (former, claims.to_vec()))));
    let contested = claims.into_iter().filter(|(_, claims)| claims.len() > 1).flat_map(|(former, claims)| {
        let reason = format!("`{former}` is the former address of {}", claims.keys().format_with(" and ", |address, write| write(&format_args!("`{address}`"))));
        repeated(claims.into_values().map(|at| ((), at)), move |()| reason.clone())
    });
    single.chain(contested).collect()
}

pub(crate) fn cycles<T: NodeTrait>(edges: impl IntoIterator<Item = (T, T)>) -> BTreeSet<T> {
    let graph = DiGraphMap::<T, ()>::from_edges(edges);
    tarjan_scc(&graph).into_iter().filter(|group| group.len() > 1 || group.iter().any(|&node| graph.contains_edge(node, node))).flatten().collect()
}
