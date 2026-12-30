use core::cmp::Ordering;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use futures::future::{OptionFuture, join_all};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_filesystem::existing;

use crate::events::{AgentStatus, Requirement, latest};
use crate::limactl::{Lima, LimaError, undecodable};
use crate::template::{Allocation, Driver, Template};

// --- [VALUES] --------------------------------------------------------------------------

const LISTING: &str = r#"{"instance":{{json .}},"errors":[{{range $index, $error := .Errors}}{{if $index}},{{end}}{{json $error.Error}}{{end}}]}"#;

const IMMUTABLE: [&str; 3] = ["arch", "os", "vmType"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Stopped,
    Orphaned,
    Running,
    Outdated,
    Degraded { errors: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub name: String,
    pub directory: PathBuf,
    pub status: Status,
    pub driver: Driver,
    pub allocation: Allocation,
    pub disk: NonZero<u64>,
    pub is_protected: bool,
    pub settings: Map<String, Value>,
}

impl Instance {
    fn change(&self, mut declared: Map<String, Value>) -> Result<Change, LimaError> {
        let current = |setting: &str| self.settings.get(setting).unwrap_or(&Value::Null);
        declared.retain(|setting, value| setting != "images" && value != current(setting));
        let immutable = IMMUTABLE.into_iter().find_map(|setting| declared.remove(setting).filter(|value| !value.is_null() && value != "default").and(Some(setting)));
        match (immutable, &self.status) {
            (Some(setting), _) => Err(LimaError::Immutable { instance: self.name.clone(), setting: setting.to_owned(), current: current(setting).clone() }),
            (None, Status::Running) if declared.is_empty() => Ok(Change::Unchanged),
            (None, Status::Running | Status::Outdated | Status::Degraded { .. }) => Ok(Change::Restart(declared)),
            (None, Status::Stopped | Status::Orphaned) => Ok(Change::Start(declared)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub address: String,
    pub port: NonZero<u16>,
    pub user: String,
    pub identity: PathBuf,
    pub known_hosts: PathBuf,
}

#[derive(Deserialize)]
enum ListedStatus {
    Running,
    Stopped,
    Broken,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct User {
    name: String,
}

#[derive(Deserialize)]
struct Configuration {
    user: User,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedInstance {
    name: String,
    dir: PathBuf,
    status: ListedStatus,
    vm_type: Driver,
    #[serde(default, rename = "hostAgentPID")]
    agent: u32,
    #[serde(default, rename = "driverPID")]
    process: u32,
    cpus: Option<NonZero<u16>>,
    memory: Option<NonZero<u64>>,
    disk: Option<NonZero<u64>>,
    config: Option<Configuration>,
    ssh_address: Option<String>,
    ssh_local_port: Option<NonZero<u16>>,
    #[serde(rename = "IdentityFile")]
    identity: PathBuf,
    protected: bool,
}

impl ListedInstance {
    async fn stale_files(&self) -> io::Result<Vec<PathBuf>> {
        let is_unreachable = self.agent != 0 && matches!(self.status, ListedStatus::Broken);
        let is_refused = is_unreachable && UnixStream::connect(self.dir.join("ha.sock")).await.is_err_and(|refused| refused.kind() == ErrorKind::ConnectionRefused);
        let is_stale = is_refused && latest(&self.dir.join("ha.stdout.log")).await?.is_some();
        let driver = (self.process == self.agent).then(|| format!("{}.pid", self.vm_type));
        let files = iter::chain(["ha.pid".to_owned(), "ha.sock".to_owned()], driver).map(|file| self.dir.join(file));
        Ok(files.filter(|_| is_stale).collect())
    }

    fn login(self) -> Option<Login> {
        let Self { status: ListedStatus::Running, dir, config: Some(Configuration { user: User { name: user }, .. }), ssh_address: Some(address), ssh_local_port: Some(port), identity, .. } = self
        else {
            return None;
        };
        Some(Login { address, port, user, identity, known_hosts: dir.join("ssh.known_hosts") })
    }
}

#[derive(Deserialize)]
struct Listing {
    instance: ListedInstance,
    errors: Vec<String>,
}

impl Listing {
    const fn is_stopped(&self) -> bool { matches!(self.instance.status, ListedStatus::Stopped) }

    async fn inspect(self) -> Result<Option<Instance>, LimaError> {
        let has_stale_agent = !self.instance.stale_files().await?.is_empty();
        let Self { instance: ListedInstance { name, dir: directory, status, vm_type: driver, agent, process, cpus, memory, disk, config, protected: is_protected, .. }, errors } = self;
        let (Some(cpus), Some(memory), Some(disk), Some(config)) = (cpus, memory, disk, config) else {
            let Some(mut entries) = existing(fs_err::tokio::read_dir(&directory).await)? else { return Ok(None) };
            return match entries.next_entry().await? {
                None => Ok(None),
                Some(_) => Err(LimaError::Invalid { instance: name, errors }),
            };
        };
        let file = directory.join("lima.yaml");
        let Some(configuration) = existing(fs_err::tokio::read(&file).await)? else { return Ok(None) };
        let immutable = config.settings.into_iter().filter(|(setting, _)| IMMUTABLE.contains(&setting.as_str()));
        let settings = iter::chain(decode(&configuration).map_err(undecodable(&file.display().to_string()))?, immutable).collect();
        let modified = async |file: &str| existing(fs_err::tokio::metadata(directory.join(file)).await)?.map(|metadata| metadata.modified()).transpose();
        let settled = match (status, latest(&directory.join("ha.stdout.log")).await?) {
            (ListedStatus::Stopped, _) => Some(Status::Stopped),
            (ListedStatus::Running, Some(AgentStatus { running: true, degraded: true, errors, .. })) => Some(Status::Degraded { errors }),
            (ListedStatus::Running, Some(AgentStatus { running: true, .. })) => modified("ha.pid").await?.zip(modified("lima.yaml").await?).map(|(started, edited)| match edited.cmp(&started) {
                Ordering::Greater => Status::Outdated,
                Ordering::Less | Ordering::Equal => Status::Running,
            }),
            (ListedStatus::Broken, _) if agent == 0 && process == 0 => return Err(LimaError::Invalid { instance: name, errors }),
            (ListedStatus::Broken, _) if has_stale_agent && (process == 0 || process == agent) => Some(Status::Stopped),
            (ListedStatus::Broken, _) if has_stale_agent || agent == 0 => Some(Status::Orphaned),
            (ListedStatus::Running | ListedStatus::Broken | ListedStatus::Other, _) => None,
        };
        match settled {
            Some(status) => Ok(Some(Instance { name, directory, status, driver, allocation: Allocation { cpus, memory }, disk, is_protected, settings })),
            None => Err(LimaError::Busy { instance: name, errors }),
        }
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Create(Map<String, Value>),
    Start(Map<String, Value>),
    Restart(Map<String, Value>),
    Unchanged,
}

#[must_use]
#[derive(Debug)]
pub struct Plan<'lima> {
    pub mut(self) change: Change,
    lima: &'lima Lima,
    name: String,
    instance: Option<Instance>,
}

impl Plan<'_> {
    pub fn with_restart(self) -> Self {
        let change = match self.change {
            Change::Unchanged => Change::Restart(Map::new()),
            change => change,
        };
        Self { change, ..self }
    }

    pub async fn apply(self, progress: impl FnMut(Requirement)) -> Result<(), LimaError> {
        let Self { change, lima, name, instance } = self;
        lima.confirm(&name, instance.as_ref()).await?;
        let command = match change {
            Change::Unchanged => return Ok(()),
            Change::Restart(settings) => lima.with_settings("restart", &name, &settings)?,
            Change::Create(settings) => {
                let leftover = lima.listing(&name).await?.map(|listing| fs_err::tokio::remove_dir(listing.instance.dir));
                OptionFuture::from(leftover).await.transpose()?;
                lima.run(&["create", "--name", &name, "--tty=false", "-"], encode(&settings)?.as_bytes()).await?;
                lima.start_command(&name)
            }
            Change::Start(settings) => {
                let editing = (!settings.is_empty()).then(|| lima.with_settings("edit", &name, &settings)).transpose()?.map(|edit| lima.complete(edit, &[]));
                OptionFuture::from(editing).await.transpose()?;
                lima.start_command(&name)
            }
        };
        lima.follow(&name, command, progress).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lima {
    // --- [OBSERVATIONS]

    async fn listing(&self, name: &str) -> Result<Option<Listing>, LimaError> {
        let listings = self.lines::<Listing>(&["list", "--format", LISTING]).await?;
        Ok(listings.into_iter().find(|listing| listing.instance.name == name))
    }

    async fn observe(&self, name: &str) -> Result<Option<Instance>, LimaError> { OptionFuture::from(self.listing(name).await?.map(Listing::inspect)).await.transpose().map(Option::flatten) }

    async fn confirm(&self, name: &str, expected: Option<&Instance>) -> Result<(), LimaError> {
        (self.observe(name).await?.as_ref() == expected).ok_or_else(|| LimaError::Changed { instance: name.to_owned() })
    }

    pub async fn instances(&self) -> Result<Vec<Result<Instance, LimaError>>, LimaError> {
        let listings = self.lines::<Listing>(&["list", "--format", LISTING]).await?;
        Ok(join_all(listings.into_iter().map(Listing::inspect)).await.into_iter().filter_map(Result::transpose).collect())
    }

    pub async fn instance(&self, name: &str, within: Duration) -> Result<Option<Instance>, LimaError> {
        let mut busy = LimaError::Busy { instance: name.to_owned(), errors: Vec::new() };
        let settling = async {
            loop {
                match self.observe(name).await {
                    Err(answer @ LimaError::Busy { .. }) => busy = answer,
                    settled => break settled,
                }
                sleep(Duration::from_millis(500)).await;
            }
        };
        let settled = timeout(within, settling).await;
        settled.unwrap_or(Err(busy))
    }

    pub async fn login(&self, name: &str) -> Result<Login, LimaError> {
        let login = self.listing(name).await?.and_then(|listing| listing.instance.login());
        login.ok_or_else(|| LimaError::NotRunning { instance: name.to_owned() })
    }

    // --- [CHANGES]

    pub async fn plan(&self, name: &str, within: Duration, template: &Template) -> Result<Plan<'_>, LimaError> {
        let instance = self.instance(name, within).await?;
        let inherited = match &instance {
            Some(Instance { directory, .. }) => {
                let base = directory.with_file_name("_config").join("base.yaml");
                fs_err::tokio::try_exists(&base).await?.then_some(base)
            }
            None => self.directory(name).await.map(|_| None)?,
        };
        let (unset, declared) = template.settings(inherited.as_deref());
        let embedded = self.run(&["template", "copy", "--embed-all", "-", "-"], encode(&declared)?.as_bytes()).await?;
        let change = match &instance {
            Some(instance) => instance.change(iter::chain(unset, decode(&embedded).map_err(undecodable("limactl template"))?).collect())?,
            None => Change::Create(declared),
        };
        Ok(Plan { change, lima: self, name: name.to_owned(), instance })
    }

    pub async fn resume(&self, name: &str, within: Duration) -> Result<Option<Plan<'_>>, LimaError> {
        let Some(instance) = self.instance(name, within).await? else { return Ok(None) };
        Ok(Some(Plan { change: instance.change(Map::new())?, lima: self, name: name.to_owned(), instance: Some(instance) }))
    }

    fn with_settings(&self, operation: &str, name: &str, settings: &Map<String, Value>) -> Result<Command, LimaError> {
        const BYTES_PER_ARGUMENT: usize = 3 << 14;
        let encoded = (!settings.is_empty()).then(|| encode(settings)).transpose()?;
        let expressions = encoded.iter().flat_map(|yaml| {
            let parts = yaml.as_bytes().chunks(BYTES_PER_ARGUMENT).map(|part| format!(r#"--set=($settings + "{}") as $settings"#, Base64Display::new(part, &STANDARD)));
            iter::once(r#"--set="" as $settings"#.to_owned()).chain(parts).chain(["--set=. += ($settings | @base64d | from_yaml)".to_owned()])
        });
        let mut command = self.command(&[operation, "--tty=false", name]);
        command.args(expressions);
        Ok(command)
    }

    async fn discard_stale_agent(&self, name: &str) -> Result<Option<Listing>, LimaError> {
        let listing = self.listing(name).await?;
        let files = OptionFuture::from(listing.as_ref().map(|listing| listing.instance.stale_files())).await.transpose()?.unwrap_or_default();
        match files.as_slice() {
            [] => Ok(listing),
            files => {
                files.iter().try_for_each(|file| existing(fs_err::remove_file(file)).map(drop))?;
                self.listing(name).await
            }
        }
    }

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> {
        let force: &[&str] = match self.discard_stale_agent(name).await? {
            Some(Listing { instance: ListedInstance { status: ListedStatus::Broken, agent: 0, process: 1.., .. }, .. }) => &["--force"],
            Some(listing) if !listing.is_stopped() => &[],
            Some(_) | None => return Ok(()),
        };
        match self.run(&[&["stop"][..], force, &[name]].concat(), &[]).await {
            Err(refused) if !self.listing(name).await.is_ok_and(|listing| listing.as_ref().is_none_or(Listing::is_stopped)) => Err(refused),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    pub async fn remove(&self, instance: &Instance) -> Result<(), LimaError> {
        self.confirm(&instance.name, Some(instance)).await?;
        self.discard_stale_agent(&instance.name).await?;
        let force: &[&str] = match instance.status {
            Status::Stopped => &[],
            Status::Orphaned | Status::Running | Status::Outdated | Status::Degraded { .. } => &["--force"],
        };
        self.run(&[&["delete"][..], force, &[instance.name.as_str()]].concat(), &[]).await.map(drop)
    }
}

// --- [CODEC]

fn decode(yaml: &[u8]) -> io::Result<Map<String, Value>> { serde_saphyr::from_slice(yaml).map_err(io::Error::other) }

fn encode(settings: &Map<String, Value>) -> io::Result<String> { serde_saphyr::to_string_with_options(settings, serde_saphyr::ser_options! { quote_all: true }).map_err(io::Error::other) }
