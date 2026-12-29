use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, mem};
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
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::errors::{InvalidValue, Subject};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{DocumentError, Project, Version};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::ProviderError;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::accounts::AccountError;
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::inspection::{self, Decision, decide, repair};
use zirbana_deployment::plan::{Proposal, inspect};
use zirbana_deployment::releases::Applied;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Files, Scope, StateFailure};

use super::environments::{holder, host};
use super::retirement::joined;

// --- [VALUES] --------------------------------------------------------------------------

const VOLUMES: &str = "/1.0/storage-pools/fast/volumes/custom";
const ELSEWHERE: Uuid = Uuid::from_u128(7);
const CREATED: Timestamp = Timestamp::constant(1_795_592_607, 0);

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
    devices: Value,
    power: Power,
}

impl Instance {
    fn visible(&self, name: &str) -> Value {
        let Self { devices, power } = self;
        let status_code = match power {
            Power::Stopped => 102,
            Power::Running => 103,
            Power::Frozen => 110,
        };
        let config = json!({"volatile.uuid": name, "user.owning-request": ELSEWHERE});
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
        Self { devices: stated.get("devices").unwrap_or(&self.devices).clone(), power }
    }
}

enum Reply {
    Lost,
    Never,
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
        let address = uri.to_string();
        let path = address.strip_prefix("/1.0/").and_then(|path| path.split('?').next()).unwrap_or_default().split('/').collect::<Vec<_>>();
        let read = match (method, path.as_slice()) {
            (Method::GET, ["resources"]) => Ok(json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}})),
            (Method::GET, ["projects", "studio", "state"]) => Ok(json!({"resources": {}})),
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
                    Reply::Lost => {
                        let lost = stream::iter([Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))]);
                        return Some((StatusCode::ACCEPTED, Body::from_stream(lost)).into_response());
                    }
                    Reply::Made(meanwhile) => {
                        meanwhile();
                        match path.as_slice() {
                            ["instances", name, ..] => self.change(name, body),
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

    fn new() -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new_in("/tmp")?;
        let host = host(home.path())?;
        let incus = Arc::new(Mutex::new(Incus { volume: Err(StatusCode::NOT_FOUND), instances: BTreeMap::new(), sought: BTreeSet::new(), writes: Vec::new(), replies: VecDeque::new() }));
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
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), project.document(), &self.environment, &BTreeSet::new(), &self.host).await?;
        Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()).with_cancellation(self.cancellation.clone()).with_parallel(NonZero::new(2)))).await
    }

    async fn repair(&self) -> Result<Vec<(Address, Result<(), String>)>, DeploymentError> {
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
        let place = json!({"machine": machine, "object": {"identity": {"id": server, "immutable": server}, "owner": ELSEWHERE}, "interface": null});
        self.completed(&format!("{disk}/attachment"), json!(machine), Outputs::default().with("attachment", &place)?).await
    }

    async fn owned(&self, address: &str, work: Value, identity: &Value) -> Result<(), Box<dyn Error>> {
        self.completed(address, work, Outputs::default().with("object", &json!({"identity": identity, "owner": ELSEWHERE}))?).await
    }

    async fn ledger(&self, declared: &str, work: Value, instances: BTreeMap<String, Instance>) -> Result<Value, Box<dyn Error>> {
        let ledger = Volume { name: "ledger".to_owned(), content_type: "block".to_owned(), config: Config { owner: ELSEWHERE, size: "20GiB".to_owned() } };
        let identity = json!({"id": "fast/ledger", "immutable": format!("fast/ledger@{CREATED}")});
        self.peer().volume = Ok(ledger.visible(CREATED));
        self.peer().instances = instances;
        self.owned("disk:data", work, &identity).await?;
        self.owned(&format!("machine:{declared}"), Value::Null, &json!({"id": declared, "immutable": declared})).await?;
        self.attached("disk:data", "machine:old", "old").await?;
        Ok(identity)
    }

    async fn completed(&self, address: &str, work: Value, outputs: Outputs) -> Result<(), Box<dyn Error>> {
        let address = address.parse::<Address>()?;
        let mut record = Record::default();
        record.intend(&address, Action::Update, work, Value::Null, None)?;
        record.complete(outputs);
        self.record(address, record).await
    }

    async fn record(&self, address: Address, record: Record<Address>) -> Result<(), Box<dyn Error>> {
        let claim = self.store().open(&self.environment, Scope::everything(), &holder()).await?;
        let recorded = claim.update(|state| Ok::<_, StateFailure>(state.records.insert(address, record))).await;
        Ok(claim.release().await.and(recorded.map(drop))?)
    }

    async fn recorded(&self) -> Result<Request<Address>, Box<dyn Error>> {
        let Record { current, latest, .. } = self.state().await?.record(&self.disk).cloned().ok_or("missing disk request")?;
        Ok(latest.or(current).ok_or("missing disk request")?)
    }

    async fn pending(&self, request: &Request<Address>) -> Result<(), Box<dyn Error>> {
        assert_matches!(self.repair().await?.as_slice(), [(reported, Err(_))] if *reported == self.disk, "{}", self.disk);
        assert_eq!(&self.recorded().await?, request, "repair replaced the pending order for {}", self.disk);
        assert_eq!(self.peer().writes.len(), 1, "repair can only observe {}", request.id);
        Ok(())
    }

    async fn lost_reply(&self) -> Result<(Request<Address>, Volume), Box<dyn Error>> {
        unconfirmed(self.apply(&self.project).await, &self.disk)?;
        self.order().await
    }

    async fn order(&self) -> Result<(Request<Address>, Volume), Box<dyn Error>> {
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

#[track_caller]
fn refusal(result: Result<Applied, DeploymentError>, target: &Address) -> Result<DeploymentError, Box<dyn Error>> {
    let expected = Subject::Declared(target.clone());
    let found = result?.outcome.failures.into_iter().find_map(|failure| match failure {
        DeploymentError::At { subject, source } if subject == expected => Some(*source),
        DeploymentError::Change(error) if error.address == *target => Some(error.into()),
        _ => None,
    });
    found.ok_or_else(|| format!("expected a failure for {target}").into())
}

#[track_caller]
fn unconfirmed(result: Result<Applied, DeploymentError>, target: &Address) -> Result<(), Box<dyn Error>> {
    assert_matches!(refusal(result, target)?, DeploymentError::Account(AccountError::Provider(ProviderError::Unconfirmed(_))), "{target}");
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
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), Ok(()))]);
    let recovered = studio.recorded().await?;
    assert_eq!((recovered.id, recovered.outputs().is_some()), (pending.id, true));

    studio.peer().volume = Ok(disk.visible(CREATED + SignedDuration::from_secs(1)));
    let changed = studio.apply(&studio.project).await?;
    assert!(changed.plan.is_partial(), "the plan names the disk with another identity");
    assert_matches!(refusal(Ok(changed), &studio.disk)?, DeploymentError::Reported(_));
    assert_eq!(studio.peer().writes.len(), 2, "the replacement cannot supply the requested snapshot");

    studio.peer().volume = Ok(disk.visible(CREATED));
    let snapshot = Segment::Snapshot(literal!(Name, "first")).into();
    let applied = studio.apply(&studio.project).await?;
    unconfirmed(Ok(applied), &snapshot)?;
    assert_matches!(studio.peer().writes.as_slice(), [_, _, (Method::POST, at, _)] if at == format!("{VOLUMES}/{}/snapshots?project=studio", disk.name).as_str());
    let outputs = recovered.outputs().ok_or("the recovered disk has no outputs")?;
    let ordered = studio.state().await?.record(&snapshot).and_then(|record| record.latest.clone()).ok_or("missing snapshot request")?;
    let object = outputs.values.get("object").ok_or("the recovered disk has no identity")?;
    assert_eq!(ordered.inputs.values.get(&studio.disk.to_string()), Some(object), "the snapshot takes the identity its disk handed over");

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
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), Ok(()))]);
    studio.project = sized(&studio, "37GiB")?;
    unconfirmed(studio.apply(&studio.project).await, &studio.disk)?;
    let resize = studio.recorded().await?;

    studio.project = sized(&studio, "53GiB")?;
    assert_matches!(refusal(studio.apply(&studio.project).await, &studio.disk)?, DeploymentError::Change(ChangeError { fault: Fault::Open, .. }));
    studio.peer().volume = Ok(Volume { config: Config { size: "37GiB".to_owned(), ..disk.config }, ..disk }.visible(CREATED));
    let (repaired, settled) = (studio.repair().await?, studio.recorded().await?);
    assert_eq!((repaired, settled.id, settled.outputs().is_some()), (vec![(studio.disk.clone(), Ok(()))], resize.id, true), "the disk holds the 37 GiB it was sent");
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
    assert_eq!((&absent.address, absent.pending, studio.recorded().await?.outcome.is_some_and(|outcome| outcome.result.is_err())), (&studio.disk, None, true));

    studio.peer().writes.clear();
    studio.peer().sought.clear();
    let (second, disk) = studio.lost_reply().await?;
    assert_ne!(second.id, lost.id, "an absent order goes out again as a request of its own");
    let missing = studio.decide(second.id, Some("fast/elsewhere")).await?;
    assert!(missing.pending.is_some(), "an object its supplier does not show leaves the request open: {missing}");
    assert_eq!(studio.recorded().await?, second, "an ID its supplier does not show is not recorded");
    studio.peer().volume = Ok(disk.visible(CREATED));
    let named = studio.decide(second.id, Some(&format!("fast/{}", disk.name))).await?;
    let settled = studio.recorded().await?;
    assert_eq!((named.pending, settled.id, settled.outputs().is_some()), (None, second.id, true));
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
    let submission = json!({"database": {"instance": "primary", "name": "shop_db"}, "store": {"aws.s3": {"bucket": "archives"}}});
    let request = record.intend(&address, Action::Run, Value::Null, submission, None)?;
    studio.record(address.clone(), record).await?;
    assert_matches!(studio.decide(request, Some("archives/shop_db")).await, Err(_), "an archive is found by its request, so nobody can name another");
    let closed = studio.decide(request, None).await?;
    assert_eq!((&closed.address, closed.pending), (&address, None));
    assert_eq!(studio.state().await?.record(&address).and_then(Record::open), None, "the next capture orders anew");
    Ok(())
}

// --- [PREVIEWS]

#[tokio::test]
async fn the_state_of_a_preview_is_read_and_unlocked_by_its_name() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (document, preview, machine) = (studio.project.document(), literal!(Name, "pr-7-1f3a"), literal!(Name, "web"));
    let root = object_store::path::Path::from(document.backend.as_ref()).join(".previews").join(preview.as_ref());
    let recorded = zirbana_state::Environment { store: Arc::new(Files::new(studio.host.home.join(".zirbana/store"))), root, .. };
    let claim = recorded.claim::<Address, Snapshot>(Scope::everything(), &holder()).await?;
    let mut state = Snapshot::default();
    state.hosts.insert(machine.clone(), "the key it presented".to_owned());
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
    let snapshot = Segment::Snapshot(literal!(Name, "first")).into();
    assert_eq!(applied.outcome.withheld.get(&snapshot), Some(&BTreeMap::new()), "the snapshot waits for the next run");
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
    let owner = async || -> Result<Option<Uuid>, Box<dyn Error>> { Ok(studio.state().await?.held(&studio.disk)?.ok_or("the disk is not recorded")?.owner) };
    studio.peer().volume = shown(Some(ELSEWHERE));

    for foreign in [json!({"adopt": "fast/ledger", "size": "30GiB"}), json!({"adopt": "fast/ledger", "mark": Uuid::from_u128(8)})] {
        let refused = studio.apply(&declaring(Some(foreign.clone()))?).await?;
        assert_matches!(refusal(Ok(refused), &studio.disk)?, DeploymentError::Reported(_), "a disk another project owns is not taken over as {foreign}");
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
    let origin = studio.state().await?.record(&studio.disk).and_then(|record| Some(record.outputs()?.values.get("origin")?.clone()));
    assert_eq!(origin, Some(stated), "an adopted disk stays adopted when `adopt` leaves the definition");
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
    let plan = Box::pin(inspect(&Run::new("plan", Timestamp::now()), project.document(), &Target::Named(studio.environment.clone()), &BTreeSet::new(), &studio.host, false)).await?;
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
    let plan = Box::pin(inspect(&Run::new("plan", Timestamp::now()), studio.project.document(), &Target::Named(studio.environment.clone()), &BTreeSet::new(), &studio.host, false)).await?;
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

#[tokio::test]
async fn a_disk_left_on_a_server_nobody_declares_moves_once_a_person_detached_it() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let running = |devices: Value| Instance { devices, power: Power::Running };
    let (empty, holding) = (running(json!({})), running(json!({"ledger": {"type": "disk", "pool": "fast", "source": "ledger"}})));
    let [old, web] = ["old", "web"].map(str::to_owned);
    studio.ledger(&web, Value::Null, BTreeMap::from([(old.clone(), holding.clone()), (web.clone(), empty.clone())])).await?;
    let machine = Studio::machine(&studio.host.home, "machine:web");
    let project = Studio::reading(&json!({"id": "environment:production", "machines": [machine], "disks": [{"id": "disk:data", "on": "machine:web", "size": "20GiB"}]}))?;

    let refused = studio.apply(&project).await?;
    assert!(refused.plan.is_partial(), "the plan names the disk that cannot leave: {}", refused.plan);
    assert_matches!(refusal(Ok(refused), &studio.disk)?, DeploymentError::Reported(_));
    assert_eq!(studio.peer().writes, [], "nothing changes at the supplier while the disk is held");

    studio.peer().instances.insert(old.clone(), empty.clone());
    studio.peer().replies = [Reply::made()].into();
    drop(studio.apply(&project).await?);
    let peer = studio.peer();
    assert_eq!((&peer.instances, peer.writes.len()), (&BTreeMap::from([(old, empty), (web, holding)]), 1), "one change attaches the free disk to its new machine");
    Ok(())
}

#[tokio::test]
async fn a_disk_whose_detach_got_no_answer_has_left_before_its_server_starts_again() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let old = "old".to_owned();
    let holding = Instance { devices: json!({"ledger": {"type": "disk", "pool": "fast", "source": "ledger"}}), power: Power::Frozen };
    let disk = studio.ledger(&old, json!({"filesystem": "ext4"}), BTreeMap::from([(old.clone(), holding)])).await?;
    let mount = json!({"path": "/var/lib/zirbana/disks/ledger", "uuid": ELSEWHERE, "format": "ext4"});
    let mounted = json!({"disk": disk, "machine": {"id": old, "immutable": old}, "mount": mount, "device_bytes": 21_474_836_480_u64, "capacity_bytes": 21_474_836_480_u64});
    studio.completed("disk:data/filesystem", Value::Null, Outputs::default().with("mount", &mounted)?).await?;
    let machine = Studio::machine(&studio.host.home, "machine:old");
    let leaving = json!({"id": "disk:data", "on": "machine:old", "size": "20GiB", "filesystem": "ext4", "detached": true});
    let project = Studio::reading(&json!({"id": "environment:production", "machines": [machine], "disks": [leaving]}))?;

    studio.peer().replies = [Reply::made(), Reply::Lost].into();
    unconfirmed(studio.apply(&project).await, &"disk:data/attachment/release".parse()?)?;
    studio.peer().replies = [Reply::made(), Reply::made()].into();
    drop(studio.apply(&project).await?);
    let peer = studio.peer();
    let sent = peer.writes.iter().map(|(_, at, _)| at.path()).collect::<Vec<_>>();
    let [power, devices] = ["/1.0/instances/old/state", "/1.0/instances/old"];
    assert_eq!(sent, [power, devices, devices, power], "the server stops once, the detach goes out again, and only then the server starts");
    assert_eq!(peer.instances, BTreeMap::from([(old, Instance { devices: json!({}), power: Power::Running })]));
    Ok(())
}
