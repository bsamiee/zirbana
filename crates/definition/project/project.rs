use core::{iter, str::FromStr};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use schemars::{generate::SchemaSettings, transform::RecursiveTransform};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::App;
use crate::builds::{Builder, Builds};
use crate::decoding::read;
use crate::delivery::Delivery;
use crate::environment::Environment;
use crate::errors::{InvalidValue, Site, Subject};
use crate::hosting::{HostedService, Instance, ServiceHost, ServiceKind, Workload};
use crate::reference::{Address, Declaration, Origin, ProcessReference, Renames};
use crate::registry::{Connection, ImageRepository, RegistryHost};
use crate::schema::{Annotation, builder, omit_null, record};
use crate::secrets::{self, ProcessEnvironment, Resolved, Sources};
use crate::telemetry::Telemetry;
use crate::{local::Local, names::Name, network::Mesh, provider::Store, quantities::Duration};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display, crate::Rewrite)]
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
    #[schemars(description = "Encrypted network that the machines of each environment join. An environment can state its own.")]
    pub mesh: Option<Mesh> = None,
    #[schemars(description = "Existing dedicated store for remote state. A bucket must support conditional object writes and be separate from the backup bucket.")]
    pub state: Option<Store> = None,
    #[schemars(description = "Store through which environments of other backends read what this one grants. Defaults to `state`. State the same one in each backend that grants or uses.")]
    pub exchange: Option<Store> = None,
    #[schemars(description = "Default sources for application values, supplier credentials and state credentials. Each unspecified scope uses the process environment.")]
    pub secrets: Sources = Sources { .. },
    #[schemars(description = "Repository that receives images built from this definition and the source of each, such as `ghcr.io/acme/shop`. An environment can name its own.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Builders of images and the steps they share. An environment can state its own. By default, images are built on the machines that run them.")]
    pub builds: Builds = Builds { .. },
    #[schemars(description = "Registries that need another connection than HTTPS with a publicly trusted certificate, by the host that images name. `apply` sets up the Docker of each \
        machine for them, and `up` that of this computer.")]
    pub registries: BTreeMap<RegistryHost, Connection> = BTreeMap::new(),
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
    pub fn built_apps<'document>(&'document self, app: &'document App) -> Vec<&'document App> { self.with_contexts(Vec::new(), app) }

    fn with_contexts<'document>(&'document self, built: Vec<&'document App>, app: &'document App) -> Vec<&'document App> {
        if built.iter().any(|known| known.id == app.id) {
            return built;
        }
        let used = app.source.context_apps().filter_map(|(_, used)| self.app(used.name()));
        used.fold([built, vec![app]].concat(), |built, used| self.with_contexts(built, used))
    }

    pub fn callers(&self, process: &ProcessReference) -> impl Iterator<Item = &App> { self.apps.iter().filter(move |app| app.calls(process)) }

    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name() == name) }

    #[must_use]
    pub fn mesh<'document>(&'document self, environment: &'document Environment) -> Option<&'document Mesh> { environment.mesh.as_ref().or(self.mesh.as_ref()) }

    #[must_use]
    pub fn service_host<'document>(&'document self, environment: &'document Environment, service: ServiceKind, instance: Option<&'document Instance>) -> ServiceHost<'document> {
        let rule = iter::chain(instance.map(|instance| Workload::from(&instance.id)), service.categories().map(Workload::Service)).find_map(|workload| environment.rule(&workload));
        let shared = || iter::chain(&environment.hosted, &self.hosted).find(|offering| offering.terms().serves == service.server()).filter(|_| rule.is_none_or(|rule| rule.on.is_none()));
        instance.and_then(|instance| instance.hosted.as_ref()).or_else(shared).map_or(ServiceHost::Machines(rule), ServiceHost::Provider)
    }

    #[must_use]
    pub fn secret_sources<'source>(&'source self, environment: Option<&'source Environment>) -> Resolved<'source> {
        let selected = environment.map(|named| &named.secrets);
        let application = selected.map_or(self.local.secrets.as_ref(), |named| named.application.as_ref());
        let ambient = &secrets::Source::Environment(ProcessEnvironment);
        let state = selected.and_then(|named| named.state.as_ref()).or(self.secrets.state.as_ref()).unwrap_or(ambient);
        Resolved {
            application: application.or(self.secrets.application.as_ref()).unwrap_or(ambient),
            suppliers: selected.and_then(|named| named.suppliers.as_ref()).or(self.secrets.suppliers.as_ref()).unwrap_or(ambient),
            state,
            exchange: selected.and_then(|named| named.exchange.as_ref()).or(self.secrets.exchange.as_ref()).unwrap_or(state),
        }
    }

    #[must_use]
    pub fn registry<'document>(&'document self, environment: &'document Environment) -> Option<&'document ImageRepository> { environment.registry.as_ref().or(self.registry.as_ref()) }

    #[must_use]
    pub fn builders<'document>(&'document self, environment: &'document Environment) -> &'document [Builder] {
        environment.builds.builders.as_ref().or(self.builds.builders.as_ref()).map_or_default(Vec::as_slice)
    }

    #[must_use]
    pub fn build_cache<'document>(&'document self, environment: &'document Environment) -> Option<&'document ImageRepository> { environment.builds.cache.as_ref().or(self.builds.cache.as_ref()) }

    #[must_use]
    pub fn declarations<'document>(&'document self, environment: Option<&'document Environment>) -> Vec<Declaration<'document>> {
        let own = environment.map_or_else(|| self.local.declarations().collect(), Environment::declarations);
        self.shared(environment).chain(own).collect()
    }

    pub(crate) fn shared<'document>(&'document self, environment: Option<&'document Environment>) -> impl Iterator<Item = Declaration<'document>> {
        let root = Site::from(Subject::Backend);
        let running = root.rows("apps", &self.apps).filter(move |(_, app)| environment.is_none_or(|environment| environment.runs(&app.id)));
        let apps = running.flat_map(|(at, app)| iter::once(Declaration::new(Address::from(&app.id), at).managed(&Origin::Create, &app.options)).chain(app.declarations()));
        apps.chain(root.rows("environments", &self.environments).map(|(at, held)| Declaration::new(Address::from(&held.id), at)))
    }

    #[must_use]
    pub fn renames(&self, environment: Option<&Environment>) -> Renames { Renames::new(self.declarations(environment).iter().map(Declaration::renaming)) }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { read(bytes) }

    pub fn write_json(&self, destination: impl std::io::Write) -> serde_json::Result<()> { serde_json::to_writer(destination, self) }

    #[must_use]
    pub fn schema() -> schemars::Schema {
        let settings = SchemaSettings::draft2020_12().with(|settings| settings.untagged_enum_variant_titles = true);
        settings.with_transform(RecursiveTransform(omit_null)).into_generator().into_root_schema_for::<Self>()
    }
}
