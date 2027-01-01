use std::borrow::Cow;
use std::collections::BTreeMap;

use schemars::{generate::SchemaSettings, transform::RecursiveTransform};

use crate::app::{App, process::AppProcess};
use crate::builds::Builds;
use crate::declaration::Lookup;
use crate::decoding::read;
use crate::delivery::Delivery;
use crate::environment::Environment;
use crate::hosting::HostedService;
use crate::local::{Configuration, Local};
use crate::names::{Name, parsed};
use crate::network::Mesh;
use crate::provider::Store;
use crate::quantities::Duration;
use crate::reference::ProcessReference;
use crate::registry::{Connection, ImageRepository, RegistryHost};
use crate::schema::{Annotation, builder, exemplify_described, omit_null, record};
use crate::secrets::Sources;
use crate::telemetry::Telemetry;

// --- [TYPES] ---------------------------------------------------------------------------

#[parsed(named format!("an SDK version that engine {} reads: its own, or an earlier one of the same major version, and of the same minor version at major zero", Self::VERSION), derive_more::Display)]
pub struct Version(Cow<'static, str>);

impl Version {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    fn read(text: &str) -> Option<Self> {
        let (sdk, engine) = (semver::Version::parse(text).ok()?, semver::Version::parse(Self::VERSION).ok()?);
        let series = |version: &semver::Version| (version.pre.is_empty(), version.major, (version.major == 0).then_some(version.minor));
        let order = sdk.cmp_precedence(&engine);
        let is_earlier = order.is_lt() && engine.pre.is_empty() && series(&sdk) == series(&engine);
        (is_earlier || order.is_eq()).then(|| Self(Cow::Owned(text.to_owned())))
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
    #[schemars(description = "Configuration for running the backend on the development computer.", with = "Configuration")]
    #[serde(default)]
    pub local: Local,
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
    pub fn new(backend: Name) -> Self { Self { schema: Version(Cow::Borrowed(Version::VERSION)), backend, local: Local::default(), .. } }
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { read(bytes) }

    pub fn schema() -> schemars::Schema {
        let settings = SchemaSettings::draft2020_12().with(|settings| settings.untagged_enum_variant_titles = true);
        settings.with_transform(RecursiveTransform(omit_null)).with_transform(RecursiveTransform(exemplify_described)).into_generator().into_root_schema_for::<Self>()
    }

    pub fn built_apps<'document>(&'document self, app: &'document App) -> Vec<&'document App> { self.with_contexts(Vec::new(), app) }
    pub fn process(&self, reference: &ProcessReference) -> Option<AppProcess<'_>> { self.apps.find(&reference.app)?.process(&reference.process) }
    pub fn callers(&self, process: &ProcessReference) -> impl Iterator<Item = &App> { self.apps.iter().filter(move |app| app.calls(process)) }

    fn with_contexts<'document>(&'document self, built: Vec<&'document App>, app: &'document App) -> Vec<&'document App> {
        if built.iter().any(|known| known.id == app.id) {
            return built;
        }
        let used = app.source.context_apps().filter_map(|(_, used)| self.apps.find(used));
        used.fold([built, vec![app]].concat(), |built, used| self.with_contexts(built, used))
    }
}
