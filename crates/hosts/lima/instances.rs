use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use backon::{ConstantBuilder, Retryable};
use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use futures::future::{OptionFuture, join_all};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_filesystem::existing;

use crate::events::{AgentStatus, Requirement, latest};
use crate::limactl::{Capabilities, Lima, LimaError, undecodable};
use crate::template::{Allocation, Driver, Template};

// --- [VALUES] --------------------------------------------------------------------------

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
    files_of_lost_agent: Vec<PathBuf>,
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

    fn forget_lost_agent(&self) -> io::Result<()> { self.files_of_lost_agent.iter().try_for_each(|file| existing(fs_err::remove_file(file)).map(drop)) }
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
#[serde(rename_all = "camelCase")]
struct Listing {
    name: String,
    dir: PathBuf,
    status: ListedStatus,
    causes: Vec<String>,
    vm_type: Driver,
    #[serde(default, rename = "hostAgentPID")]
    agent: u32,
    #[serde(default, rename = "driverPID")]
    process: u32,
    cpus: Option<NonZero<u16>>,
    memory: Option<NonZero<u64>>,
    disk: Option<NonZero<u64>>,
    config: Option<Map<String, Value>>,
    user: Option<String>,
    ssh_address: Option<String>,
    ssh_local_port: Option<NonZero<u16>>,
    protected: bool,
}

impl Listing {
    fn login(self, identity: PathBuf) -> Option<Login> {
        let Self { status: ListedStatus::Running, dir, user: Some(user), ssh_address: Some(address), ssh_local_port: Some(port), .. } = self else { return None };
        Some(Login { address, port, user, identity, known_hosts: dir.join("ssh.known_hosts") })
    }

    async fn inspect(self) -> Result<Option<Instance>, LimaError> {
        let Self { name, dir: directory, status, causes, vm_type: driver, agent, process, cpus, memory, disk, config, protected: is_protected, .. } = self;
        let (Some(cpus), Some(memory), Some(disk), Some(config)) = (cpus, memory, disk, config) else {
            let Some(mut entries) = existing(fs_err::tokio::read_dir(&directory).await)? else { return Ok(None) };
            return match entries.next_entry().await? {
                None => Ok(None),
                Some(_) => Err(LimaError::Invalid { instance: name, errors: causes }),
            };
        };
        let file = directory.join("lima.yaml");
        let Some(configuration) = existing(fs_err::tokio::read(&file).await)? else { return Ok(None) };
        let immutable = config.into_iter().filter(|(setting, _)| IMMUTABLE.contains(&setting.as_str()));
        let settings = iter::chain(decode(&configuration).map_err(undecodable(&file.display().to_string()))?, immutable).collect();
        let modified = async |file: &str| existing(fs_err::tokio::metadata(directory.join(file)).await)?.map(|metadata| metadata.modified()).transpose();
        let reported = latest(&directory.join("ha.stdout.log")).await?;
        let is_unreachable = matches!(status, ListedStatus::Broken) && agent != 0 && reported.is_some();
        let is_lost = is_unreachable && UnixStream::connect(directory.join("ha.sock")).await.is_err_and(|refused| refused.kind() == ErrorKind::ConnectionRefused);
        let is_alive = |pid: u32| pid != 0 && !(is_lost && pid == agent);
        let files = iter::chain(["ha.pid".to_owned(), "ha.sock".to_owned()], (process == agent).then(|| format!("{driver}.pid")));
        let files_of_lost_agent = files.filter(|_| is_lost).map(|file| directory.join(file)).collect();
        let settled = match (status, reported) {
            (ListedStatus::Stopped, _) => Some(Status::Stopped),
            (ListedStatus::Running, Some(AgentStatus { running: true, degraded: true, errors, .. })) => Some(Status::Degraded { errors }),
            (ListedStatus::Running, Some(AgentStatus { running: true, .. })) => {
                let times = modified("ha.pid").await?.zip(modified("lima.yaml").await?);
                times.map(|(started, edited)| if edited > started { Status::Outdated } else { Status::Running })
            }
            (ListedStatus::Broken, _) if is_alive(agent) => None,
            (ListedStatus::Broken, _) if is_alive(process) => Some(Status::Orphaned),
            (ListedStatus::Broken, _) if is_lost => Some(Status::Stopped),
            (ListedStatus::Broken, _) => return Err(LimaError::Invalid { instance: name, errors: causes }),
            (ListedStatus::Running | ListedStatus::Other, _) => None,
        };
        match settled {
            Some(status) => Ok(Some(Instance { name, directory, status, driver, allocation: Allocation { cpus, memory }, disk, is_protected, settings, files_of_lost_agent })),
            None => Err(LimaError::Busy { instance: name, errors: causes }),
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
            Change::Restart(settings) => with_settings(lima.command(&["restart", "--tty=false", &name]), &settings)?,
            Change::Start(settings) => with_settings(lima.start_command(&name), &settings)?,
            Change::Create(settings) => {
                existing(fs_err::tokio::remove_dir(lima.directory(&name).await?).await)?;
                lima.run(&["create", "--name", &name, "--tty=false", "-"], encode(&settings)?.as_bytes()).await?;
                lima.start_command(&name)
            }
        };
        lima.follow(&name, command, progress).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lima {
    const LISTING: &str =
        r#"{"user":{{with .Config}}{{json .User.Name}}{{else}}null{{end}},"causes":[{{range $index, $error := .Errors}}{{if $index}},{{end}}{{json $error.Error}}{{end}}],{{slice (json .) 1}}"#;

    // --- [OBSERVATIONS]

    pub async fn instances(&self) -> Result<Vec<Result<Instance, LimaError>>, LimaError> {
        let listings = self.lines::<Listing>(&["list", "--format", Self::LISTING]).await?;
        Ok(join_all(listings.into_iter().map(Listing::inspect)).await.into_iter().filter_map(Result::transpose).collect())
    }

    pub async fn instance(&self, name: &str, within: Duration) -> Result<Option<Instance>, LimaError> {
        let mut reasons = Vec::new();
        let pauses = ConstantBuilder::default().with_delay(Duration::from_millis(500)).without_max_times();
        let settling = (|| self.observe(name)).retry(pauses).when(|failure| matches!(failure, LimaError::Busy { .. })).notify(|failure, _| {
            let LimaError::Busy { errors, .. } = failure else { return };
            reasons.clone_from(errors);
        });
        let settled = timeout(within, settling).await;
        settled.unwrap_or_else(|_| Err(LimaError::Busy { instance: name.to_owned(), errors: reasons }))
    }

    pub async fn login(&self, name: &str) -> Result<Login, LimaError> {
        let (listing, capabilities) = tokio::join!(self.listing(name), self.capabilities());
        let Capabilities { identity, .. } = capabilities?;
        listing?.and_then(|listing| listing.login(identity)).ok_or_else(|| LimaError::NotRunning { instance: name.to_owned() })
    }

    async fn listing(&self, name: &str) -> Result<Option<Listing>, LimaError> {
        let listings = self.lines::<Listing>(&["list", "--format", Self::LISTING]).await?;
        Ok(listings.into_iter().find(|listing| listing.name == name))
    }

    async fn observe(&self, name: &str) -> Result<Option<Instance>, LimaError> { OptionFuture::from(self.listing(name).await?.map(Listing::inspect)).await.transpose().map(Option::flatten) }

    async fn confirm(&self, name: &str, expected: Option<&Instance>) -> Result<(), LimaError> {
        (self.observe(name).await?.as_ref() == expected).ok_or_else(|| LimaError::Changed { instance: name.to_owned() })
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
        let (unset, declared) = template.settings(inherited.as_deref())?;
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

    pub async fn stop(&self, name: &str) -> Result<(), LimaError> {
        let observed = self.observe(name).await;
        observed.iter().flatten().try_for_each(Instance::forget_lost_agent)?;
        let force: &[&str] = match observed {
            Ok(None | Some(Instance { status: Status::Stopped, .. })) => return Ok(()),
            Ok(Some(Instance { status: Status::Orphaned, .. })) => &["--force"],
            Ok(Some(Instance { status: Status::Running | Status::Outdated | Status::Degraded { .. }, .. })) | Err(_) => &[],
        };
        match self.run(&[&["stop"][..], force, &[name]].concat(), &[]).await {
            Err(refused) if !matches!(self.observe(name).await, Ok(None | Some(Instance { status: Status::Stopped, .. }))) => Err(refused),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    pub async fn remove(&self, instance: &Instance) -> Result<(), LimaError> {
        self.confirm(&instance.name, Some(instance)).await?;
        instance.forget_lost_agent()?;
        let force: &[&str] = match instance.status {
            Status::Stopped => &[],
            Status::Orphaned | Status::Running | Status::Outdated | Status::Degraded { .. } => &["--force"],
        };
        self.run(&[&["delete"][..], force, &[instance.name.as_str()]].concat(), &[]).await.map(drop)
    }
}

fn with_settings(mut command: Command, settings: &Map<String, Value>) -> io::Result<Command> {
    const BYTES_PER_ARGUMENT: usize = 3 << 14;
    let encoded = (!settings.is_empty()).then(|| encode(settings)).transpose()?;
    let expressions = encoded.iter().flat_map(|yaml| {
        let parts = yaml.as_bytes().chunks(BYTES_PER_ARGUMENT).map(|part| format!(r#"--set=($settings + "{}") as $settings"#, Base64Display::new(part, &STANDARD)));
        iter::once(r#"--set="" as $settings"#.to_owned()).chain(parts).chain(["--set=. += ($settings | @base64d | from_yaml)".to_owned()])
    });
    command.args(expressions);
    Ok(command)
}

fn decode(yaml: &[u8]) -> io::Result<Map<String, Value>> { serde_saphyr::from_slice(yaml).map_err(io::Error::other) }
fn encode(settings: &Map<String, Value>) -> io::Result<String> { serde_saphyr::to_string_with_options(settings, serde_saphyr::ser_options! { quote_all: true }).map_err(io::Error::other) }
