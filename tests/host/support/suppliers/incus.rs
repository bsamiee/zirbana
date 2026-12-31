use core::error::Error;
use std::collections::BTreeMap;
use std::env::consts::ARCH;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, nonpoison};

use axum::Router;
use axum::body::Body;
use http::{HeaderMap, Method, StatusCode, Uri};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::net::UnixListener;
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};
use tokio::task::spawn_blocking;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, Shelf, reply};
use zirbana_docker_tests::{SystemContainer, docker};
use zirbana_faults::Failpoint;

use super::{Change, Servers};
use crate::support::checkout::with;
use crate::support::deployment::Deployment;
use crate::support::machines::{Interception, Machine, Relay, beside, load_module};

// --- [VALUES] --------------------------------------------------------------------------

const CARD: &str = "eth0";

const HARDWARE_ADDRESS: &str = "10:66:6a:00:00:01";

const IMAGE: &str = "debian";

const PLUG: &str = r#"
    command -v udevadm || { apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -yqq --no-install-recommends --option DPkg::Lock::Timeout=60 udev; }
    mkdir -p /etc/udev/rules.d /dev/disk/by-id
    printf 'SUBSYSTEM=="block", KERNEL=="zram%s", IMPORT{builtin}="blkid", ENV{ID_FS_UUID_ENC}=="?*", SYMLINK+="disk/by-uuid/$env{ID_FS_UUID_ENC}"\n' "$1" >"/etc/udev/rules.d/61-zram$1.rules"
    systemctl start systemd-udevd.service
    udevadm control --reload
    IFS=: read -r major minor <"/sys/block/zram$1/dev"
    test -b "/dev/zram$1" || mknod "/dev/zram$1" b "$major" "$minor"
    udevadm trigger --settle --action=add "/sys/block/zram$1"
    label=$(printf %s "$2" | sed 's/-/--/g; s#/#-#g')
    test "${#label}" -le 14 || label=$(printf %s "$label" | sha256sum | cut -c 1-64 | tr a-f A-F | basenc --base16 --decode | basenc --base64url | cut -c 1-14)
    ln -sfn "../../zram$1" "/dev/disk/by-id/virtio-incus_$label""#;

const UNPLUG: &str = r#"rm -f "/dev/zram$1" "/etc/udev/rules.d/61-zram$1.rules" && udevadm control --reload && find /dev/disk -lname "*/zram$1" -delete"#;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Incus {
    project: Project,
    socket: PathBuf,
    relay: Relay,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

impl Incus {
    pub(crate) const LARGEST: u32 = 4;

    pub(crate) const POOL: &str = "default";

    pub(crate) async fn serve<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Result<Self, Box<dyn Error>> {
        let account = Shelf::incus(|objects| {
            objects.stock("server", "", &json!({ "environment": { "kernel_architecture": ARCH, "server_clustered": false } }));
            objects.stock("resources", "resources", &json!({ "cpu": { "architecture": ARCH, "total": 64 }, "memory": { "total": 1_u64 << 38, "used": 0 } }));
            objects.stock("state", "projects/default/state", &json!({ "resources": {} }));
            objects.stock("images", &format!("images/{IMAGE}"), &json!({ "fingerprint": IMAGE }));
        });
        account.reset().await?;
        let systems = shop.machines.each_ref().map(|machine| (machine.name().to_owned(), machine.system.clone()));
        let project = Project { account: account.into(), servers: Servers::new(shop, systems), drives: Arc::default(), power: Arc::default() };
        for machine in &shop.machines {
            project.send(Method::POST, "instances", &json!({ "name": machine.name() })).await?;
        }
        let [socket, upstream] = ["incus.sock", "instances.sock"].map(|name| shop.sockets.path().join(name));
        let answering = project.clone();
        let router = Router::new().fallback(async move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let mut request = Request::new(body);
            (*request.method_mut(), *request.uri_mut(), *request.headers_mut()) = (method, uri, headers);
            answering.answer(request).await.map(Body::from)
        });
        let serving = beside(|| Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&upstream)?, router).into_future()))))?;
        let relay = Relay::start(socket.as_path().into(), upstream.into())?;
        Ok(Self { project, socket, relay, _serving: serving })
    }

    // --- [DEFINITIONS]

    pub(crate) fn declaration(&self, machine: &Machine, origin: &str) -> Value { with(machine.declaration(), &json!({ (origin): machine.name(), "capacity": self.capacity(&json!({})) })) }

    pub(crate) fn order(&self, name: &str) -> Value {
        let is_private = self.project.servers.network.subnet().network().is_private();
        json!({ "id": format!("machine:{name}"), "capacity": self.capacity(&json!({ "launch": { "image": IMAGE } })), "connection": { "user": "deploy", "private": is_private } })
    }

    fn capacity(&self, options: &Value) -> Value { json!({ "incus.machine": with(json!({ "endpoint": { "unix": self.socket }, "project": "default" }), options) }) }

    // --- [SERVERS]

    pub(crate) fn server(&self, machine: &str) -> Result<SystemContainer, Box<dyn Error>> { Ok(self.instance(machine)?.1) }

    pub(crate) async fn configure(&self, machine: &str, settings: &Value) -> Result<(), Box<dyn Error>> {
        self.project.send(Method::PATCH, &format!("instances/{}", self.instance(machine)?.0), settings).await?;
        Ok(())
    }

    pub(crate) async fn readdress(&self, machine: &str) -> Result<(), Box<dyn Error>> { Ok(self.project.servers.readdress(&self.instance(machine)?.0).await?) }

    pub(crate) async fn lose(&self, machine: &str) -> Result<(), Box<dyn Error>> {
        let (name, _) = self.instance(machine)?;
        self.project.servers.remove(&name).await?;
        self.project.send(Method::DELETE, &format!("instances/{name}"), &Value::Null).await?;
        Ok(())
    }

    fn instance(&self, machine: &str) -> Result<(String, SystemContainer), Box<dyn Error>> {
        let servers = self.project.servers.all().into_iter().filter(|(_, system)| system.hostname == machine);
        Ok(servers.exactly_one().map_err(|found| format!("{} servers of {machine}", found.count()))?)
    }

    pub(crate) async fn hold(&self) -> OwnedRwLockWriteGuard<()> { Arc::clone(&self.project.power).write_owned().await }

    pub(crate) fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> {
        self.relay.intercept(point, is_effect)
    }
}

#[derive(Debug, Clone)]
struct Project {
    account: Arc<Shelf>,
    servers: Servers<String>,
    drives: Arc<nonpoison::Mutex<BTreeMap<String, Drive>>>,
    power: Arc<RwLock<()>>,
}

#[derive(Debug)]
struct Drive {
    index: String,
    holder: Option<String>,
}

struct Wiring {
    volume: String,
    index: String,
    label: Option<String>,
}

impl Project {
    // --- [DRIVES]

    async fn add_drive(&self, size: String) -> Result<String, Box<dyn Error + Send + Sync>> {
        const ADD: &str = r#"read -r index </sys/class/zram-control/hot_add && echo "${1%B}" >"/sys/block/zram$index/disksize" && echo "$index""#;
        let system = self.servers.all().into_values().next().ok_or("no machine can add a drive")?;
        let adding = spawn_blocking(move || {
            load_module("zram")?;
            system.exec(&["sh", "-ec", ADD, "sh", &size], "")
        });
        Ok(adding.await??)
    }

    fn rewired(&self, holder: &str, devices: &BTreeMap<String, BTreeMap<String, String>>) -> Vec<Wiring> {
        let mut drives = self.drives.lock();
        let wirings = drives.iter_mut().filter_map(|(volume, drive)| {
            let label = devices.iter().find(|(_, device)| device.get("source") == Some(volume)).map(|(label, _)| label.clone());
            let is_held = drive.holder.as_deref() == Some(holder);
            (label.is_some() != is_held).then(|| {
                drive.holder = label.as_ref().map(|_| holder.to_owned());
                Wiring { volume: volume.clone(), index: drive.index.clone(), label }
            })
        });
        wirings.collect()
    }

    async fn wire(&self, holder: &str, Wiring { volume, index, label }: Wiring) -> Result<(), Box<dyn Error + Send + Sync>> {
        let (system, users) = (self.servers.get(&holder.to_owned()).ok_or("the instance has no machine")?, label.iter().map(|_| format!("/1.0/instances/{holder}")).collect::<Vec<_>>());
        let wiring = spawn_blocking(move || match &label {
            Some(label) => system.exec(&["sh", "-ec", PLUG, "sh", &index, label], ""),
            None if system.is_running()? => system.exec(&["sh", "-ec", UNPLUG, "sh", &index], ""),
            None => {
                let nothing = NamedTempFile::new()?;
                docker(&["cp", &nothing.path().display().to_string(), &format!("{}:/etc/udev/rules.d/61-zram{index}.rules", system.container)], "")
            }
        });
        wiring.await??;
        self.send(Method::PATCH, &format!("storage-pools/{}/volumes/custom/{volume}", Incus::POOL), &json!({ "used_by": users })).await?;
        Ok(())
    }

    // --- [ANSWERS]

    async fn answer(&self, request: Request<Bytes>) -> Reply { self.respond(request).await.unwrap_or_else(|failure| failed(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string())) }

    async fn respond(&self, request: Request<Bytes>) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let path = request.uri().path().trim_start_matches("/1.0/").to_owned();
        let known = |name: &str| Some(name.to_owned()).filter(|name| self.servers.get(name).is_some());
        match (request.method().clone(), path.split('/').collect::<Vec<_>>().as_slice()) {
            (Method::GET, ["instances", ..]) => {
                self.report().await?;
                Ok(self.account.answer(request).await)
            }
            (Method::POST, ["instances"]) => self.order(request).await,
            (Method::PUT, ["instances", name, "state"]) if let Some(name) = known(name) => {
                let change = match read::<StateChange>(request.body())? {
                    StateChange { action: Action::Start, .. } => Change::Start,
                    StateChange { action: Action::Stop, force: false } => Change::Stop,
                    StateChange { action: Action::Stop, force: true } => Change::Cut,
                };
                let project = self.clone();
                let changing = async move {
                    let _turn = project.power.read().await;
                    Ok(project.servers.change(&name, change).await?)
                };
                self.begin(path.trim_start_matches("instances/").trim_end_matches("/state"), changing).await
            }
            (Method::PUT | Method::PATCH, ["instances", _])
                if read::<Value>(request.body())?.pointer("/config/limits.cpu").and_then(Value::as_str).and_then(|cpus| cpus.parse().ok()) > Some(Incus::LARGEST) =>
                Ok(failed(StatusCode::BAD_REQUEST, "the project allows no more CPUs")),
            (Method::PUT | Method::PATCH, ["instances", name]) if let Some(name) = known(name) => {
                let answer = self.account.answer(request).await;
                if !answer.status().is_success() {
                    return Ok(answer);
                }
                let changed = self.account.change(|objects| objects.get(&format!("instances/{name}")).cloned());
                let Wired { devices } = serde_path_to_error::deserialize(changed.unwrap_or_default())?;
                let (project, wirings) = (self.clone(), self.rewired(&name, &devices.unwrap_or_default()));
                if wirings.is_empty() {
                    return Ok(answer);
                }
                self.begin(&name.clone(), async move {
                    for wiring in wirings {
                        project.wire(&name, wiring).await?;
                    }
                    Ok(())
                })
                .await
            }
            (Method::POST, ["storage-pools", _, "volumes", "custom"]) => {
                let Volume { name, config: Extent { size } } = read(request.body())?;
                let answer = self.account.answer(request).await;
                if answer.status().is_success() {
                    let index = self.add_drive(size).await?;
                    self.drives.lock().insert(name, Drive { index, holder: None });
                }
                Ok(answer)
            }
            (Method::DELETE, ["instances", name]) if let Some(name) = known(name) => {
                let project = self.clone();
                let removing = async move {
                    project.servers.remove(&name).await?;
                    project.account.answer(request).await;
                    Ok(())
                };
                self.begin(path.trim_start_matches("instances/"), removing).await
            }
            _ => Ok(self.account.answer(request).await),
        }
    }

    async fn order(&self, request: Request<Bytes>) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let Order { name, description, config: Settings { user_data } } = read(request.body())?;
        let answer = self.account.answer(request).await;
        if !answer.status().is_success() {
            return Ok(answer);
        }
        let (project, hostname) = (self.clone(), description.split('.').next().unwrap_or_default().to_owned());
        let instance = format!("instances/{name}");
        self.begin(&name.clone(), async move {
            let ordered = project.servers.order(name, hostname, &user_data).await;
            if ordered.is_err() {
                project.send(Method::DELETE, &instance, &Value::Null).await?;
            }
            ordered.map(drop)
        })
        .await
    }

    async fn begin(&self, instance: &str, work: impl Future<Output = Result<(), Box<dyn Error + Send + Sync>>> + Send + 'static) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let id = Uuid::new_v4().to_string();
        let operation = json!({ "name": id, "id": id, "class": "task", "status_code": 103, "err": "", "resources": { "instances": [format!("/1.0/instances/{instance}")] } });
        self.send(Method::POST, "operations", &operation).await?;
        let (project, place) = (self.clone(), format!("operations/{id}"));
        let working = async move {
            let ended = work.await.map_or_else(|failure| json!({ "status_code": 400, "err": failure.to_string() }), |()| json!({ "status_code": 200 }));
            project.send(Method::PATCH, &place, &ended).await
        };
        drop(beside(|| Ok(tokio::spawn(working)))?);
        Ok(reply(StatusCode::ACCEPTED, json!({ "type": "async", "metadata": operation }).to_string()))
    }

    async fn report(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        for (name, system, is_running) in self.servers.observe().await? {
            let network = is_running.then(|| json!({ (CARD): { "hwaddr": HARDWARE_ADDRESS, "addresses": [{ "address": system.address, "scope": "global" }] } }));
            let device = json!({ (CARD): { "type": "nic", "hwaddr": HARDWARE_ADDRESS } });
            let observed = json!({ "status_code": if is_running { 103 } else { 102 }, "state": { "network": network }, "expanded_devices": device });
            self.send(Method::PATCH, &format!("instances/{name}"), &observed).await?;
        }
        Ok(())
    }

    async fn send(&self, method: Method, place: &str, body: &Value) -> Result<Reply, http::Error> {
        let request = Request::builder().method(method).uri(format!("/1.0/{place}")).body(body.to_string().into())?;
        Ok(self.account.answer(request).await)
    }
}

#[derive(Deserialize)]
struct Order {
    name: String,
    description: String,
    config: Settings,
}

#[derive(Deserialize)]
struct Settings {
    #[serde(rename = "cloud-init.user-data")]
    user_data: String,
}

#[derive(Deserialize)]
struct Wired {
    devices: Option<BTreeMap<String, BTreeMap<String, String>>>,
}

#[derive(Deserialize)]
struct Volume {
    name: String,
    config: Extent,
}

#[derive(Deserialize)]
struct Extent {
    size: String,
}

#[derive(Deserialize)]
struct StateChange {
    action: Action,
    force: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Start,
    Stop,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failed(status: StatusCode, message: &str) -> Reply { reply(status, json!({ "type": "error", "error": message, "error_code": status.as_u16() }).to_string()) }
