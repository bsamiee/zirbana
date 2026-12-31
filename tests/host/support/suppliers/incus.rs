use core::error::Error;
use std::collections::BTreeSet;
use std::env::consts::ARCH;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{HeaderMap, Method, StatusCode, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::net::UnixListener;
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, Shelf, reply};
use zirbana_declarations::{MachineConnection, incus, machine};
use zirbana_docker_tests::{Call, Interception, Outage, Proxy, SystemContainer, beside, docker};
use zirbana_faults::Failpoint;

use super::{Servers, record, text};
use crate::support::deployment::Deployment;
use crate::support::machines::{Machine, load_module, unblocked};

// --- [VALUES] --------------------------------------------------------------------------

const CARD: &str = "eth0";

const HARDWARE_ADDRESS: &str = "10:66:6a:00:00:01";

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
    proxy: Proxy,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

impl Incus {
    pub(crate) const IMAGE: &str = "debian";

    pub(crate) const LARGEST: u32 = 4;

    pub(crate) const POOL: &str = "default";

    pub(crate) async fn serve<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Result<Self, Box<dyn Error>> {
        let names = shop.machines.each_ref().map(|machine| machine.name().to_owned());
        let account = Shelf::incus(move |objects| {
            objects.stock("", &json!({ "environment": { "kernel_architecture": ARCH, "server_clustered": false } }));
            objects.stock("resources", &json!({ "cpu": { "architecture": ARCH, "total": 64 }, "memory": { "total": 1_u64 << 38, "used": 0 } }));
            objects.stock("projects/default/state", &json!({ "resources": {} }));
            objects.stock(&format!("images/{}", Self::IMAGE), &json!({ "fingerprint": Self::IMAGE }));
            for name in &names {
                objects.stock(&format!("instances/{name}"), &json!({ "config": { "volatile.uuid": Uuid::new_v4() } }));
            }
        });
        account.reset().await?;
        let systems = shop.machines.each_ref().map(|machine| (machine.name().to_owned(), machine.system.clone()));
        let project = Project { account: account.into(), servers: Servers::new(shop, systems), power: Arc::default() };
        let [socket, upstream] = ["incus.sock", "instances.sock"].map(|name| shop.sockets.path().join(name));
        let answering = project.clone();
        let router = Router::new().fallback(async move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let mut request = Request::new(body);
            (*request.method_mut(), *request.uri_mut(), *request.headers_mut()) = (method, uri, headers);
            answering.answer(request).await.map(Body::from)
        });
        let serving = beside(|| Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(&upstream)?, router).into_future()))))?;
        let proxy = Proxy::at(&socket, &upstream)?;
        Ok(Self { project, socket, proxy, _serving: serving })
    }

    // --- [DEFINITIONS]

    pub(crate) fn capacity(&self) -> incus::Machine { incus::machine(incus::Endpoint::unix(self.socket.display().to_string()), "default") }

    pub(crate) fn adopted(&self, machine: &Machine) -> zirbana_declarations::Machine { machine.supplied(self.capacity()).adopt(machine.name()) }

    pub(crate) fn ordered(&self, name: &str, image: &str) -> zirbana_declarations::Machine {
        let is_private = self.project.servers.network.subnet().network().is_private();
        machine(name, self.capacity().launch(incus::Launch::new(image))).connection(MachineConnection::new().user("deploy").private(is_private).timeout("3s"))
    }

    // --- [SERVERS]

    pub(crate) fn server(&self, machine: &str) -> Result<SystemContainer, Box<dyn Error>> { Ok(self.instance(machine)?.1) }

    pub(crate) fn configure(&self, machine: &str, settings: &Value) -> Result<(), Box<dyn Error>> {
        record(&self.project.account, &format!("instances/{}", self.instance(machine)?.0), settings);
        Ok(())
    }

    pub(crate) async fn readdress(&self, machine: &str) -> Result<(), Box<dyn Error>> {
        let ((name, system), network) = (self.instance(machine)?, self.project.servers.network.clone());
        let system = unblocked(move || system.readdressed(&network)).await?;
        self.project.servers.systems.lock().insert(name, system);
        Ok(())
    }

    pub(crate) async fn lose(&self, machine: &str) -> Result<(), Box<dyn Error>> {
        let (name, _) = self.instance(machine)?;
        self.project.forget(&name);
        Ok(self.project.servers.remove(&name).await?)
    }

    fn instance(&self, machine: &str) -> Result<(String, SystemContainer), Box<dyn Error>> {
        let servers = self.project.servers.all().into_iter().filter(|(_, system)| system.hostname == machine);
        Ok(servers.exactly_one().map_err(|found| format!("{} servers of {machine}", found.count()))?)
    }

    pub(crate) async fn hold(&self) -> OwnedRwLockWriteGuard<()> { Arc::clone(&self.project.power).write_owned().await }

    pub(crate) fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> { self.proxy.intercept(point, is_effect) }
}

#[derive(Debug, Clone)]
struct Project {
    account: Arc<Shelf>,
    servers: Servers,
    power: Arc<RwLock<()>>,
}

impl Project {
    // --- [DRIVES]

    async fn add_drive(&self, size: String) -> io::Result<String> {
        const ADD: &str = r#"read -r index </sys/class/zram-control/hot_add && echo "${1%B}" >"/sys/block/zram$index/disksize" && echo "$index""#;
        let system = self.servers.all().into_values().next().ok_or_else(|| io::Error::other("no machine can add a drive"))?;
        let adding = unblocked(move || {
            load_module("zram")?;
            system.exec(&["sh", "-ec", ADD, "sh", &size], "")
        });
        adding.await
    }

    fn drives(&self, instance: &str) -> BTreeSet<[String; 2]> {
        self.account.change(|objects| {
            let devices = objects.get(&format!("instances/{instance}")).and_then(|held| held["devices"].as_object());
            let drives = devices.into_iter().flatten().filter_map(|(label, device)| {
                let volume = objects.get(&format!("storage-pools/{}/volumes/custom/{}", text(device, "pool"), text(device, "source")))?;
                Some([volume["drive"].as_str()?.to_owned(), label.clone()])
            });
            drives.collect()
        })
    }

    async fn rewire(&self, instance: &str, former: BTreeSet<[String; 2]>) -> io::Result<()> {
        let (system, present) = (self.servers.get(instance)?, self.drives(instance));
        let wiring = unblocked(move || {
            for [index, _] in &former - &present {
                if system.is_running()? {
                    system.exec(&["sh", "-ec", UNPLUG, "sh", &index], "")?;
                } else {
                    let nothing = NamedTempFile::new()?;
                    docker(&["cp", &nothing.path().display().to_string(), &format!("{}:/etc/udev/rules.d/61-zram{index}.rules", system.container)], "")?;
                }
            }
            (&present - &former).iter().try_for_each(|[index, label]| system.exec(&["sh", "-ec", PLUG, "sh", index, label], "").map(drop))
        });
        wiring.await
    }

    // --- [ANSWERS]

    async fn answer(&self, request: Request<Bytes>) -> Reply { self.respond(request).await.unwrap_or_else(|failure| failed(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string())) }

    async fn respond(&self, request: Request<Bytes>) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let (method, path) = (request.method().clone(), request.uri().path().trim_start_matches("/1.0/").to_owned());
        let (parts, stated) = (path.split('/').collect_vec(), read::<Value>(request.body()).unwrap_or_default());
        let configured = |key: &str| stated.get("config").map_or_default(|config| text(config, key)).to_owned();
        let (cpus, size, user_data) = (configured("limits.cpu").parse::<u32>(), configured("size"), configured("cloud-init.user-data"));
        let name = parts.get(1).copied().unwrap_or_else(|| text(&stated, "name")).to_owned();
        if method == Method::GET && parts.first() == Some(&"instances") {
            self.report().await?;
        }
        if cpus.is_ok_and(|cpus| cpus > Incus::LARGEST) {
            return Ok(failed(StatusCode::BAD_REQUEST, "the project allows no more CPUs"));
        }
        let (former, answer) = (self.drives(&name), self.account.answer(request).await);
        if !answer.status().is_success() {
            return Ok(answer);
        }
        let (project, instance) = (self.clone(), format!("/1.0/instances/{name}"));
        Ok(match (method, parts.as_slice()) {
            (Method::POST, ["instances"]) => self.begin(&instance, async move {
                let hostname = text(&stated, "description").split('.').next().unwrap_or_default().to_owned();
                let booting = project.servers.order(name.clone(), hostname, &user_data).await;
                booting.map(drop).inspect_err(|_| project.forget(&name))
            }),
            (Method::PUT, ["instances", _, "state"]) => {
                let change: fn(&SystemContainer) -> io::Result<()> = match (text(&stated, "action"), stated.get("force").and_then(Value::as_bool).unwrap_or_default()) {
                    ("start", _) => SystemContainer::power_on,
                    ("stop", false) => SystemContainer::stop,
                    ("stop", true) => cut,
                    (action, _) => return Err(format!("nothing answers `{action}` here").into()),
                };
                self.begin(&instance, async move {
                    let _turn = project.power.read().await;
                    let system = project.servers.get(&name)?;
                    unblocked(move || change(&system)).await
                })
            }
            (Method::PUT | Method::PATCH, ["instances", _]) => self.begin(&instance, async move { project.rewire(&name, former).await }),
            (Method::DELETE, ["instances", _]) => self.begin(&instance, async move { project.servers.remove(&name).await }),
            (Method::POST, ["storage-pools", _, "volumes", "custom"]) => {
                let drive = self.add_drive(size).await?;
                record(&self.account, &format!("{path}/{}", text(&stated, "name")), &json!({ "drive": drive }));
                answer
            }
            _ => answer,
        })
    }

    fn begin(&self, instance: &str, work: impl Future<Output = Result<(), impl ToString>> + Send + 'static) -> Reply {
        let id = Uuid::new_v4().to_string();
        let operation = json!({ "id": id, "class": "task", "created_at": Timestamp::now(), "status_code": 103, "err": "", "resources": { "instances": [instance] } });
        let (account, place) = (Arc::clone(&self.account), format!("operations/{id}"));
        account.change(|objects| objects.stock(&place, &operation));
        drop(tokio::spawn(async move {
            let ended = work.await.map_or_else(|failure| json!({ "status_code": 400, "err": failure.to_string() }), |()| json!({ "status_code": 200 }));
            record(&account, &place, &ended);
        }));
        reply(StatusCode::ACCEPTED, json!({ "type": "async", "metadata": operation }).to_string())
    }

    // --- [INSTANCES]

    async fn report(&self) -> io::Result<()> {
        let systems = self.servers.all();
        let observed = unblocked(move || systems.into_iter().map(|(name, system)| system.is_running().map(|is_running| (name, system.address, is_running))).collect::<io::Result<Vec<_>>>()).await?;
        for (name, address, is_running) in observed {
            let network = is_running.then(|| json!({ (CARD): { "hwaddr": HARDWARE_ADDRESS, "addresses": [{ "address": address, "scope": "global" }] } }));
            let device = json!({ (CARD): { "type": "nic", "hwaddr": HARDWARE_ADDRESS } });
            let status = if is_running { 103 } else { 102 };
            record(&self.account, &format!("instances/{name}"), &json!({ "status_code": status, "state": { "network": network }, "expanded_devices": device }));
        }
        Ok(())
    }

    fn forget(&self, name: &str) { self.account.change(|objects| drop(objects.remove(&format!("instances/{name}")))); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failed(status: StatusCode, message: &str) -> Reply { reply(status, json!({ "type": "error", "error": message, "error_code": status.as_u16() }).to_string()) }

fn cut(system: &SystemContainer) -> io::Result<()> { system.interrupt(Outage::PowerLoss).map(drop) }
