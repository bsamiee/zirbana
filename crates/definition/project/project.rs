use core::iter;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::generate::SchemaSettings;
use schemars::transform::RecursiveTransform;
use serde_json::Value;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::App;
use crate::app::source::{ImageRepository, RegistryConnection, RegistryHost};
use crate::decoding::read;
use crate::environment::{Environment, Scope};
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use crate::hosting::HostedService;
use crate::local::Local;
use crate::names::Name;
use crate::network::Mesh;
use crate::provider::Store;
use crate::provider::github::Delivery;
use crate::quantities::Duration;
use crate::reference::{Address, Kind, Origin, ResourceOptions, Segment};
use crate::resource::Request;
use crate::resource::postgres::check_settings;
use crate::schema::{Annotation, builder, omit_null, record};
use crate::telemetry::Telemetry;
use crate::{app, environment, hosting, local};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{}", Self::VERSION)]
pub struct Version;

impl Version {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

impl FromStr for Version {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        (s == Self::VERSION).then_some(Self).ok_or_else(|| InvalidValue::new(format!("`{}`, the schema this engine reads. Install the SDK and the engine of one version", Self::VERSION), s))
    }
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
    #[schemars(description = "Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each \
        machine for them.")]
    pub registries: BTreeMap<RegistryHost, RegistryConnection> = BTreeMap::new(),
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
    pub fn app(&self, name: &Name) -> Option<&App> { self.apps.iter().find(|held| held.id.name() == name) }

    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name() == name) }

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
        let own = environment.map_or_else(|| self.local.declarations().collect(), Environment::declarations);
        self.shared(environment).chain(own).collect()
    }

    fn shared<'document>(&'document self, environment: Option<&'document Environment>) -> impl Iterator<Item = Declaration<'document>> {
        let root = Site::from(Subject::Backend);
        let running = root.rows("apps", &self.apps).filter(move |(_, app)| environment.is_none_or(|environment| environment.runs(&app.id)));
        let apps = running.flat_map(|(at, app)| iter::once(Declaration::new(Address::from(&app.id), at).managed(&Origin::Create, &app.options)).chain(app.declarations()));
        apps.chain(root.rows("environments", &self.environments).map(|(at, held)| Declaration::new(Address::from(&held.id), at)))
    }

    #[must_use]
    pub fn renames(&self, environment: Option<&Environment>) -> Renames { Renames::new(&self.declarations(environment)) }

    fn check(&self) -> Vec<Refusal> {
        let root = Site::from(Subject::Backend);
        let apps = &index(self.apps.iter().map(|app| (&app.id, app)));
        let own = self.environments.iter().map(|environment| (Some(environment), environment.declarations()));
        let declared = iter::chain([(None, self.shared(None).collect()), (None, self.local.declarations().collect())], own).collect::<Vec<(_, Vec<_>)>>();
        let scopes = declared.iter().filter_map(|(environment, declarations)| Some(Scope::new(self, (*environment)?, apps, declarations))).collect_vec();
        local::check(&self.local, &self.apps)
            .into_iter()
            .chain(hosting::check_hosted(&root, &self.hosted))
            .chain(app::check(&self.apps))
            .chain(app::check_processes(&self.apps, &self.environments, apps))
            .chain(check_stores(self))
            .chain(check_servers(self))
            .chain(check_delivery(self))
            .chain(environment::check(&scopes, &self.apps))
            .chain(check_names(&declared))
            .chain(declared.iter().flat_map(|(_, declarations)| check_aliases(declarations)))
            .collect()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { read(bytes) }

    pub fn write_json(&self, destination: impl std::io::Write) -> serde_json::Result<()> { serde_json::to_writer(destination, self) }

    #[must_use]
    pub fn schema() -> schemars::Schema { SchemaSettings::draft2020_12().with_transform(RecursiveTransform(omit_null)).into_generator().into_root_schema_for::<Self>() }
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
    fn new(declarations: &[Declaration<'_>]) -> Self {
        let aliases = declarations.iter().flat_map(|declaration| declaration.aliases().iter().map(|former| (former, &declaration.address)));
        aliases.sorted_by_key(|(former, _)| former.segments().len()).fold(Self::default(), |mut renames, (former, current)| {
            let former = renames.beneath(former);
            renames.0.extend((former != *current).then(|| (former, current.clone())));
            renames
        })
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    #[must_use]
    pub fn current(&self, recorded: &Address) -> Address {
        let held = self.beneath(recorded);
        self.0.get(&held).cloned().unwrap_or(held)
    }

    pub fn moves(&self, recorded: &Address) -> impl Iterator<Item = (Address, Address)> {
        iter::successors(Some(recorded.clone()), Address::parent).filter_map(|part| {
            let current = self.0.get(&self.beneath(&part))?.clone();
            Some((part, current))
        })
    }

    #[must_use]
    pub fn rewritten(&self, recorded: Value) -> Value {
        let moved = |text: String| {
            let current = text.parse().ok().and_then(|address: Address| Some(self.current(&address)).filter(|current| *current != address));
            current.map_or(text, |current| current.to_string())
        };
        match recorded {
            Value::String(text) => Value::String(moved(text)),
            Value::Array(items) => items.into_iter().map(|item| self.rewritten(item)).collect(),
            Value::Object(fields) => fields.into_iter().map(|(field, held)| (moved(field.clone()), if field == "aliases" { held } else { self.rewritten(held) })).collect(),
            value => value,
        }
    }

    fn beneath(&self, address: &Address) -> Address { address.parent().and_then(|above| address.moved(&above, &self.current(&above))).unwrap_or_else(|| address.clone()) }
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
    let held = grouped::<_, _, Vec<_>>(rows.into_iter().map(|(key, value)| (key, [value])));
    held.into_iter().map(|(key, values)| (key, values.into_iter().exactly_one().ok())).collect()
}

pub(crate) fn cycles<T: NodeTrait>(edges: impl IntoIterator<Item = (T, T)>) -> BTreeSet<T> {
    let graph = DiGraphMap::<T, ()>::from_edges(edges);
    tarjan_scc(&graph).into_iter().filter(|group| group.len() > 1 || group.iter().any(|&node| graph.contains_edge(node, node))).flatten().collect()
}

fn check_stores(document: &Document) -> impl Iterator<Item = Refusal> {
    let at = Site::from(Subject::Backend).key("state");
    let unconditional = document.state.as_ref().filter(|state| !state.supports_conditional_writes());
    let unconditional = unconditional.map(|_| at.clone().refuse("Backblaze B2 lacks the conditional `PutObject` that remote state needs. It can hold backups"));
    let backups = document.environments.iter().filter_map(move |environment| {
        let backup = Site::from(&environment.id).keys(&["backup", "store"]);
        match &environment.backup.as_ref()?.store {
            Store::Postgres(_) => Some(backup.refuse("a PostgreSQL store holds state alone. Backups need object storage")),
            store if document.state.as_ref().is_some_and(|state| state.shares_bucket(store)) =>
                Some(Refusal { related: Box::new([at.clone()]), ..backup.refuse("the backend keeps its state in this bucket. Backups need another") }),
            _ => None,
        }
    });
    unconditional.into_iter().chain(backups)
}

fn check_servers(document: &Document) -> impl Iterator<Item = Refusal> {
    let local = (Site::from(Subject::Local).key("postgres"), &document.local.postgres);
    let servers = document.environments.iter().map(|environment| (Site::from(&environment.id).key("postgres"), &environment.postgres));
    let servers = iter::chain([local], servers).flat_map(|(at, settings)| check_settings(settings).map(move |(name, reason)| at.key(name).refuse(reason)));
    let databases = document.apps.iter().flat_map(|app| {
        let databases = app.resources.iter().filter_map(|(key, request)| if let Request::Postgres(database) = request { Some((key, database)) } else { None });
        databases.flat_map(|(key, database)| database.check(&app.request_site(key).key("postgres")))
    });
    servers.chain(databases)
}

fn check_delivery(document: &Document) -> impl Iterator<Item = Refusal> {
    let targets = document.delivery.iter().flat_map(Delivery::targets);
    let undeclared = targets.filter(move |(target, _)| document.environments.iter().all(|environment| environment.id != **target));
    undeclared.map(|(target, path)| Site::from(Subject::Backend).key("delivery").keys(path).refuse(format!("`{target}` is not declared")))
}

fn check_names(declared: &[(Option<&Environment>, Vec<Declaration<'_>>)]) -> Vec<Refusal> {
    let is_single = |address: &Address| matches!(address.segments(), [only] if !matches!(only, Segment::Bucket(_) | Segment::Queue(_) | Segment::Route(_) | Segment::Zone(_)));
    let names = declared.iter().flat_map(|(environment, declarations)| {
        let single = declarations.iter().filter(|declaration| is_single(&declaration.address));
        single.map(move |Declaration { address, at, .. }| {
            let within = environment.filter(|_| !address.kind().spans_environments()).map(|environment| &environment.id);
            ((within, address), at.clone())
        })
    });
    repeated(names.sorted_unstable().dedup(), |(_, address)| format!("`{address}` already names another {}", address.kind()))
}

fn check_aliases(declarations: &[Declaration<'_>]) -> Vec<Refusal> {
    let renames = Renames::new(declarations);
    let declared = declarations.iter().rev().map(|declaration| (&declaration.address, &declaration.at)).collect::<BTreeMap<_, _>>();
    let aliases = declarations.iter().flat_map(|declaration| declaration.at.rows("aliases", declaration.aliases()).map(move |(at, former)| (&declaration.address, former, at)));
    let (impossible, claims): (Vec<_>, Vec<_>) = aliases.partition_map(|(address, former, at)| match misnamed(address, former) {
        Some(reason) => Either::Left(at.refuse(reason)),
        None => Either::Right((renames.beneath(former), [(address, at)])),
    });
    let refused = grouped::<_, _, BTreeMap<_, _>>(claims).into_iter().flat_map(|(former, claimants)| match declared.get(&former) {
        Some(&live) => {
            let others = claimants.into_iter().filter(|(address, _)| **address != former);
            let refused = others.map(|(address, at)| {
                let reason = format!("`{former}` is declared beside `{address}`. Drop the alias if its rename was applied, or pass the name on in a later apply");
                Refusal { related: Box::new([live.clone()]), ..at.refuse(reason) }
            });
            refused.collect_vec()
        }
        None => {
            let names = claimants.keys().map(|address| format!("`{address}`")).join(" and ");
            repeated(claimants.into_values().map(|at| ((), at)), |()| format!("`{former}` is the former address of {names}. One declaration alone can take its place"))
        }
    });
    iter::chain(impossible, refused).collect()
}

fn misnamed(address: &Address, former: &Address) -> Option<String> {
    let form = |held: &Address| match held.segments() {
        [Segment::App(_), shared @ (Segment::Bucket(_) | Segment::Queue(_))] => vec![Kind::from(shared)],
        segments => segments.iter().map(Kind::from).collect(),
    };
    match address.kind() {
        Kind::Zone => Some("a zone is found by its domain, so another domain is another zone".to_owned()),
        _ if former == address => Some(format!("`{address}` is the address it has now")),
        kind => (form(former) != form(address)).then(|| format!("`{former}` is no address of the kind {kind}, which is written like `{address}`")),
    }
}
