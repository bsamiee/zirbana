use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, nonpoison};
use std::{env, io};

use fs_err::os::unix::fs::symlink;
use futures::future::join;
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgConnection;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Cloud, Outcome, connected};
use zirbana_deployment::changes::comparison::Field;
use zirbana_deployment::host::Host;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::project;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::plan::drift;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::Project;
use zirbana_docker_tests::{Launch, Network, SystemContainer};
use zirbana_filesystem::{Cache, digest};
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::login;
use zirbana_provisioning::graph::{Action, Interruption, Reason};
use zirbana_ssh::{Endpoint, forwarding::Forward};
use zirbana_state::Files;

use self::controllers::SharedState;
use crate::support::checkout::with;
use crate::support::machines::{Machine, unblocked};
use crate::support::services::{database_server, recorded_port, secret};
use crate::support::{BUSYBOX, ENGINE, Report, home, link_sdk, succeeded, unique};

// --- [MODULES] -------------------------------------------------------------------------

mod controllers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const WITHIN: Duration = Duration::from_mins(2);

pub(crate) const APPLY: &[&str] = &["apply", "--json", "--progress", "json", "production"];

pub(crate) const REGISTRIES: &str = "public.ecr.aws,cloudfront.net,ghcr.io,githubusercontent.com";

const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";

const CHECKSUMS: &str = "SHA256SUMS";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Deployment<const MACHINES: usize = 1> {
    pub(crate) backend: Name,
    pub(crate) project: Project,
    pub(crate) machines: [Machine; MACHINES],
    pub(crate) network: Network,
    pub(crate) author: TempDir,
    pub(crate) runner: TempDir,
    pub(crate) options: Vec<String>,
    pub(crate) credentials: BTreeMap<String, String>,
    pub(super) sockets: TempDir,
    login: Arc<PrivateKey>,
    shared: Option<SharedState>,
    suppliers: nonpoison::Mutex<Vec<Forward<Endpoint>>>,
    assets: PathBuf,
    folder: TempDir,
}

impl Deployment {
    pub(crate) async fn start(purpose: &str) -> Result<Self, Box<dyn Error>> { Self::on(purpose, ["web"]).await }

    pub(crate) async fn bare(purpose: &str) -> Result<Self, Box<dyn Error>> { Self::boot(unblocked(Network::create).await?, purpose, ["web"], |_| Ok(Vec::new())).await }
}

impl<const MACHINES: usize> Deployment<MACHINES> {
    pub(crate) async fn on(purpose: &str, names: [&str; MACHINES]) -> Result<Self, Box<dyn Error>> { Self::over(unblocked(Network::create).await?, purpose, names).await }

    pub(crate) async fn over(network: Network, purpose: &str, names: [&str; MACHINES]) -> Result<Self, Box<dyn Error>> { Self::boot(network, purpose, names, installed_engine).await }

    pub(crate) async fn exporting(purpose: &str, names: [&str; MACHINES]) -> Result<Self, Box<dyn Error>> {
        const ROOT: &str = "--volume=/system";
        Self::boot(unblocked(Network::create).await?, purpose, names, |assets| Ok(installed_engine(assets)?.into_iter().chain([ROOT.to_owned()]).collect())).await
    }

    async fn boot(network: Network, purpose: &str, names: [&str; MACHINES], engine: impl FnOnce(&Path) -> Result<Vec<String>, Box<dyn Error>>) -> Result<Self, Box<dyn Error>> {
        let (folder, backend) = (home()?, Name::try_new(unique(purpose))?);
        let project = project(&backend, &literal!(Name, "production"));
        let login = Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
        let (assets, libraries) = match env::var_os(ASSETS) {
            Some(path) => (PathBuf::from(path), Vec::new()),
            None => (folder.path().to_owned(), bundle(folder.path()).await?),
        };
        let sockets = TempDir::new_in("/var/tmp")?;
        let mounted = format!("--volume={0}:{0}", sockets.path().display());
        let options = libraries.into_iter().chain(engine(&assets)?).chain([mounted]).collect::<Vec<_>>();
        let (hostnames, authorized_key) = (names.map(str::to_owned), login.public_key().to_openssh()?);
        let (joined, owner, stated, key) = (network.clone(), project.clone(), options.clone(), Arc::clone(&login));
        let booting = unblocked(move || {
            let launched = hostnames.each_ref().map(|hostname| Launch { hostname, authorized_key: &authorized_key, options: &stated });
            SystemContainer::launch(&joined, launched)?.try_map(|system| Machine::new(system, owner.clone(), Arc::clone(&key)))
        });
        let machines = booting.await?;
        fs_err::create_dir(folder.path().join("home"))?;
        link_sdk(folder.path())?;
        let [author, runner] = [TempDir::new_in(folder.path())?, TempDir::new_in(folder.path())?];
        let key = login.to_openssh(LineEnding::LF)?.to_string();
        let credentials = names.into_iter().chain(["web", "edge", "third"]).map(|name| (format!("ZIRBANA_MACHINE_{}_KEY", name.to_uppercase()), key.clone())).collect();
        Ok(Self { backend, project, machines, network, author, runner, options, credentials, sockets, login, shared: None, suppliers: nonpoison::Mutex::default(), assets, folder })
    }

    pub(crate) fn machine(&self, system: SystemContainer) -> Result<Machine, Box<dyn Error>> { Ok(Machine::new(system, self.project.clone(), Arc::clone(&self.login))?) }

    // --- [DEFINITIONS]

    pub(crate) fn networks(&self) -> Value {
        let subnet = self.network.subnet().to_string();
        json!([{ "id": "network:office", "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": self.machines.each_ref().map(|machine| format!("machine:{}", machine.name())).as_slice() }] }])
    }

    pub(crate) fn routed(&self, process: &str) -> Value {
        json!({
            "networks": self.networks(),
            "zone": { "externalZone": { "id": "zone:example.org" } }, "ingress": { "entrances": "machine:web" },
            "routes": [{ "target": process, "visibility": "private" }], "place": [{ "workload": process, "on": "machine:web", "replicas": 2 }]
        })
    }

    pub(crate) fn define(&self, apps: &Value, environment: &Value) -> io::Result<()> { self.define_in(&json!({}), apps, environment) }

    pub(crate) fn define_in(&self, backend: &Value, apps: &Value, environment: &Value) -> io::Result<()> {
        let production = with(json!({ "id": "environment:production", "machines": self.machines.each_ref().map(Machine::declaration).as_slice() }), environment);
        let document = with(json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "state": self.state_store(), "apps": apps, "environments": [production] }), backend);
        let module = format!("export default {document};\n");
        [&self.author, &self.runner].into_iter().try_for_each(|checkout| fs_err::write(checkout.path().join("backend.ts"), &module))
    }

    // --- [COMMANDS]

    pub(crate) fn engine(&self, arguments: &[&str]) -> Command { self.command(&self.author, arguments) }

    pub(crate) fn elsewhere(&self, arguments: &[&str]) -> Command { self.command(&self.runner, arguments) }

    fn command(&self, checkout: &TempDir, arguments: &[&str]) -> Command {
        let mut command = Command::new(ENGINE);
        command
            .env_clear()
            .envs(env::var_os("PATH").map(|path| ("PATH", path)))
            .env(ASSETS, &self.assets)
            .env("HOME", self.path("home"))
            .env("DOCKER_HOST", format!("unix://{}", self.path("absent.sock").display()))
            .envs(&self.credentials)
            .current_dir(checkout)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    pub(crate) async fn answer<T: DeserializeOwned>(&self, arguments: &[&str]) -> Result<T, Box<dyn Error>> {
        let mut command = self.engine(arguments);
        let output = timeout(WITHIN, command.arg("--json").envs(internet()).output()).await.map_err(|error| format!("{arguments:?}: {error}"))??;
        Ok(zirbana::decoding::read(succeeded(output)?.as_bytes())?)
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    pub(crate) fn host(&self) -> Result<Host, Box<dyn Error>> { Ok(Host::new(self.author.path().to_owned(), self.path("home"), Engine::read(ENGINE.into())?)) }

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> { self.applied(self.engine(APPLY).envs(internet()), WITHIN).await }

    pub(crate) async fn applied(&self, command: &mut Command, within: Duration) -> Result<Report, Box<dyn Error>> {
        let applied = run_to_end(command, within).await.map_err(|error| format!("{}: {error}\n{}", self.project.name, self.journals("*")))?;
        Report::read(&applied)
    }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    pub(crate) async fn drift(&self) -> Result<drift::Report, Box<dyn Error>> {
        let report: drift::Report = self.answer(&["drift", "production"]).await?;
        report.unread.is_empty().ok_or_else(|| format!("incomplete drift observations: {:?}", report.unread))?;
        Ok(report)
    }

    pub(crate) async fn plan(&self) -> Result<Value, Box<dyn Error>> {
        let output = timeout(WITHIN, self.engine(&["plan", "--json", "production"]).envs(internet()).output()).await??;
        let plan: Value = zirbana::decoding::read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        let listed = |place: &str| plan.pointer(place).and_then(Value::as_array).ok_or_else(|| format!("the plan omitted {place}: {output:?}"));
        match (ExitCode::try_from(output.status), listed("/failures")?.is_empty(), listed("/drift/unread")?.is_empty()) {
            (Ok(ExitCode::Ok), true, _) | (Ok(ExitCode::Unavailable | ExitCode::DataErr), false, _) | (Ok(ExitCode::Unavailable), _, false) => Ok(plan),
            _ => Err(format!("the exit disagrees with the plan: {output:?}").into()),
        }
    }

    pub(crate) async fn saved(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        succeeded(self.engine(arguments).arg("--out").arg(self.path("plan.json")).envs(internet()).output().await?)
    }

    pub(crate) async fn replayed(&self) -> Result<Output, Box<dyn Error>> {
        Ok(timeout(WITHIN, self.elsewhere(&["apply", "--json", "--plan"]).arg(self.path("plan.json")).envs(internet()).output()).await??)
    }

    pub(crate) fn supplied(&self, cloud: impl Cloud + 'static, credential: &str, run: impl AsyncFnOnce() -> Outcome) -> Outcome {
        let known = fs_err::read(env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()))?;
        connected(cloud, |_, runtime| {
            let authorities = self.path("authorities.pem");
            fs_err::write(&authorities, [known, fs_err::read(env::var_os("SSL_CERT_FILE").ok_or("the supplier states its authority")?)?].join(&b'\n'))?;
            let variables = [(credential, Some("token".into())), ("SSL_CERT_FILE", Some(authorities.into_os_string())), ("NO_PROXY", Some(REGISTRIES.into()))];
            temp_env::with_vars(variables, || runtime.block_on(run()))
        })
    }

    // --- [OBSERVATIONS]

    pub(crate) fn store(&self) -> ClaimStore {
        let files = || ClaimStore::new(Files::new(EngineHome::User(&self.path("home")).path(Location::Store)), &self.backend, None);
        self.shared.as_ref().map_or_else(files, |shared| shared.claims.clone())
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store().read(&literal!(Name, "production")).await?) }

    pub(crate) async fn postgres(&self, on: &Machine, database: &str) -> Result<PgConnection, Box<dyn Error>> {
        let state = self.state().await?;
        let server = database_server(&state)?;
        Ok(login(on.forward(recorded_port(server, PORT)?).await?, "postgres", secret(server, Generated::Password)?, database).await?)
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Plan {
    changes: Option<Vec<Change>>,
    pub(crate) drift: drift::Report,
    pub(crate) failures: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Change {
    address: Address,
    action: Action,
    reason: Reason,
    interruption: Interruption,
}

impl Plan {
    pub(crate) fn interruptions(&self) -> BTreeMap<&Address, Interruption> {
        self.changes.iter().flatten().filter(|change| change.action.is_change()).map(|change| (&change.address, change.interruption)).collect()
    }

    pub(crate) fn reasons(&self) -> BTreeMap<&Address, &Reason> { self.changes.iter().flatten().filter(|change| change.action.is_change()).map(|change| (&change.address, &change.reason)).collect() }

    pub(crate) fn differences(&self, address: &Address) -> Vec<&Field> {
        self.drift.differences.iter().filter(|difference| difference.address == *address).flat_map(|difference| &difference.fields).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VISITS]

pub(crate) async fn undisturbed<T>(visit: impl AsyncFn() -> Outcome, work: impl Future<Output = Outcome<T>>) -> Outcome<T> {
    let mut rounds = interval(Duration::from_millis(200));
    rounds.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let interrupted = async {
        loop {
            rounds.tick().await;
            if let Err(interruption) = visit().await {
                break interruption;
            }
        }
    };
    tokio::select! {
        biased;
        interruption = interrupted => Err(interruption),
        done = work => done,
    }
}

pub(crate) async fn run_to_end(command: &mut Command, within: Duration) -> Outcome<Output> {
    let mut running = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut told, mut progress) = (Vec::new(), running.stderr.take().ok_or("the engine has no standard error")?);
    let ended = timeout(within, join(progress.read_to_end(&mut told), running.wait_with_output())).await;
    let (read, output) = ended.map_err(|error| {
        let events = String::from_utf8_lossy(&told).lines().map(str::to_owned).collect_vec();
        let last = events.iter().skip(events.len().saturating_sub(40)).join("\n");
        format!("{:?} after {within:?}: {error}. The last it told:\n{last}", command.as_std().get_args().collect_vec())
    })?;
    read?;
    Ok(Output { stderr: told, ..output? })
}

pub(crate) async fn eventually<T>(visit: impl AsyncFn() -> Outcome<T>) -> Outcome<T> {
    let started = Instant::now();
    loop {
        match visit().await {
            Err(_) if started.elapsed() < WITHIN => sleep(Duration::from_millis(200)).await,
            settled => break settled,
        }
    }
}

// --- [REPORTS]

pub(crate) fn field<'report>(report: &'report drift::Report, address: &Address, name: &str) -> Option<&'report Field> {
    report.differences.iter().filter(|item| &item.address == address).flat_map(|item| &item.fields).find(|item| item.name == name)
}

pub(crate) fn handover<'events>(events: &'events [String], former: &str, next: &str) -> Vec<&'events str> {
    events
        .iter()
        .filter_map(|event| {
            let mut parts = event.split_ascii_whitespace();
            let (action, id) = (parts.next()?, parts.next()?);
            ((action == "die" && id == former) || (action == "start" && id == next)).then_some(action)
        })
        .collect()
}

// --- [DEFINITIONS]

pub(crate) fn app(name: &str, resources: &Value, processes: &Value) -> Value {
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "resources": resources, "processes": processes })
}

pub(crate) fn unrouted(word: &str) -> Value {
    json!({ "entry": ["sh", "-c", format!("mkdir -p /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www")], "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL", "within": "1s" } } })
}

pub(crate) fn answering(word: &str) -> Value { with(unrouted(word), &json!({ "port": 8080 })) }

// --- [ENGINE]

fn asset() -> Result<&'static str, String> {
    match env::consts::ARCH {
        "x86_64" => Ok("zirbana-linux-x64"),
        "aarch64" => Ok("zirbana-linux-arm64"),
        arch => Err(format!("no Linux engine for {arch}")),
    }
}

fn installed_engine(assets: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let (asset, digests) = (asset()?, fs_err::read_to_string(assets.join(CHECKSUMS))?);
    let checksum = digests.lines().find_map(|line| line.strip_suffix(asset)?.strip_suffix("  ")).ok_or("the assets state no digest of this engine")?;
    let (version, engine) = (format!("{}+{}-linux-musl.{checksum}", env!("CARGO_PKG_VERSION"), env::consts::ARCH), fs_err::canonicalize(assets.join(asset))?);
    fs_err::set_permissions(&engine, Permissions::from_mode(0o755))?;
    let installed = EngineHome::System.path(Location::Engine { version: &version });
    Ok(vec![format!("--volume={}:{}:ro", engine.display(), installed.display())])
}

async fn bundle(folder: &Path) -> Result<Vec<String>, Box<dyn Error>> {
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

pub(crate) fn internet() -> impl Iterator<Item = (&'static str, OsString)> {
    ["https_proxy", "NO_PROXY", "SSL_CERT_FILE", "NETBIRD_TOKEN", "DIGITALOCEAN_TOKEN", "CLOUDFLARE_API_TOKEN"].into_iter().filter_map(|name| Some((name, env::var_os(name)?)))
}
