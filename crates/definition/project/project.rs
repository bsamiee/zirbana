use core::{fmt, iter, str::FromStr};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::algo::kosaraju_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::{generate::SchemaSettings, transform::RecursiveTransform};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::App;
use crate::app::source::{ImageRepository, RegistryConnection, RegistryHost};
use crate::decoding::read;
use crate::environment::{Environment, Scope};
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use crate::reference::{Address, Kind, Origin, ResourceOptions, Segment};
use crate::resource::Request;
use crate::schema::{Annotation, builder, omit_null, record};
use crate::secrets::Sources;
use crate::values::{Evaluation, View};
use crate::{app, environment, hosting, local, program, telemetry::Telemetry};
use crate::{hosting::HostedService, local::Local, names::Name, network::Mesh, provider::Store, provider::github::Delivery, quantities::Duration};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
pub struct Version(Cow<'static, str>);

impl Version {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

impl FromStr for Version {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        #[expect(clippy::expect_used, reason = "Cargo supplies a SemVer package version")]
        static ENGINE: LazyLock<semver::Version> = LazyLock::new(|| Version::VERSION.parse().expect("Cargo package version"));
        if s == Self::VERSION {
            return Ok(Self(Cow::Borrowed(Self::VERSION)));
        }
        let engine = &*ENGINE;
        let supports = |sdk: &semver::Version| {
            let order = sdk.cmp_precedence(engine);
            order.is_eq() || order.is_lt() && engine.pre.is_empty() && sdk.pre.is_empty() && sdk.major == engine.major && (engine.major != 0 || sdk.minor == engine.minor)
        };
        s.parse::<semver::Version>().ok().filter(supports).map(|_| Self(Cow::Owned(s.to_owned()))).ok_or_else(|| {
            let supported = if engine.pre.is_empty() {
                let minor = match engine.major {
                    0 => engine.minor,
                    _ => 0,
                };
                format!("a release from `{}.{minor}.0` through `{engine}`", engine.major)
            } else {
                format!("prerelease `{engine}`")
            };
            InvalidValue::new(format!("an SDK version this engine reads, {supported}"), s)
        })
    }
}

#[record]
#[schemars(description = "Backend definition containing apps, environments, and defaults shared across deployments.", rename = "Backend", transform = builder(&["backend"]))]
pub struct Document {
    #[schemars(description = "Version of the SDK that emitted the definition.", with = "String", transform = Annotation::Version)]
    pub schema: Version,
    #[schemars(description = "Backend name used to identify its deployments and resources.")]
    pub backend: Name,
    #[schemars(description = "Private connectivity shared across machines and CI.")]
    pub network: Option<Mesh> = None,
    #[schemars(description = "Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.")]
    pub state: Option<Store> = None,
    #[schemars(description = "Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses.")]
    pub exchange: Option<Store> = None,
    #[schemars(description = "Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.")]
    pub secrets: Sources = Sources { .. },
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
    pub const fn new(backend: Name) -> Self { Self { schema: Version(Cow::Borrowed(Version::VERSION)), backend, .. } }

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
        let (every, faults) = Evaluation::declared(self);
        let (here, unread) = Evaluation::of(View { document: self, environment: None });
        let (named, unreadable): (Vec<_>, Vec<_>) = self.environments.iter().map(|environment| Evaluation::of(View { document: self, environment: Some(environment) })).unzip();
        let values = iter::chain(faults, unread).chain(unreadable.concat());
        let placed = declared.iter().filter_map(|(environment, declarations)| Some(((*environment)?, declarations)));
        let scopes = iter::zip(&named, placed).map(|(evaluation, (environment, declarations))| Scope::new(evaluation, environment, apps, declarations)).collect_vec();

        let stores = [("state", &self.state), ("exchange", &self.exchange)];
        let unconditional = stores.into_iter().filter(|(_, store)| store.as_ref().is_some_and(|store| !store.supports_conditional_writes()));
        let unconditional = unconditional.map(|(field, _)| root.key(field).refuse("Backblaze B2 lacks the conditional `PutObject` that shared state needs. It can hold backups"));
        let environments = DeclarationIndex::new(&self.environments, |environment| &environment.id);
        let targets = self.delivery.iter().flat_map(Delivery::targets);
        let undeclared = targets.filter_map(|(target, path)| Some(root.key("delivery").keys(path).refuse(environments.find(target).err()?)));
        let unsaved = self.delivery.iter().filter_map(Delivery::preview_data).filter_map(|(source, path)| {
            let environment = environments.find(source).ok()??;
            let is_copied = self.apps.iter().filter(|app| environment.runs(&app.id)).flat_map(|app| app.resources.values()).any(Request::is_copied);
            let missing = match (&environment.backup, is_copied) {
                (Some(_), true) => return None,
                (None, _) => "has no `backup`",
                (Some(_), false) => "has no database, key-value store or bucket that states `copies`",
            };
            Some(root.key("delivery").keys(path).refuse(format!("`{source}` {missing}, so it has no sanitized archive to start a preview from")))
        });
        local::check(&here, &every, apps)
            .into_iter()
            .chain(hosting::check_hosted(&root, &self.hosted))
            .chain(app::check(self, apps, &named.iter().map(|evaluation| evaluation.view).collect_vec()))
            .chain(values)
            .chain(program::check(iter::once(&here).chain(&named)))
            .chain(unconditional)
            .chain(undeclared)
            .chain(unsaved)
            .chain(environment::check(&scopes, &every))
            .chain(check_names(&declared))
            .chain(declared.iter().flat_map(|(_, declarations)| check_aliases(declarations)))
            .unique()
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

    pub(crate) fn aliases(&self) -> &'document [Address] { self.options.map_or(&[], |options| &options.aliases) }

    #[must_use]
    pub fn is_protected(&self) -> bool { self.options.is_some_and(|options| options.protect) }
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

pub(crate) fn cycles<T: NodeTrait>(edges: impl IntoIterator<Item = (T, T)>) -> BTreeMap<T, usize> {
    let graph = DiGraphMap::<T, ()>::from_edges(edges);
    let groups = kosaraju_scc(&graph).into_iter().filter(|group| group.len() > 1 || group.iter().any(|&node| graph.contains_edge(node, node)));
    groups.enumerate().flat_map(|(index, group)| group.into_iter().map(move |node| (node, index))).collect()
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

pub(crate) fn invalid_alias(address: &Address, former: &Address) -> Option<String> {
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::renames::{Rename, Renames};
