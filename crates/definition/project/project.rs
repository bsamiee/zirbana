use core::{fmt, iter, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::{generate::SchemaSettings, transform::RecursiveTransform};
use serde_json::Value;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::App;
use crate::app::source::{ImageRepository, RegistryConnection, RegistryHost};
use crate::decoding::read;
use crate::environment::{Environment, Scope};
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use crate::reference::{Address, Kind, Origin, ResourceOptions, Segment};
use crate::schema::{Annotation, builder, omit_null, record};
use crate::{app, environment, hosting, local, telemetry::Telemetry};
use crate::{hosting::HostedService, local::Local, names::Name, network::Mesh, provider::Store, provider::github::Delivery, quantities::Duration};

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
        let apps = &DeclarationIndex::new(&self.apps, |app| &app.id);
        let own = self.environments.iter().map(|environment| (Some(environment), environment.declarations()));
        let declared = iter::chain([(None, self.shared(None).collect()), (None, self.local.declarations().collect())], own).collect::<Vec<(_, Vec<_>)>>();
        let scopes = declared.iter().filter_map(|(environment, declarations)| Some(Scope::new(self, (*environment)?, apps, declarations))).collect_vec();

        let unconditional = self.state.as_ref().is_some_and(|state| !state.supports_conditional_writes());
        let environments = DeclarationIndex::new(&self.environments, |environment| &environment.id);
        let targets = self.delivery.iter().flat_map(Delivery::targets);
        let undeclared = targets.filter_map(|(target, path)| Some(root.key("delivery").keys(path).refuse(environments.find(target).err()?)));
        local::check(self, apps)
            .into_iter()
            .chain(hosting::check_hosted(&root, &self.hosted))
            .chain(app::check(self, apps))
            .chain(unconditional.then(|| root.key("state").refuse("Backblaze B2 lacks the conditional `PutObject` that remote state needs. It can hold backups")))
            .chain(undeclared)
            .chain(environment::check(&scopes))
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
        let mut renames = Self::default();
        for (former, current) in aliases.sorted_by_key(|(former, _)| former.segments().len()) {
            let former = renames.rewrite_ancestors(former);
            renames.0.extend((former != *current).then(|| (former, current.clone())));
        }
        renames
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    #[must_use]
    pub fn current(&self, recorded: &Address) -> Address {
        let relocated = self.rewrite_ancestors(recorded);
        self.0.get(&relocated).cloned().unwrap_or(relocated)
    }

    pub fn moves(&self, recorded: &Address) -> impl Iterator<Item = (Address, Address)> {
        iter::successors(Some(recorded.clone()), Address::parent).filter_map(|part| {
            let current = self.0.get(&self.rewrite_ancestors(&part))?.clone();
            Some((part, current))
        })
    }

    #[must_use]
    pub fn rewritten(&self, recorded: Value) -> Value {
        let rewrite_address = |text: String| {
            let current = text.parse().ok().and_then(|address: Address| Some(self.current(&address)).filter(|current| *current != address));
            current.map_or(text, |current| current.to_string())
        };
        match recorded {
            Value::String(text) => Value::String(rewrite_address(text)),
            Value::Array(items) => items.into_iter().map(|item| self.rewritten(item)).collect(),
            Value::Object(fields) => fields
                .into_iter()
                .map(|(field, value)| {
                    let rewritten = match field.as_str() {
                        "aliases" => value,
                        _ => self.rewritten(value),
                    };
                    (rewrite_address(field), rewritten)
                })
                .collect(),
            value => value,
        }
    }

    fn rewrite_ancestors(&self, address: &Address) -> Address { address.parent().and_then(|parent| address.moved(&parent, &self.current(&parent))).unwrap_or_else(|| address.clone()) }
}

#[derive(Debug)]
pub(crate) struct DeclarationIndex<'document, K, T>(BTreeMap<&'document K, Option<&'document T>>);

impl<'document, K: Ord + fmt::Display, T> DeclarationIndex<'document, K, T> {
    pub(crate) fn new(rows: &'document [T], identity: impl Fn(&'document T) -> &'document K) -> Self {
        let mut declarations = BTreeMap::new();
        for row in rows {
            declarations.entry(identity(row)).and_modify(|entry| *entry = None).or_insert(Some(row));
        }
        Self(declarations)
    }

    pub(crate) fn find(&self, key: &K) -> Result<Option<&'document T>, String> { self.0.get(key).copied().ok_or_else(|| format!("`{key}` is not declared")) }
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

pub(crate) fn cycles<T: NodeTrait>(edges: impl IntoIterator<Item = (T, T)>) -> BTreeSet<T> {
    let graph = DiGraphMap::<T, ()>::from_edges(edges);
    tarjan_scc(&graph).into_iter().filter(|group| group.len() > 1 || group.iter().any(|&node| graph.contains_edge(node, node))).flatten().collect()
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
    let (invalid, claims): (Vec<_>, Vec<_>) = aliases.partition_map(|(address, former, at)| match invalid_alias(address, former) {
        Some(reason) => Either::Left(at.refuse(reason)),
        None => Either::Right((renames.rewrite_ancestors(former), [(address, at)])),
    });
    let refused = grouped::<_, _, BTreeMap<_, _>>(claims).into_iter().flat_map(|(former, claimants)| match declared.get(&former) {
        Some(&live) => {
            let others = claimants.into_iter().filter(|(address, _)| **address != former);
            let refused = others.map(|(address, at)| at.refuse(format!("`{former}` is declared beside `{address}`. Drop the alias if its rename was applied, or pass the name on in a later apply")));
            refused.map(|refusal| refusal.beside(live.clone())).collect_vec()
        }
        None => {
            let names = claimants.keys().map(|address| format!("`{address}`")).join(" and ");
            Refusal::among(claimants.into_values(), |_| format!("`{former}` is the former address of {names}. One declaration alone can take its place")).into_iter().collect()
        }
    });
    iter::chain(invalid, refused).collect()
}

fn invalid_alias(address: &Address, former: &Address) -> Option<String> {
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
