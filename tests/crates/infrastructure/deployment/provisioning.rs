use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::pin::Pin;
use core::time::Duration;
use core::{assert_matches, iter, mem};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::nonpoison::{Mutex, MutexGuard};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures::stream;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::errors::{InvalidValue, Subject};
use zirbana::literal;
use zirbana::machine::assets::DiskFilesystem;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{DocumentError, Project, project::Version};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_compute::disks;
use zirbana_compute::machines::Machine;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::inspection::{self, Decision, Settlement, decide, repair};
use zirbana_deployment::plan::{Intended, Proposal, drift, inspect};
use zirbana_deployment::releases::Applied;
use zirbana_deployment::state::availability::Confirmation;
use zirbana_deployment::state::work::continuity::{Archive, Submission};
use zirbana_deployment::state::work::lifecycle::{LossStage, MachineLoss};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::storage::{AttachedServer, Attachment, Disk, DiskDetails, DiskMount, Filesystem, MountedDisk, ProviderScope};
use zirbana_deployment::state::work::{self, Infrastructure, Supplied, Work};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Files, Scope, StateFailure};
use zirbana_volumes::mounts::{self, Format};

use super::environments::{holder, host};
use super::retirement::joined;

// --- [VALUES] --------------------------------------------------------------------------

const VOLUMES: &str = "/1.0/storage-pools/fast/volumes/custom";
const ELSEWHERE: Uuid = Uuid::from_u128(7);
const CREATED: Timestamp = Timestamp::constant(1_795_592_607, 0);
const QUIET: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
struct Config {
    #[serde(rename = "user.owning-request")]
    owner: Uuid,
    size: String,
}

#[derive(Debug, Deserialize)]
struct Volume {
    name: String,
    content_type: String,
    config: Config,
}

impl Volume {
    fn visible(&self, created: Timestamp) -> Value { json!({"name": self.name, "content_type": self.content_type, "config": self.config, "created_at": created, "description": ""}) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Power {
    Stopped,
    Running,
    Frozen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Instance {
    cpus: u32,
    devices: Value,
    power: Power,
}

impl Instance {
    fn holding(power: Power) -> Self { Self { devices: json!({"ledger": {"type": "disk", "pool": "fast", "source": "ledger"}}), ..Self::empty(power) } }

    fn empty(power: Power) -> Self { Self { cpus: 1, devices: json!({}), power } }

    fn visible(&self, name: &str) -> Value {
        let Self { cpus, devices, power } = self;
        let status_code = match power {
            Power::Stopped => 102,
            Power::Running => 103,
            Power::Frozen => 110,
        };
        let config = json!({"volatile.uuid": name, "user.owning-request": ELSEWHERE, "limits.cpu": cpus.to_string()});
        let settings = json!({"architecture": "x86_64", "config": config, "devices": devices, "description": "", "ephemeral": false, "profiles": [], "stateful": false});
        let state =
            json!({"name": name, "type": "virtual-machine", "location": "none", "status": format!("{power:?}"), "status_code": status_code, "expanded_config": config, "expanded_devices": devices});
        joined(&settings, &state)
    }

    fn edited(&self, stated: &Value) -> Self {
        let power = match stated.get("action").and_then(Value::as_str) {
            Some("stop") => Power::Stopped,
            Some("start") => Power::Running,
            _ => self.power,
        };
        let cpus = stated.pointer("/config/limits.cpu").and_then(Value::as_str).and_then(|limit| limit.parse().ok()).unwrap_or(self.cpus);
        Self { cpus, devices: stated.get("devices").unwrap_or(&self.devices).clone(), power }
    }
}

enum Reply {
    Lost,
    Never,
    Refused,
    Made(Box<dyn FnOnce() + Send>),
}

impl Reply {
    fn made() -> Self { Self::Made(Box::new(|| ())) }
}

struct Incus {
    volume: Result<Value, StatusCode>,
    instances: BTreeMap<String, Instance>,
    sought: BTreeSet<String>,
    writes: Vec<(Method, Uri, Bytes)>,
    replies: VecDeque<Reply>,
    heard: usize,
    run: CancellationToken,
}

impl Incus {
    fn volume(&self) -> Result<Value, StatusCode> {
        let volume = self.volume.clone()?;
        let holds = |held: &Instance| held.devices.as_object().is_some_and(|devices| devices.values().any(|device| device.get("source") == volume.get("name")));
        let users = self.instances.iter().filter(|(_, held)| holds(held)).map(|(name, _)| format!("/1.0/instances/{name}?project=studio")).collect::<Vec<_>>();
        Ok(joined(&volume, &json!({"used_by": users})))
    }

    fn change(&mut self, name: &str, body: &[u8]) -> Result<Value, StatusCode> {
        let stated = read::<Value>(body).map_err(|_| StatusCode::BAD_REQUEST)?;
        let held = self.instances.get_mut(name).ok_or(StatusCode::NOT_FOUND)?;
        *held = held.edited(&stated);
        Ok(Value::Null)
    }

    fn answer(&mut self, method: Method, uri: Uri, body: &Bytes) -> Option<Response> {
        self.heard += 1;
        let address = uri.to_string();
        let path = address.strip_prefix("/1.0/").and_then(|path| path.split('?').next()).unwrap_or_default().split('/').collect::<Vec<_>>();
        let read = match (method, path.as_slice()) {
            (Method::GET, ["resources"]) => Ok(json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}})),
            (Method::GET, ["projects", "studio", "state"]) => Ok(json!({"resources": {}})),
            (Method::GET, ["operations"]) => Ok(json!({})),
            (Method::GET, ["storage-pools", "fast", "volumes", "custom", name]) => {
                self.sought.insert((*name).to_owned());
                self.volume()
            }
            (Method::GET, ["storage-pools", "fast", "volumes", "custom", _, "snapshots", _]) => Err(StatusCode::NOT_FOUND),
            (Method::GET, _) if address == format!("{VOLUMES}?project=studio&recursion=1") => self.volume().map(|volume| json!([volume])),
            (Method::GET, ["instances"]) => Ok(self.instances.iter().map(|(name, held)| held.visible(name)).collect()),
            (Method::GET, ["instances", name]) => self.instances.get(*name).map(|held| held.visible(name)).ok_or(StatusCode::NOT_FOUND),
            (Method::GET, _) => Err(StatusCode::NOT_IMPLEMENTED),
            (change, _) => {
                let ordered = read::<Volume>(body).map(|volume| volume.visible(CREATED)).map_err(|_| StatusCode::BAD_REQUEST);
                self.writes.push((change, uri, body.clone()));
                match self.replies.pop_front().unwrap_or(Reply::Lost) {
                    Reply::Never => return None,
                    Reply::Refused => Err(StatusCode::BAD_REQUEST),
                    Reply::Lost => {
                        self.run.cancel();
                        let lost = stream::iter([Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))]);
                        return Some((StatusCode::ACCEPTED, Body::from_stream(lost)).into_response());
                    }
                    Reply::Made(meanwhile) => {
                        meanwhile();
                        match path.as_slice() {
                            ["instances", name, ..] => self.change(name, body),
                            ["storage-pools", _, "volumes", "custom", _] => self.volume.clone().and_then(|held| {
                                self.volume = Ok(joined(&held, &read::<Value>(body).map_err(|_| StatusCode::BAD_REQUEST)?));
                                Ok(Value::Null)
                            }),
                            _ => {
                                self.volume = ordered;
                                self.volume.clone()
                            }
                        }
                    }
                }
            }
        };
        Some(match read {
            Ok(metadata) => ([(header::ETAG, "\"v1\"")], json!({"type": "sync", "metadata": metadata}).to_string()).into_response(),
            Err(status) => (status, json!({"type": "error", "error_code": status.as_u16(), "error": status.canonical_reason()}).to_string()).into_response(),
        })
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

struct Studio {
    incus: Arc<Mutex<Incus>>,
    project: Project,
    host: Host,
    environment: Name,
    disk: Address,
    cancellation: CancellationToken,
    _peer: AbortOnDropHandle<io::Result<()>>,
    _home: TempDir,
}

impl Studio {
    fn machine(home: &Path, id: &str) -> Value {
        json!({
            "id": id,
            "capacity": {"incus.machine": {"endpoint": {"unix": home.join("incus.socket")}, "project": "studio", "pool": "fast", "launch": {"image": "debian/13"}}},
            "connection": {"identity": {"sshAgent": {}}},
        })
    }

    fn declaring(home: &Path, disk: Option<&Value>) -> Result<Project, DocumentError> {
        let placed = json!({"id": "disk:data", "on": "machine:web", "detached": true});
        let disks = disk.iter().map(|stated| joined(&placed, stated)).collect::<Vec<_>>();
        let sized = disk.iter().filter(|stated| stated.get("size").is_some());
        let snapshots = sized.map(|_| json!({"id": "snapshot:first", "source": "disk:data"})).collect::<Vec<_>>();
        Self::reading(&json!({"id": "environment:production", "machines": [Self::machine(home, "machine:web")], "disks": disks, "snapshots": snapshots}))
    }

    fn reading(production: &Value) -> Result<Project, DocumentError> {
        Project::from_json(json!({"schema": Version::VERSION, "backend": "tools", "environments": [production]}).to_string().as_bytes())
    }

    fn placing(&self, machines: &[&str], stated: &Value) -> Result<Project, DocumentError> {
        let machines = machines.iter().map(|id| Self::machine(&self.host.home, id)).collect::<Vec<_>>();
        Self::reading(&json!({"id": "environment:production", "machines": machines, "disks": [joined(&json!({"id": "disk:data", "size": "20GiB"}), stated)]}))
    }

    fn resizing(&self, cpus: u32) -> Result<Project, DocumentError> {
        let mut machine = Self::machine(&self.host.home, "machine:web");
        machine.pointer_mut("/capacity/incus.machine").and_then(Value::as_object_mut).into_iter().for_each(|server| server.extend([("cpus".to_owned(), json!(cpus))]));
        Self::reading(&json!({"id": "environment:production", "machines": [machine]}))
    }

    fn sent_to(&self, server: &str) -> Vec<String> {
        let address = format!("/1.0/instances/{server}");
        self.peer().writes.iter().filter_map(|(_, at, _)| at.path().strip_prefix(&address)).map(|part| part.trim_start_matches('/').to_owned()).collect()
    }

    fn new() -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new_in("/tmp")?;
        let host = host(home.path())?;
        let incus = Arc::new(Mutex::new(Incus {
            volume: Err(StatusCode::NOT_FOUND),
            instances: BTreeMap::new(),
            sought: BTreeSet::new(),
            writes: Vec::new(),
            replies: VecDeque::new(),
            heard: 0,
            run: CancellationToken::new(),
        }));
        let endpoint = Arc::clone(&incus);
        let project = Self::declaring(home.path(), Some(&json!({"size": "20GiB"})))?;
        let router = Router::new().fallback(move |method, uri, body: Bytes| {
            let answer = endpoint.lock().answer(method, uri, &body);
            async move {
                match answer {
                    Some(response) => response,
                    None => pending().await,
                }
            }
        });
        let peer = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(home.path().join("incus.socket"))?, router).into_future()));
        Ok(Self {
            incus,
            project,
            host,
            environment: literal!(Name, "production"),
            disk: Segment::Disk(literal!(Name, "data")).into(),
            cancellation: CancellationToken::new(),
            _peer: peer,
            _home: home,
        })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock() }

    async fn apply(&self, project: &Project) -> Result<Applied, DeploymentError> {
        let run = Run::new("plan", Timestamp::now());
        let intended = Intended::read(&run, project.document(), &self.environment, &self.host).await?;
        let proposal = Proposal::prepare(&run, &intended, &BTreeSet::new(), &self.host).await?;
        let cancellation = self.cancellation.child_token();
        self.peer().run = cancellation.clone();
        let run = Run::new("apply", Timestamp::now()).with_cancellation(cancellation.clone()).with_parallel(NonZero::new(2));
        let applying = Box::pin(proposal.apply(&run));
        let unanswered_login = async {
            let mut heard = usize::MAX;
            while mem::replace(&mut heard, self.peer().heard) != heard {
                sleep(QUIET).await;
            }
            cancellation.cancel();
            pending().await
        };
        tokio::select! {
            applied = applying => applied,
            never = unanswered_login => never,
        }
    }

    async fn repair(&self) -> Result<Vec<(Address, Settlement)>, DeploymentError> {
        let report = repair(&Run::new("state repair", Timestamp::now()), self.project.document(), &self.host, &self.environment, Some(&literal!(Name, "web"))).await?;
        Ok(report.resources.into_iter().collect())
    }

    async fn decide(&self, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
        decide(&Run::new("state settle", Timestamp::now()), self.project.document(), &self.host, &self.environment, request, object).await
    }

    fn folder(&self) -> PathBuf { EngineHome::User(&self.host.home).path(Location::Store) }

    fn store(&self) -> ClaimStore { ClaimStore::new(Files::new(self.folder()), &self.project.document().backend, None) }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store().read(&self.environment).await?) }

    async fn attached(&self, disk: &str, machine: &str, server: &str) -> Result<(), Box<dyn Error>> {
        let machine = machine.parse::<Id<{ Kind::Machine }>>()?;
        let place = AttachedServer { machine: machine.clone(), object: ObjectReference::new::<Machine>(same(server), Some(ELSEWHERE)), interface: None };
        self.completed(&format!("{disk}/attachment"), Attachment { machine, interface: None }.into(), work::Outputs::Attachment(place)).await
    }

    async fn ledger(&self, declared: &str, filesystem: Option<DiskFilesystem>, instances: BTreeMap<String, Instance>) -> Result<Identity, Box<dyn Error>> {
        let ledger = Volume { name: "ledger".to_owned(), content_type: "block".to_owned(), config: Config { owner: ELSEWHERE, size: "20GiB".to_owned() } };
        let identity = Identity { id: "fast/ledger".to_owned(), immutable: format!("fast/ledger@{CREATED}") };
        self.peer().volume = Ok(ledger.visible(CREATED));
        self.peer().instances = instances;
        let size = "20GiB".parse::<Size>()?;
        let scope = ProviderScope { credential: None, location: self.declared()?.capacity.provider_scope().ok_or("the machine has no supplier")?.location.into() };
        let disk = Disk { scope, size: Some(size), kind: None, snapshot: None, filesystem, placement: None, origin: Origin::Create };
        let details = DiskDetails { bytes: Some(size.0.get()), kind: None, initialization: None };
        let supplied = Supplied { object: ObjectReference::new::<disks::Disk>(identity.clone(), Some(ELSEWHERE)), origin: Origin::Create, details };
        self.completed("disk:data", disk.into(), work::Outputs::Disk(supplied)).await?;
        self.attached("disk:data", "machine:old", "old").await?;
        self.serving(declared).await?;
        Ok(identity)
    }

    fn declared(&self) -> Result<&zirbana::machine::Machine, &'static str> { self.project.document().environments.iter().flat_map(|named| &named.machines).next().ok_or("no machine is declared") }

    async fn serving(&self, name: &str) -> Result<(), Box<dyn Error>> {
        let supplied = Supplied { object: ObjectReference::new::<Machine>(same(name), Some(ELSEWHERE)), origin: Origin::Create, details: () };
        self.completed(&format!("machine:{name}"), MachineOrder::from(self.declared()?).into(), work::Outputs::Machine(supplied)).await
    }

    async fn completed(&self, address: &str, work: Work, outputs: work::Outputs) -> Result<(), Box<dyn Error>> {
        let address = address.parse::<Address>()?;
        let mut record = Record::default();
        record.intend(&address, Action::Update, work, None, None)?;
        record.complete(Outputs::new(outputs));
        self.record(address, record).await
    }

    fn record(&self, address: Address, record: Record<Infrastructure>) -> Pin<Box<impl Future<Output = Result<(), Box<dyn Error>>>>> {
        self.update(|state| drop(state.records.insert(address, record)))
    }

    fn update(&self, change: impl FnOnce(&mut Snapshot)) -> Pin<Box<impl Future<Output = Result<(), Box<dyn Error>>>>> {
        Box::pin(async move {
            let claim = self.store().open(&self.environment, Scope::everything(), &holder()).await?;
            let changing = claim.update(|state| {
                change(state);
                Ok::<_, StateFailure>(())
            });
            let changed = changing.await;
            Ok(claim.release().await.and(changed)?)
        })
    }

    async fn supplied(&self) -> Result<Supplied<DiskDetails>, Box<dyn Error>> {
        match self.state().await?.record(&self.disk).and_then(Record::outputs).map(|outputs| outputs.values.clone()) {
            Some(work::Outputs::Disk(supplied)) => Ok(supplied),
            outputs => Err(format!("expected the outputs of a disk, got {outputs:?}").into()),
        }
    }

    async fn recorded(&self) -> Result<Request<Infrastructure>, Box<dyn Error>> {
        let Record { current, latest, .. } = self.state().await?.record(&self.disk).cloned().ok_or("missing disk request")?;
        Ok(latest.or(current).ok_or("missing disk request")?)
    }

    async fn pending(&self, request: &Request<Infrastructure>) -> Result<(), Box<dyn Error>> {
        assert_matches!(self.repair().await?.as_slice(), [(reported, Settlement::Open { .. })] if *reported == self.disk, "{}", self.disk);
        assert_eq!(&self.recorded().await?, request, "repair replaced the pending order for {}", self.disk);
        assert_eq!(self.peer().writes.len(), 1, "repair can only observe {}", request.id);
        Ok(())
    }

    async fn lost_reply(&self) -> Result<(Request<Infrastructure>, Volume), Box<dyn Error>> {
        unconfirmed(self.apply(&self.project).await, &self.disk)?;
        self.order().await
    }

    async fn order(&self) -> Result<(Request<Infrastructure>, Volume), Box<dyn Error>> {
        let request = self.recorded().await?;
        let mut peer = self.peer();
        let volume = match peer.writes.as_slice() {
            [(Method::POST, at, body)] if at == format!("{VOLUMES}?project=studio").as_str() => Ok(read::<Volume>(body)?),
            writes => Err(format!("expected one volume order, got {writes:?}")),
        }?;
        assert_eq!((request.action, request.outcome.is_none(), volume.config.owner), (Action::Create, true, request.id), "pending order for {}", volume.name);
        assert_eq!(mem::take(&mut peer.sought), BTreeSet::from([volume.name.clone()]), "request {} looks for the disk it orders", request.id);
        Ok((request, volume))
    }
}

fn same(id: &str) -> Identity { Identity { id: id.to_owned(), immutable: id.to_owned() } }

#[track_caller]
fn refusal(result: Result<Applied, DeploymentError>, target: &Address) -> Result<DeploymentError, Box<dyn Error>> {
    let expected = Subject::Declared(target.clone());
    let found = result?.outcome.into_errors().find_map(|failure| match failure {
        DeploymentError::At { subject, source } if subject == expected => Some(*source),
        DeploymentError::Change(error) if error.address == *target => Some(DeploymentError::Change(error)),
        _ => None,
    });
    found.ok_or_else(|| format!("expected a failure for {target}").into())
}

#[track_caller]
fn unconfirmed(result: Result<Applied, DeploymentError>, target: &Address) -> Result<(), Box<dyn Error>> {
    assert_matches!(refusal(result, target)?, DeploymentError::Change(ChangeError { request: Some(_), fault: Fault::Unfinished(Pending::Unobserved), .. }), "{target}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

#[rstest]
#[case::absent(|_| Err(StatusCode::NOT_FOUND))]
#[case::unreadable(|_| Err(StatusCode::FORBIDDEN))]
#[case::foreign_owner(|disk: Volume| Ok(Volume { config: Config { owner: uuid!("9ef941d1-8d13-4a98-94b7-4e58ea3c86bb"), ..disk.config }, ..disk }.visible(CREATED)))]
#[tokio::test]
async fn repair_keeps_the_original_request_open_without_its_disk(#[case] listing: fn(Volume) -> Result<Value, StatusCode>) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (pending, disk) = studio.lost_reply().await?;
    let ordered = BTreeSet::from([disk.name.clone()]);
    studio.peer().volume = listing(disk);
    studio.pending(&pending).await?;
    assert_eq!(studio.peer().sought, ordered, "repair of {} reads its own disk", pending.id);
    Ok(())
}

#[tokio::test]
async fn only_the_recovered_disk_releases_its_snapshot() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (pending, disk) = studio.lost_reply().await?;
    unconfirmed(studio.apply(&studio.project).await, &studio.disk)?;
    assert_matches!(studio.peer().writes.as_slice(), [first, second] if first == second, "the same request and name go out again, so its supplier can hold one disk at most");
    assert_eq!(studio.recorded().await?.id, pending.id);

    studio.peer().volume = Ok(disk.visible(CREATED));
    let settled = Settlement::Settled { object: Some(format!("fast/{}", disk.name)) };
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), settled)]);
    let recovered = studio.recorded().await?;
    assert_eq!((recovered.id, recovered.outputs().is_some()), (pending.id, true));

    studio.peer().volume = Ok(disk.visible(CREATED + SignedDuration::from_secs(1)));
    let changed = studio.apply(&studio.project).await?;
    assert!(changed.plan.is_partial(), "the plan names the disk with another identity");
    assert_matches!(refusal(Ok(changed), &studio.disk)?, DeploymentError::Reported { .. });
    assert_eq!(studio.peer().writes.len(), 2, "the replacement cannot supply the requested snapshot");

    studio.peer().volume = Ok(disk.visible(CREATED));
    let snapshot = Address::from(Segment::Snapshot(literal!(Name, "first")));
    let applied = studio.apply(&studio.project).await?;
    unconfirmed(Ok(applied), &snapshot)?;
    assert_matches!(studio.peer().writes.as_slice(), [_, _, (Method::POST, at, _)] if at == format!("{VOLUMES}/{}/snapshots?project=studio", disk.name).as_str());
    let ordered = studio.state().await?.record(&snapshot).and_then(|record| record.latest.clone()).ok_or("missing snapshot request")?;
    assert_eq!(ordered.inputs.get(&studio.disk), recovered.outputs().and_then(|outputs| <&ObjectReference>::try_from(&outputs.values).ok()), "the snapshot takes the identity its disk handed over");

    unconfirmed(studio.apply(&studio.project).await, &snapshot)?;
    assert_matches!(studio.peer().writes.as_slice(), [_, _, sent, again] if sent == again, "the order resumes with the identity it was sent with");
    Ok(())
}

#[tokio::test]
async fn a_repair_settles_a_lost_resize_by_what_was_sent_and_not_by_a_later_declaration() -> Result<(), Box<dyn Error>> {
    let mut studio = Studio::new()?;
    let sized = |held: &Studio, size: &str| Studio::declaring(&held.host.home, Some(&json!({ "size": size })));
    let (_, disk) = studio.lost_reply().await?;
    studio.peer().volume = Ok(disk.visible(CREATED));
    let held = [(studio.disk.clone(), Settlement::Settled { object: Some(format!("fast/{}", disk.name)) })];
    assert_eq!(studio.repair().await?, held);
    studio.project = sized(&studio, "37GiB")?;
    unconfirmed(studio.apply(&studio.project).await, &studio.disk)?;
    let resize = studio.recorded().await?;

    studio.project = sized(&studio, "53GiB")?;
    assert_matches!(refusal(studio.apply(&studio.project).await, &studio.disk)?, DeploymentError::Change(ChangeError { fault: Fault::Open, .. }));
    studio.peer().volume = Ok(Volume { config: Config { size: "37GiB".to_owned(), ..disk.config }, ..disk }.visible(CREATED));
    let (repaired, settled) = (studio.repair().await?, studio.recorded().await?);
    assert_eq!((repaired.as_slice(), settled.id, settled.outputs().is_some()), (held.as_slice(), resize.id, true), "the disk holds the 37 GiB it was sent");
    assert_eq!(studio.peer().writes.len(), 2, "a repair orders nothing");
    Ok(())
}

#[tokio::test]
async fn an_operator_decides_a_lost_order_and_the_next_apply_follows_the_decision() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (lost, _) = studio.lost_reply().await?;
    assert_matches!(studio.decide(Uuid::from_u128(1), None).await, Err(DeploymentError::Unsupported { .. }));
    assert_eq!(studio.recorded().await?, lost);
    let absent = studio.decide(lost.id, None).await?;
    assert_matches!(&absent.settlement, Settlement::Closed { left: None, .. }, "{absent}");
    assert_eq!((&absent.address, studio.recorded().await?.outcome.is_some_and(|outcome| outcome.result.is_err())), (&studio.disk, true));
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), absent.settlement)], "a repair names the request that was closed and why");

    studio.peer().writes.clear();
    studio.peer().sought.clear();
    let (second, disk) = studio.lost_reply().await?;
    assert_ne!(second.id, lost.id, "an absent order goes out again as a request of its own");
    let missing = studio.decide(second.id, Some("fast/elsewhere")).await?;
    assert!(missing.settlement.is_open(), "an object its supplier does not show leaves the request open: {missing}");
    assert_eq!(studio.recorded().await?, second, "an ID its supplier does not show is not recorded");
    studio.peer().volume = Ok(disk.visible(CREATED));
    let id = format!("fast/{}", disk.name);
    let named = studio.decide(second.id, Some(&id)).await?;
    let settled = studio.recorded().await?;
    assert_eq!((named.settlement, settled.id, settled.outputs().is_some()), (Settlement::Settled { object: Some(id) }, second.id, true));
    assert_eq!(studio.peer().writes.len(), 1, "a decision orders nothing");
    Ok(())
}

#[rstest]
#[case::shown(|disk: Volume| Ok(disk.visible(CREATED)), Some(true))]
#[case::unreadable(|_| Err(StatusCode::FORBIDDEN), None)]
#[tokio::test]
async fn an_order_is_not_given_up_where_its_supplier_shows_the_disk_or_cannot_be_asked(
    #[case] listing: fn(Volume) -> Result<Value, StatusCode>,
    #[case] succeeded: Option<bool>,
) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (lost, disk) = studio.lost_reply().await?;
    studio.peer().volume = listing(disk);
    let decided = studio.decide(lost.id, None).await?;
    let recorded = studio.recorded().await?;
    assert_eq!((recorded.id, recorded.outcome.map(|outcome| outcome.result.is_ok())), (lost.id, succeeded), "the next apply would order a second disk: {decided}");
    Ok(())
}

#[tokio::test]
async fn an_archive_request_whose_store_is_gone_closes_as_absent() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let address = "app:shop/database:db/backup".parse::<Address>()?;
    let mut record = Record::default();
    let subject = zirbana_backup::Subject { service: "primary".to_owned(), name: "shop_db".to_owned() };
    let submission = Submission { subject, store: serde_path_to_error::deserialize(json!({"aws.s3": {"bucket": "archives"}}))? };
    let request = record.intend(&address, Action::Run, Archive.into(), Some(submission.into()), None)?;
    studio.record(address.clone(), record).await?;
    assert_matches!(studio.decide(request, Some("archives/shop_db")).await, Err(_), "an archive is found by its request, so nobody can name another");
    let closed = studio.decide(request, None).await?;
    assert_matches!((&closed.address, &closed.settlement), (held, Settlement::Closed { .. }) if *held == address, "{closed}");
    assert_eq!(studio.state().await?.record(&address).and_then(Record::open), None, "the next capture orders anew");
    Ok(())
}

// --- [PREVIEWS]

#[tokio::test]
async fn the_state_of_a_preview_is_read_and_unlocked_by_its_name() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (document, preview, machine) = (studio.project.document(), literal!(Name, "pr-7-1f3a"), literal!(Name, "web"));
    let root = object_store::path::Path::from(document.backend.as_ref()).join(".previews").join(preview.as_ref());
    let recorded = zirbana_state::Partition { store: Arc::new(Files::new(studio.host.home.join(".zirbana/store"))), root, .. };
    let claim = recorded.claim::<Address, Snapshot>(Scope::everything(), &holder()).await?;
    let mut state = Snapshot::default();
    state.hosts.insert(machine.clone().try_into()?, "the key it presented".to_owned());
    claim.set(Segment::Machine(machine).into(), Some(state.clone())).await?;

    let run = Run::new("state", Timestamp::now());
    let observed = inspection::inspect(&run, document, &studio.host, &preview).await?;
    assert_eq!((observed.state.map(|record| record.contents.hosts.clone()), observed.holders), (Some(state.hosts), vec![holder()]));
    let unlocked = inspection::unlock(&run, document, &studio.host, preview, &[]).await?;
    assert_eq!(unlocked.removed, [holder()]);
    Ok(())
}

// --- [CANCELLATION]

#[tokio::test]
async fn a_cancelled_apply_records_the_disk_under_way_and_orders_nothing_after_it() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let cancellation = studio.cancellation.clone();
    studio.peer().replies = [Reply::Made(Box::new(move || cancellation.cancel()))].into();
    let applied = studio.apply(&studio.project).await?;
    let request = studio.recorded().await?;
    assert!(request.outputs().is_some(), "the supplier answered request {} after the cancellation", request.id);
    assert_matches!(studio.peer().writes.as_slice(), [(Method::POST, at, _)] if at == format!("{VOLUMES}?project=studio").as_str());
    let snapshot = Address::from(Segment::Snapshot(literal!(Name, "first")));
    let withheld = applied.outcome.withheld().collect::<BTreeMap<_, _>>();
    assert_eq!(withheld.get(&snapshot), Some(&&BTreeMap::new()), "the snapshot waits for the next run");
    Ok(())
}

#[rstest]
#[case::while_it_applies(|_: &CancellationToken| ())]
#[case::while_a_cancelled_run_finishes(CancellationToken::cancel)]
#[tokio::test]
async fn an_apply_that_lost_its_claim_waits_for_no_answer(#[case] meanwhile: fn(&CancellationToken)) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let disks = ["disk:data", "disk:index"].map(|id| json!({"id": id, "on": "machine:web", "detached": true, "size": "20GiB"}));
    let project = Studio::reading(&json!({"id": "environment:production", "machines": [Studio::machine(&studio.host.home, "machine:web")], "disks": disks}))?;
    let (cancellation, store) = (studio.cancellation.clone(), studio.folder());
    let losing = move || {
        meanwhile(&cancellation);
        drop(fs_err::remove_dir_all(store));
    };
    studio.peer().replies = [Reply::Never, Reply::Made(Box::new(losing))].into();
    let applied = timeout(Duration::from_secs(5), studio.apply(&project)).await;
    assert_eq!((applied.is_ok(), studio.peer().writes.len()), (true, 2), "the run ends while its supplier still owes an answer");
    Ok(())
}

// --- [OWNERSHIP]

#[rstest]
#[case::that_nobody_marked(None, json!({"adopt": "fast/ledger"}))]
#[case::of_an_environment_whose_state_is_lost(Some(ELSEWHERE), json!({"adopt": "fast/ledger", "mark": ELSEWHERE}))]
#[tokio::test]
async fn a_disk_made_elsewhere_is_read_then_adopted_and_never_removed_unnamed(#[case] marked: Option<Uuid>, #[case] stated: Value) -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Marked {
        config: Config,
    }

    let studio = Studio::new()?;
    let declaring = |disk: Option<Value>| Studio::declaring(&studio.host.home, disk.as_ref());
    let shown = |owner: Option<Uuid>| {
        let config = owner.map_or_else(|| json!({"size": "20GiB"}), |owner| json!({"size": "20GiB", "user.owning-request": owner}));
        Ok(json!({"name": "ledger", "content_type": "block", "config": config, "created_at": CREATED, "description": ""}))
    };
    let owner = async || -> Result<Option<Uuid>, Box<dyn Error>> { Ok(studio.supplied().await?.object.owner) };
    studio.peer().volume = shown(Some(ELSEWHERE));

    for foreign in [json!({"adopt": "fast/ledger", "size": "30GiB"}), json!({"adopt": "fast/ledger", "mark": Uuid::from_u128(8)})] {
        let refused = studio.apply(&declaring(Some(foreign.clone()))?).await?;
        assert_matches!(refusal(Ok(refused), &studio.disk)?, DeploymentError::Reported { .. }, "a disk another project owns is not taken over as {foreign}");
        assert_eq!(studio.peer().writes, [], "a refused adoption sends nothing");
    }
    let read = declaring(Some(json!({"existing": "fast/ledger"})))?;
    drop(studio.apply(&read).await?);
    assert_eq!((owner().await?, studio.peer().writes.len()), (None, 0), "reading records the disk of another owner and changes nothing");

    studio.peer().volume = shown(marked);
    unconfirmed(studio.apply(&declaring(Some(stated.clone()))?).await, &studio.disk)?;
    let request = studio.recorded().await?;
    assert_matches!(studio.peer().writes.as_slice(), [(Method::PUT, at, _)] if at == format!("{VOLUMES}/ledger?project=studio").as_str());
    studio.peer().volume = shown(Some(request.id));
    drop(studio.apply(&declaring(Some(stated.clone()))?).await?);
    assert_eq!((owner().await?, studio.peer().writes.len()), (Some(request.id), 1), "adoption marks the disk once");

    drop(studio.apply(&declaring(Some(json!({"size": "20GiB"})))?).await?);
    assert_eq!(studio.supplied().await?.origin, serde_path_to_error::deserialize::<_, Origin>(stated)?, "an adopted disk stays adopted when `adopt` leaves the definition");
    studio.peer().writes.clear();

    let moved = studio.apply(&declaring(Some(json!({"existing": "fast/other"})))?).await?;
    assert!(moved.plan.is_partial(), "another ID is refused while the environment manages the first disk: {}", moved.plan);
    unconfirmed(studio.apply(&read).await, &studio.disk)?;
    let released = studio.peer().writes.iter().map(|(_, _, body)| zirbana::decoding::read::<Marked>(body).map(|written| written.config.owner)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!((owner().await?, released), (Some(request.id), vec![Uuid::nil()]), "`existing` on the same disk takes the mark off first");
    studio.peer().volume = shown(Some(Uuid::nil()));
    drop(studio.apply(&read).await?);
    assert_eq!((owner().await?, studio.peer().writes.len()), (None, 1), "and then lets go of it");
    drop(studio.apply(&declaring(None)?).await?);
    assert_eq!(studio.peer().writes.len(), 1, "nothing removes a disk the environment only read");
    Ok(())
}

// --- [ATTACHMENTS]

#[rstest]
#[case::new_disks_attach_in_turn_and_on_two_machines_at_once(
    &[("disk:audit", None, "machine:web"), ("disk:data", None, "machine:web"), ("disk:logs", None, "machine:web"), ("disk:queue", None, "machine:worker")],
    &[
        ("disk:audit/attachment", [].as_slice()),
        ("disk:data/attachment", ["disk:audit/attachment"].as_slice()),
        ("disk:logs/attachment", ["disk:audit/attachment", "disk:data/attachment"].as_slice()),
        ("disk:queue/attachment", [].as_slice()),
        ("machine:web", [].as_slice()),
        ("machine:worker", [].as_slice()),
    ],
)]
#[case::a_disk_leaves_before_its_machine_starts_and_before_another_arrives(
    &[("disk:audit", None, "machine:web"), ("disk:data", Some("machine:web"), "machine:worker"), ("disk:logs", Some("machine:worker"), "machine:worker")],
    &[
        ("disk:audit/attachment", ["disk:data/attachment"].as_slice()),
        ("disk:data/attachment", [].as_slice()),
        ("disk:logs/attachment", ["disk:data/attachment"].as_slice()),
        ("machine:web", ["disk:data"].as_slice()),
        ("machine:worker", ["disk:logs"].as_slice()),
    ],
)]
#[case::two_machines_exchange_their_disks(
    &[("disk:data", Some("machine:web"), "machine:worker"), ("disk:queue", Some("machine:worker"), "machine:web")],
    &[
        ("disk:data/attachment", [].as_slice()),
        ("disk:queue/attachment", ["disk:data/attachment"].as_slice()),
        ("machine:web", ["disk:data"].as_slice()),
        ("machine:worker", ["disk:queue"].as_slice()),
    ],
)]
#[tokio::test]
async fn one_change_at_a_time_acts_on_a_machine(#[case] disks: &[(&str, Option<&str>, &str)], #[case] want: &[(&str, &[&str])]) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let machines = ["machine:web", "machine:worker"].map(|id| Studio::machine(&studio.host.home, id));
    let declared = disks.iter().map(|(id, _, on)| json!({"id": id, "on": on, "size": "1GiB"})).collect::<Vec<_>>();
    let project = Studio::reading(&json!({"id": "environment:production", "machines": machines, "disks": declared}))?;
    for (disk, from) in disks.iter().filter_map(|(disk, from, _)| Some((disk, (*from)?))) {
        studio.attached(disk, from, "studio").await?;
    }
    let plan = Box::pin(inspect(&Run::new("plan", Timestamp::now()), project.document(), &studio.environment, &BTreeSet::new(), &studio.host, false)).await?;
    let changes = plan.changes.ok_or("the plan names no changes")?;
    let acting = changes.iter().filter(|change| matches!(change.address.kind(), Kind::Attachment | Kind::Machine));
    let waits = acting.map(|change| (change.address.clone(), change.after.clone())).collect::<BTreeMap<_, _>>();
    let want = want.iter().map(|(change, earlier)| Ok((change.parse::<Address>()?, earlier.iter().map(|address| address.parse::<Address>()).collect::<Result<BTreeSet<_>, _>>()?)));
    let want = want.collect::<Result<BTreeMap<_, _>, InvalidValue>>()?;
    assert_eq!(waits, want, "each change and what it waits for");
    for (disk, from) in disks.iter().filter_map(|(disk, source, destination)| Some((disk, source.filter(|source| source != destination)?))) {
        let source = from.parse::<Address>()?;
        let attachment = format!("{disk}/attachment").parse::<Address>()?;
        let release = attachment.child(Segment::Release);
        assert!(changes.iter().any(|change| change.address == release && change.action.is_change()), "{attachment} needs a physical detach");
        assert!(changes.iter().any(|change| change.address == source && change.dependencies.contains_key(&release)), "{source} starts after {release}");
        assert!(changes.iter().any(|change| change.address == attachment && change.dependencies.contains_key(&release)), "{attachment} moves after {release}");
    }
    Ok(())
}

#[tokio::test]
async fn a_disk_stated_as_detached_leaves_its_machine_before_that_machine_starts() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    studio.attached("disk:data", "machine:web", "studio").await?;
    let plan = Box::pin(inspect(&Run::new("plan", Timestamp::now()), studio.project.document(), &studio.environment, &BTreeSet::new(), &studio.host, false)).await?;
    let changes = plan.changes.ok_or("the plan names no changes")?;
    let attachment = "disk:data/attachment".parse::<Address>()?;
    let left = changes.iter().filter(|change| change.address == attachment).map(|change| change.action).collect::<Vec<_>>();
    assert_eq!(left, [Action::Remove]);
    let release = attachment.child(Segment::Release);
    let machine = "machine:web".parse::<Address>()?;
    assert!(changes.iter().any(|change| change.address == release && change.action.is_change()));
    assert!(changes.iter().any(|change| change.address == attachment && change.dependencies.contains_key(&release)));
    assert!(changes.iter().any(|change| change.address == machine && change.dependencies.contains_key(&release)));
    Ok(())
}

#[rstest]
#[case::one_of_two_clients("web")]
#[case::the_other_client("worker")]
#[tokio::test]
async fn programs_on_each_machine_start_after_a_disk_of_another_serves_their_files(#[case] client: &str) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let machines = ["machine:files", "machine:web", "machine:worker"].map(|id| Studio::machine(&studio.host.home, id));
    let image = format!("127.0.0.1:1/reader@sha256:{}", "0".repeat(64));
    let readers = ["web", "worker"].map(|on| json!({"id": format!("container:{on}"), "image": image, "mounts": {"/files": "volume:files"}}));
    let places = ["web", "worker"].map(|on| json!({"workload": format!("container:{on}"), "on": format!("machine:{on}")}));
    let project = Studio::reading(&json!({
        "id": "environment:production",
        "machines": machines,
        "networks": [{"id": "network:office", "blocks": ["10.20.0.0/16"], "subnets": [{"cidr": "10.20.1.0/24", "machines": ["machine:files", "machine:web", "machine:worker"]}]}],
        "disks": [{"id": "disk:media", "on": "machine:files", "size": "20GiB", "filesystem": "xfs"}],
        "sharedFilesystems": [{"id": "shared-filesystem:media", "source": {"nfs": {"disk": "disk:media"}}}],
        "volumes": [{"id": "volume:files", "storage": "shared-filesystem:media", "access": "shared"}],
        "containers": readers,
        "place": places
    }))?;
    let plan = Box::pin(inspect(&Run::new("plan", Timestamp::now()), project.document(), &studio.environment, &BTreeSet::new(), &studio.host, false)).await?;
    let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
    let (served, mounted, placed) = ("shared-filesystem:media", format!("shared-filesystem:media/machine:{client}"), format!("volume:files/machine:{client}"));
    let (runtime, container) = (format!("machine:{client}/runtime"), format!("container:{client}"));
    let order: [(&str, &str); 10] = [
        (served, "disk:media/filesystem"),
        (served, "machine:files/runtime"),
        (served, "machine:files/certificate"),
        (&mounted, served),
        (&mounted, &runtime),
        ("volume:files", &mounted),
        (&placed, "volume:files"),
        (&placed, &mounted),
        (&container, "volume:files"),
        (&container, &placed),
    ];
    let order = order.map(|(later, earlier)| Ok::<_, InvalidValue>((later.parse::<Address>()?, earlier.parse::<Address>()?))).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    let waits = changes.iter().flat_map(|change| change.dependencies.keys().chain(&change.after).map(|earlier| (change.address.clone(), earlier.clone()))).collect::<BTreeSet<_>>();
    assert_eq!(&order - &waits, BTreeSet::new(), "{plan}");
    Ok(())
}

#[tokio::test]
async fn a_disk_left_on_a_server_nobody_declares_moves_once_a_person_detached_it() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let [old, web] = ["old", "web"].map(str::to_owned);
    studio.ledger(&web, None, BTreeMap::from([(old.clone(), Instance::holding(Power::Running)), (web.clone(), Instance::empty(Power::Running))])).await?;
    let project = studio.placing(&["machine:web"], &json!({"on": "machine:web"}))?;

    let refused = studio.apply(&project).await?;
    assert!(refused.plan.is_partial(), "the plan names the disk that cannot leave: {}", refused.plan);
    assert_matches!(refusal(Ok(refused), &"disk:data/attachment".parse()?)?, DeploymentError::Reported { .. });
    assert_eq!(studio.peer().writes, [], "nothing changes at the supplier while the disk is held");

    studio.peer().instances.insert(old.clone(), Instance::empty(Power::Running));
    studio.peer().replies = [Reply::made()].into();
    drop(studio.apply(&project).await?);
    let peer = studio.peer();
    let moved = BTreeMap::from([(old, Instance::empty(Power::Running)), (web, Instance::holding(Power::Running))]);
    assert_eq!((&peer.instances, peer.writes.len()), (&moved, 1), "one change attaches the free disk to its new machine");
    Ok(())
}

#[rstest]
#[case::while_its_server_stays_off(Power::Stopped, &["state", "", "", "state"])]
#[case::and_somebody_started_its_server(Power::Running, &["state", "", "state", "", "state"])]
#[tokio::test]
async fn a_disk_whose_detach_got_no_answer_has_left_before_its_server_starts_again(#[case] meanwhile: Power, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let old = "old".to_owned();
    let disk = studio.ledger(&old, Some(DiskFilesystem::Ext4), BTreeMap::from([(old.clone(), Instance::holding(Power::Frozen))])).await?;
    let mount = DiskMount { path: "/var/lib/zirbana/disks/ledger".into(), filesystem: mounts::DiskFilesystem { uuid: ELSEWHERE, format: Format::Ext4 } };
    let mounted = MountedDisk { disk, machine: same(&old), mount, device_bytes: 21_474_836_480, capacity_bytes: 21_474_836_480 };
    let filesystem = Filesystem { on: "machine:old".parse()?, format: Format::Ext4, size: Some("20GiB".parse()?) };
    studio.completed("disk:data/filesystem", filesystem.into(), work::Outputs::Filesystem(mounted)).await?;
    let project = studio.placing(&["machine:old"], &json!({"on": "machine:old", "filesystem": "ext4", "detached": true}))?;

    studio.peer().replies = [Reply::made(), Reply::Lost].into();
    unconfirmed(studio.apply(&project).await, &"disk:data/attachment/release".parse()?)?;
    studio.peer().instances.insert(old.clone(), Instance::holding(meanwhile));
    studio.peer().replies = [Reply::made(), Reply::made(), Reply::made()].into();
    drop(studio.apply(&project).await?);
    let peer = studio.peer();
    let sent = peer.writes.iter().filter_map(|(_, at, _)| at.path().strip_prefix("/1.0/instances/old")).map(|part| part.trim_start_matches('/')).collect::<Vec<_>>();
    assert_eq!(sent, want, "the server is off before each detach, and only then it starts");
    assert_eq!(peer.instances, BTreeMap::from([(old, Instance::empty(Power::Running))]));
    Ok(())
}

#[rstest]
#[case::while_it_can_run(Some(Power::Running), false)]
#[case::once_it_is_off(Some(Power::Stopped), true)]
#[case::once_it_is_gone(None, true)]
#[tokio::test]
async fn a_disk_leaves_a_lost_machine_by_what_its_supplier_shows(#[case] power: Option<Power>, #[case] is_moved: bool) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let [old, web] = ["old", "web"].map(str::to_owned);
    let former = power.map(|power| (old.clone(), Instance::holding(power)));
    studio.ledger(&web, None, former.into_iter().chain([(web.clone(), Instance::empty(Power::Running))]).collect()).await?;
    studio.serving(&old).await?;
    let loss = MachineLoss { since: CREATED, confirmation: Confirmation::Supplier { reason: "its host failed".to_owned() }, abandons: None, resumes: None };
    let (lost, mut losing) = ("machine:old".parse::<Address>()?, Record::default());
    losing.intend(&lost.operation(), Action::Run, loss.into(), Some(LossStage::Fencing.into()), None)?;
    studio.update(|state| drop(state.operations.insert(lost, losing))).await?;
    let project = studio.placing(&["machine:old", "machine:web"], &json!({"on": "machine:web"}))?;

    studio.peer().replies = iter::repeat_with(Reply::made).take(4).collect();
    let applied = studio.apply(&project).await?;
    let holder = studio.peer().instances.iter().find(|(_, held)| **held == Instance { power: held.power, ..Instance::holding(Power::Running) }).map(|(name, _)| name.clone());
    assert_eq!(holder, Some(if is_moved { web } else { old }), "{}", applied.plan);
    if !is_moved {
        assert_eq!(studio.peer().writes, [], "a server that can still write keeps its disk");
        let refused = refusal(Ok(applied), &"disk:data/attachment".parse()?)?.to_string();
        assert!(refused.contains("zirbana machine fence production machine:old"), "{refused}");
    }
    Ok(())
}

#[rstest]
#[case::back_to_its_first_server("old")]
#[case::on_to_a_third_server("next")]
#[tokio::test]
async fn a_disk_declared_elsewhere_after_a_cut_detach_ends_there_with_no_request_open(#[case] chosen: &str) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let [next, old, web] = ["next", "old", "web"].map(str::to_owned);
    for server in [&next, &old] {
        studio.serving(server).await?;
    }
    let servers = [(next, Instance::empty(Power::Running)), (old, Instance::holding(Power::Stopped)), (web, Instance::empty(Power::Running))];
    studio.ledger("web", None, BTreeMap::from(servers)).await?;
    let on = |machine: &str| studio.placing(&["machine:next", "machine:old", "machine:web"], &json!({ "on": machine }));
    let release = "disk:data/attachment/release".parse::<Address>()?;

    unconfirmed(studio.apply(&on("machine:web")?).await, &release)?;
    studio.peer().replies = iter::repeat_with(Reply::made).take(4).collect();
    drop(studio.apply(&on(&format!("machine:{chosen}"))?).await?);
    assert_eq!(studio.state().await?.record(&release).and_then(Record::open), None, "the detach ends although its disk goes to another server than planned");
    let devices = Instance::holding(Power::Running).devices;
    let holders = studio.peer().instances.iter().filter(|(_, held)| held.devices == devices).map(|(name, _)| name.clone()).collect::<Vec<_>>();
    assert_eq!(holders, [chosen]);
    Ok(())
}

#[tokio::test]
async fn a_disk_at_an_unexpected_server_grows_and_stays_there() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let [other, web] = ["other", "web"].map(str::to_owned);
    studio.ledger("web", None, BTreeMap::from([(other, Instance::holding(Power::Running)), (web, Instance::empty(Power::Running))])).await?;
    let project = studio.placing(&["machine:web"], &json!({"on": "machine:web", "size": "40GiB"}))?;
    studio.peer().replies = [Reply::made()].into();
    assert_matches!(refusal(studio.apply(&project).await, &"disk:data/attachment".parse()?)?, DeploymentError::Reported { .. });
    let sent = studio.peer().writes.iter().map(|(_, at, _)| at.path().to_owned()).collect::<Vec<_>>();
    assert_eq!(sent, [format!("{VOLUMES}/ledger")], "a wrong server holds up the attachment alone");
    Ok(())
}

// --- [SIZES]

#[rstest]
#[case::before_the_new_size_arrived(1, &["state", "", "", "state"])]
#[case::after_the_new_size_arrived(2, &["state", "", "state"])]
#[tokio::test]
async fn a_resize_that_is_cut_off_goes_on_from_what_its_server_is_now(#[case] cpus: u32, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let (studio, web) = (Studio::new()?, "web".to_owned());
    studio.serving(&web).await?;
    studio.peer().instances = BTreeMap::from([(web.clone(), Instance::empty(Power::Running))]);
    let project = studio.resizing(2)?;

    studio.peer().replies = [Reply::made(), Reply::Lost].into();
    unconfirmed(studio.apply(&project).await, &"machine:web".parse()?)?;
    assert_eq!(studio.peer().instances.get(&web).map(|server| server.power), Some(Power::Stopped), "the server is off while its size changes");
    studio.peer().instances.insert(web.clone(), Instance { cpus, ..Instance::empty(Power::Stopped) });
    studio.peer().replies = [Reply::made(), Reply::made()].into();
    drop(studio.apply(&project).await?);
    assert_eq!(studio.sent_to(&web), want, "the server stops once, and nothing it already has is asked again");
    assert_eq!(studio.peer().instances, BTreeMap::from([(web, Instance { cpus: 2, ..Instance::empty(Power::Running) })]));
    Ok(())
}

#[tokio::test]
async fn a_server_whose_new_size_is_refused_runs_again_with_the_former_one() -> Result<(), Box<dyn Error>> {
    let (studio, web) = (Studio::new()?, "web".to_owned());
    studio.serving(&web).await?;
    let running = BTreeMap::from([(web.clone(), Instance::empty(Power::Running))]);
    studio.peer().instances = running.clone();
    studio.peer().replies = [Reply::made(), Reply::Refused, Reply::made()].into();
    let refused = refusal(studio.apply(&studio.resizing(2)?).await, &"machine:web".parse()?)?;
    assert_matches!(refused, DeploymentError::Provider(_));
    assert_eq!((studio.sent_to(&web), &studio.peer().instances), (["state", "", "state"].map(str::to_owned).into(), &running), "after {refused}");
    Ok(())
}

// --- [DRIFT]

#[rstest]
#[case::as_it_was_ordered(1, Power::Running, Action::Keep, &[])]
#[case::that_somebody_stopped(1, Power::Stopped, Action::Update, &["running"])]
#[case::that_somebody_resized(2, Power::Running, Action::Update, &["cpus"])]
#[tokio::test]
async fn the_changes_and_the_drift_of_a_plan_agree_on_a_server(#[case] cpus: u32, #[case] power: Power, #[case] action: Action, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let (studio, web) = (Studio::new()?, "machine:web".parse::<Address>()?);
    let project = studio.resizing(1)?;
    let ordered = project.document().environments.iter().flat_map(|named| &named.machines).next().ok_or("no machine is declared")?;
    let supplied = Supplied { object: ObjectReference::new::<Machine>(same("web"), Some(ELSEWHERE)), origin: Origin::Create, details: () };
    studio.completed("machine:web", MachineOrder::from(ordered).into(), work::Outputs::Machine(supplied)).await?;
    studio.peer().instances = BTreeMap::from([("web".to_owned(), Instance { cpus, ..Instance::empty(power) })]);
    let plan = inspect(&Run::new("plan", Timestamp::now()), project.document(), &studio.environment, &BTreeSet::new(), &studio.host, false).await?;
    let planned = plan.changes.iter().flat_map(|graph| graph.iter()).find(|change| change.address == web).map(|change| change.action);
    let fields = plan.drift.iter().flat_map(|report| &report.differences).filter(|difference| difference.address == web).flat_map(|difference| &difference.fields);
    let drifted = fields.filter(|field| field.is_drifted()).map(|field| field.name.as_str()).collect::<Vec<_>>();
    assert_eq!((planned, drifted.as_slice()), (Some(action), want), "{plan}");
    Ok(())
}

#[tokio::test]
async fn a_borrowed_server_of_another_size_is_refused_once_beside_what_it_has() -> Result<(), Box<dyn Error>> {
    let (studio, web) = (Studio::new()?, "machine:web".parse::<Address>()?);
    let capacity = json!({"incus.machine": {"endpoint": {"unix": studio.host.home.join("incus.socket")}, "project": "studio", "pool": "fast", "cpus": 1}});
    let borrowed = json!({"id": web, "existing": "web", "capacity": capacity, "connection": {"identity": {"sshAgent": {}}}});
    let project = Studio::reading(&json!({"id": "environment:production", "machines": [borrowed]}))?;
    studio.peer().instances = BTreeMap::from([("web".to_owned(), Instance { cpus: 2, ..Instance::empty(Power::Running) })]);
    let report = drift::observe(&Run::new("drift", Timestamp::now()), project.document(), &studio.environment, &studio.host).await?;
    let fields = report.differences.iter().filter(|difference| difference.address == web).flat_map(|difference| &difference.fields).map(|field| field.name.as_str());
    let refusals = report.unread.iter().filter(|unread| unread.address.as_ref() == Some(&web));
    assert_eq!((fields.collect::<Vec<_>>(), refusals.count()), (vec!["cpus"], 1), "{report}");
    Ok(())
}
