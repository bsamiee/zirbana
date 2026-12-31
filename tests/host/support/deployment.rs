use core::fmt::Display;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, nonpoison};
use std::{env, io};

use fs_err::os::unix::fs::symlink;
use http::header::ACCEPT;
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use serde::{Deserialize, Deserializer};
use sqlx::PgConnection;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, RecordedAddress};
use zirbana_accounts_tests::{Cloud, Internet, Outcome, connected};
use zirbana_declarations::{
    Backend, Environment, Instance, MachineReference, ProcessHandle, RegistryConnection, ResourceKind, Visibility, Vpc, environment, external_zone, ingress, instance, place, route, subnet, vpc,
};
use zirbana_deployment::changes::comparison::Field;
use zirbana_deployment::host::ownership::project;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::plan::drift;
use zirbana_deployment::plan::notes::Note;
use zirbana_deployment::releases::runs::Action;
use zirbana_deployment::state::work::Disclosed;
use zirbana_deployment::state::work::routes::Exposure;
use zirbana_deployment::state::{ClaimStore, Committed};
use zirbana_deployment::{CallerPath, DeploymentError, ImportReport};
use zirbana_docker_tests::{Endpoint, Launch, Network, Service, SystemContainer, Volume};
use zirbana_filesystem::{Cache, digest};
use zirbana_machine::Forward;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::login;
use zirbana_provisioning::graph::{Change, Graph, Interruption, Reason};
use zirbana_state::Files;

use self::controllers::SharedState;
use crate::support::checkout::{Workspace, module};
use crate::support::machines::{Machine, unblocked};
use crate::support::services::{administrator, database_server, recorded_port};
use crate::support::{ENGINE, Invocation, Report, WITHIN, home, link_sdk, succeeded, unique};

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod controllers;
mod neighbors;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const APPLY: &[&str] = &["apply", "--json", "--progress", "json", "production"];

pub(crate) const HOST: &str = "example.org";

pub(crate) const REGISTRIES: &str = "public.ecr.aws,cloudfront.net,ghcr.io,githubusercontent.com";

pub(crate) const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";

pub(crate) const CHECKSUMS: &str = "SHA256SUMS";

const INTERNET: [&str; 6] = ["https_proxy", "NO_PROXY", "SSL_CERT_FILE", "NETBIRD_TOKEN", "DIGITALOCEAN_TOKEN", "CLOUDFLARE_API_TOKEN"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(crate) struct Deployment<const MACHINES: usize = 1> {
    #[deref]
    pub(crate) author: Workspace,
    pub(crate) runner: TempDir,
    pub(crate) machines: [Machine; MACHINES],
    pub(crate) network: Network,
    pub(crate) options: Vec<String>,
    pub(super) sockets: TempDir,
    login: Arc<PrivateKey>,
    shared: Option<SharedState>,
    suppliers: nonpoison::Mutex<Vec<Forward>>,
}

impl Deployment {
    pub(crate) async fn start(purpose: &str) -> Outcome<Self> { Self::on(purpose, ["web"]).await }

    pub(crate) async fn bare(purpose: &str) -> Outcome<Self> { Self::boot(unblocked(Network::create).await?, purpose, ["web"], |_| Ok(Vec::new())).await }
}

impl<const MACHINES: usize> Deployment<MACHINES> {
    pub(crate) async fn on(purpose: &str, names: [&str; MACHINES]) -> Outcome<Self> { Self::over(unblocked(Network::create).await?, purpose, names).await }

    pub(crate) async fn over(network: Network, purpose: &str, names: [&str; MACHINES]) -> Outcome<Self> { Self::boot(network, purpose, names, installed_engine).await }

    pub(crate) async fn exporting(purpose: &str, names: [&str; MACHINES]) -> Outcome<Self> {
        const ROOT: &str = "--volume=/system";
        Self::boot(unblocked(Network::create).await?, purpose, names, |assets| Ok(installed_engine(assets)?.into_iter().chain([ROOT.to_owned()]).collect())).await
    }

    async fn boot(network: Network, purpose: &str, names: [&str; MACHINES], engine: impl FnOnce(&Path) -> Outcome<Vec<String>>) -> Outcome<Self> {
        let (home, backend, environment) = (Arc::new(home()?), Name::try_new(unique(purpose))?, literal!(Name, "production"));
        let (project, login) = (project(&backend, &environment), Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?));
        let (assets, libraries) = match env::var_os(ASSETS) {
            Some(path) => (PathBuf::from(path), Vec::new()),
            None => (home.path().to_owned(), bundle(home.path()).await?),
        };
        let sockets = TempDir::new_in("/var/tmp")?;
        let mounted = format!("--volume={0}:{0}", sockets.path().display());
        let options = libraries.into_iter().chain(engine(&assets)?).chain([mounted]).collect::<Vec<_>>();
        let (hostnames, authorized_key) = (names.map(str::to_owned), login.public_key().to_openssh()?);
        let (joined, owner, stated, key) = (network.clone(), project.clone(), options.clone(), Arc::clone(&login));
        let booting = unblocked(move || {
            let launched = hostnames.each_ref().map(|hostname| Launch { hostname, authorized_key: &authorized_key, options: &stated, volume: Some(Volume::Images) });
            SystemContainer::launch(&joined, launched)?.try_map(|system| Machine::new(system, &owner, Arc::clone(&key)))
        });
        let machines = booting.await?;
        link_sdk(home.path())?;
        let (runner, key) = (TempDir::new_in(home.path())?, login.to_openssh(LineEnding::LF)?.to_string());
        let author = Workspace {
            project,
            store: ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Store)), &backend, None),
            credentials: names.into_iter().chain(["web", "edge", "third"]).map(|name| (format!("ZIRBANA_MACHINE_{}_KEY", name.to_uppercase()), key.clone())).collect(),
            environment,
            settings: vec![(ASSETS, assets.into()), ("DOCKER_HOST", format!("unix://{}", home.path().join("absent.sock").display()).into())],
            inherits: |variable| variable == "PATH" || INTERNET.contains(&variable),
            ..Workspace::local(home, backend)?
        };
        Ok(Self { author, runner, machines, network, options, sockets, login, shared: None, suppliers: nonpoison::Mutex::default() })
    }

    pub(crate) fn machine(&self, system: SystemContainer) -> Outcome<Machine> { Ok(Machine::new(system, &self.project, Arc::clone(&self.login))?) }

    pub(crate) fn with_credentials<'login>(mut self, login: impl IntoIterator<Item = (&'login str, &'login str)>) -> Self {
        self.author.credentials.extend(login.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())));
        self
    }

    pub(crate) fn with_registry(self) -> Outcome<(Self, Registry)> {
        let Service { container, port, .. } = Service::registry(None)?;
        let joined = self.network.join(&container)?;
        let host = format!("{}:{port}", joined.address);
        let author = Workspace { base: self.backend().registries(&host, RegistryConnection::http()), ..self.author };
        Ok((Self { author, ..self }, Registry { host, _joined: joined }))
    }

    pub(crate) fn unit(&self, name: impl Display) -> String { format!("{}{name}.service", service_prefix(&self.project)) }

    // --- [DEFINITIONS]

    pub(crate) fn production(&self) -> Environment { environment("production").machines(&self.machines) }

    pub(crate) fn office(&self) -> Vpc { self.office_of(&self.machines) }

    pub(crate) fn office_of(&self, machines: impl IntoIterator<Item: Into<MachineReference>>) -> Vpc { private_network("office", &self.network, machines) }

    pub(crate) fn with_entrance(&self, entrance: &Machine) -> Environment { self.production().networks(self.office()).zone(external_zone(HOST)).ingress(ingress(entrance)) }

    pub(crate) fn serving(&self, process: impl Into<ProcessHandle>, on: &Machine) -> Environment {
        let process = process.into();
        self.with_entrance(on).routes(route(&process).visibility(Visibility::Private)).place(place(&process).on(on).replicas(2))
    }

    pub(crate) fn declare(&self, backend: &Backend) -> io::Result<()> {
        let definition = module(&backend.document()?);
        [&self.root, &self.runner].into_iter().try_for_each(|checkout| fs_err::write(checkout.path().join("backend.ts"), &definition))
    }

    // --- [COMMANDS]

    pub(crate) fn elsewhere(&self, arguments: &[&str]) -> Command {
        let mut command = self.engine(arguments);
        command.current_dir(&self.runner);
        command
    }

    pub(crate) fn run(&self, action: Action, id: Uuid) -> Command { self.elsewhere(&["run", &action.to_string(), &id.to_string(), "production"]) }

    pub(crate) async fn apply(&self) -> Outcome<Report> { self.applied(&mut self.engine(APPLY), WITHIN).await }

    pub(crate) async fn applied(&self, command: &mut Command, within: Duration) -> Outcome<Report> {
        let applied = command.within(within).await.map_err(|error| format!("{}: {error}\n{}", self.project.name, self.journals("*")))?;
        Report::read(&applied)
    }

    pub(crate) async fn converge(&self) -> Outcome { self.apply().await?.whole() }

    pub(crate) async fn deploy(&self, backend: &Backend) -> Outcome {
        self.declare(backend)?;
        self.converge().await
    }

    pub(crate) async fn drift(&self) -> Outcome<drift::Report> {
        let report: drift::Report = self.answer(&["drift", "production"]).await?;
        report.unread.is_empty().ok_or_else(|| format!("incomplete drift observations: {:?}", report.unread))?;
        Ok(report)
    }

    pub(crate) async fn saved(&self, arguments: &[&str]) -> Outcome<String> { self.engine(arguments).arg("--out").arg(self.path("plan.json")).text().await }

    pub(crate) fn replay(&self) -> Command {
        let mut command = self.elsewhere(&["apply", "--plan"]);
        command.arg(self.path("plan.json"));
        command
    }

    pub(crate) async fn replayed(&self) -> Outcome<Output> { self.replay().arg("--json").within(WITHIN).await }

    pub(crate) fn supplied(&self, cloud: impl Cloud + 'static, credential: &str, run: impl AsyncFnOnce(&Internet) -> Outcome) -> Outcome {
        let known = fs_err::read(authorities())?;
        connected(cloud, |internet, runtime| {
            let trusted = self.path("authorities.pem");
            fs_err::write(&trusted, [known, fs_err::read(authorities())?].join(&b'\n'))?;
            let variables = [(credential, Some("token".into())), ("SSL_CERT_FILE", Some(trusted.into_os_string())), ("NO_PROXY", Some(REGISTRIES.into()))];
            temp_env::with_vars(variables, || runtime.block_on(run(internet)))
        })
    }

    // --- [OBSERVATIONS]

    pub(crate) async fn postgres(&self, on: &Machine, database: &str) -> Outcome<PgConnection> {
        let state = self.state().await?;
        let server = database_server(&state)?;
        Ok(login(on.forward(recorded_port(server, PORT)?).await?, "postgres", administrator(server)?, database).await?)
    }
}

#[derive(Debug)]
pub(crate) struct Registry {
    host: String,
    _joined: Endpoint,
}

impl Registry {
    pub(crate) fn repository(&self, name: &str) -> String { format!("{}/{name}", self.host) }

    pub(crate) async fn holds(&self, name: &str, digest: &str) -> reqwest::Result<bool> {
        const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json";
        let asking = reqwest::Client::new().head(format!("http://{}/v2/{name}/manifests/{digest}", self.host)).header(ACCEPT, MANIFESTS);
        Ok(asking.send().await?.status().is_success())
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Plan {
    pub(crate) changes: Option<Graph<Disclosed>>,
    pub(crate) drift: drift::Report,
    #[serde(deserialize_with = "told")]
    pub(crate) failures: Vec<String>,
    #[serde(default)]
    pub(crate) notes: Vec<Note>,
    #[serde(default)]
    pub(crate) paths: Vec<CallerPath>,
    #[serde(default)]
    pub(crate) exposures: BTreeMap<Address, Exposure>,
    #[serde(default)]
    pub(crate) imports: BTreeMap<RecordedAddress, ImportReport>,
}

impl Plan {
    fn changing(&self) -> impl Iterator<Item = &Change<Disclosed>> { self.changes.iter().flat_map(Graph::changes) }

    pub(crate) fn interruptions(&self) -> BTreeMap<&Address, Interruption> { self.changing().map(|change| (&change.address, change.interruption)).collect() }

    pub(crate) fn reasons(&self) -> BTreeMap<&Address, &Reason> { self.changing().map(|change| (&change.address, &change.reason)).collect() }

    pub(crate) fn differences(&self, address: &Address) -> Vec<&Field> { self.drift.differences.get(address).into_iter().flatten().collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Workspace {
    pub(crate) async fn review(&self) -> Outcome<Plan> {
        let (exit, plan) = self.engine(&["plan", "production"]).answered::<Plan>().await?;
        let (is_settled, is_read) = (plan.failures.is_empty(), plan.drift.unread.is_empty());
        (if exit == ExitCode::Ok { is_settled } else { !(is_settled && is_read) }).ok_or_else(|| format!("{exit:?} disagrees with {plan:?}"))?;
        Ok(plan)
    }

    pub(crate) async fn last_release(&self) -> Outcome<Committed> { Ok(self.state().await?.releases.history().next().ok_or("nothing was released")?) }
}

fn told<'de, D: Deserializer<'de>>(failures: D) -> Result<Vec<String>, D::Error> { Ok(Vec::<DeploymentError>::deserialize(failures)?.iter().map(ToString::to_string).collect()) }

// --- [REPORTS]

pub(crate) fn field<'report>(report: &'report drift::Report, address: &Address, name: &str) -> Option<&'report Field> { report.differences.get(address)?.iter().find(|item| item.name == name) }

// --- [DEFINITIONS]

pub(crate) fn private_network(name: &str, network: &Network, machines: impl IntoIterator<Item: Into<MachineReference>>) -> Vpc {
    let range = network.subnet().to_string();
    vpc(name, range.as_str()).subnets(subnet(range.as_str()).machines(machines))
}

pub(crate) fn servers() -> [Instance; 3] { [(ResourceKind::Postgres, "rows"), (ResourceKind::Kv, "keys"), (ResourceKind::Bucket, "files")].map(|(kind, name)| instance(kind, name)) }

// --- [ENGINE]

pub(crate) fn asset() -> Result<&'static str, String> {
    match env::consts::ARCH {
        "x86_64" => Ok("zirbana-linux-x64"),
        "aarch64" => Ok("zirbana-linux-arm64"),
        arch => Err(format!("no Linux engine for {arch}")),
    }
}

fn installed_engine(assets: &Path) -> Outcome<Vec<String>> {
    let (asset, digests) = (asset()?, fs_err::read_to_string(assets.join(CHECKSUMS))?);
    let checksum = digests.lines().find_map(|line| line.strip_suffix(asset)?.strip_suffix("  ")).ok_or("the assets state no digest of this engine")?;
    let (version, engine) = (format!("{}+{}-linux-musl.{checksum}", env!("CARGO_PKG_VERSION"), env::consts::ARCH), fs_err::canonicalize(assets.join(asset))?);
    fs_err::set_permissions(&engine, Permissions::from_mode(0o755))?;
    let installed = EngineHome::System.path(Location::Engine { version: &version });
    Ok(vec![format!("--volume={}:{}:ro", engine.display(), installed.display())])
}

async fn bundle(folder: &Path) -> Outcome<Vec<String>> {
    let asset = asset()?;
    let file = fs_err::metadata(ENGINE)?;
    let key = format!("{}.{}.{}.{}", file.dev(), file.ino(), file.mtime(), file.mtime_nsec());
    let cache = Cache::new(Path::new(env!("CARGO_TARGET_TMPDIR")).join("engines"), ENGINE.into());
    let hash = cache.get_or_insert::<io::Error>(&key, ENGINE, async || tokio::task::spawn_blocking(|| digest(fs_err::File::open(ENGINE)?).map(Vec::from)).await?).await?;
    symlink(ENGINE, folder.join(asset))?;
    fs_err::write(folder.join(CHECKSUMS), format!("{}  {asset}\n", hex::encode(hash)))?;
    let libraries = cfg_select! {
        all(target_env = "gnu", not(target_feature = "crt-static")) => succeeded(Command::new(ENGINE).env_clear().env("LD_TRACE_LOADED_OBJECTS", "1").output().await?)?,
        _ => String::new(),
    };
    let paths = libraries.split_ascii_whitespace().filter(|path| path.starts_with("/nix/store/")).unique();
    Ok(paths.map(|path| format!("--volume={path}:{path}:ro")).collect())
}

pub(crate) fn authorities() -> OsString { env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()) }

fn internet() -> impl Iterator<Item = (&'static str, OsString)> { INTERNET.into_iter().filter_map(|name| Some((name, env::var_os(name)?))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::archives::RECEIPT_RESOLUTION;
pub(crate) use self::neighbors::Neighbor;
