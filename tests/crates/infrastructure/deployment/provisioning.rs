use core::error::Error;
use core::pin::pin;
use core::{assert_matches, mem};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{env, io};

use axum::body::{Body, Bytes};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytesize::ByteSize;
use futures::stream;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{DocumentError, Project, Version};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_deployment::accounts::AccountError;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inspection::{Decision, decide, repair};
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::rollout::Applied;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_provisioning::execution::{ChangeError, Fault, Outputs};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Files;

use super::incus;

// --- [VALUES] --------------------------------------------------------------------------

const VOLUMES: &str = "/1.0/storage-pools/fast/volumes/custom";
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
    fn visible(&self, created: Timestamp) -> Reply { Reply::Found(json!({"name": self.name, "content_type": self.content_type, "config": self.config, "created_at": created, "description": ""})) }
}

#[derive(Default)]
enum Reply {
    #[default]
    Absent,
    Forbidden,
    Held(Arc<Notify>),
    Found(Value),
}

impl Reply {
    fn status(operation: Uuid, code: u16) -> Self { Self::Found(json!({"id": operation, "status_code": code, "err": ""})) }

    fn answer(&self) -> Response {
        match self {
            Self::Absent => incus::refused(StatusCode::NOT_FOUND, "Resource not found"),
            Self::Forbidden => incus::refused(StatusCode::FORBIDDEN, "Forbidden"),
            Self::Held(reached) => {
                reached.notify_one();
                Body::from_stream(stream::pending::<io::Result<Bytes>>()).into_response()
            }
            Self::Found(metadata) => incus::found(metadata),
        }
    }
}

#[derive(Default)]
struct Incus {
    volume: Reply,
    status: Reply,
    operation: Option<Uuid>,
    is_full: bool,
    sought: BTreeSet<String>,
    writes: Vec<(Method, Uri, Bytes)>,
}

impl Incus {
    fn answer(&mut self, method: Method, uri: Uri, body: Bytes) -> Response {
        let address = uri.to_string();
        let path = address.strip_prefix("/1.0/").and_then(|path| path.strip_suffix("?project=studio")).unwrap_or_default().split('/').collect::<Vec<_>>();
        match (method, path.as_slice()) {
            (Method::GET, ["resources"]) => incus::found(&json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}})),
            (Method::GET, ["projects", "studio", "state"]) => incus::found(&json!({"resources": {}})),
            (Method::GET, ["operations", id]) if self.operation.is_some_and(|operation| operation.to_string() == *id) => self.status.answer(),
            (Method::GET, ["storage-pools", "fast", "volumes", "custom", name]) => {
                self.sought.insert((*name).to_owned());
                self.volume.answer()
            }
            (Method::GET, ["storage-pools", "fast", "volumes", "custom", _, "snapshots", _]) => Reply::Absent.answer(),
            (Method::GET, _) if address == format!("{VOLUMES}?project=studio&recursion=1") => match &self.volume {
                Reply::Found(volume) => incus::found(&json!([volume])),
                held => held.answer(),
            },
            (Method::GET, _) => incus::refused(StatusCode::NOT_IMPLEMENTED, "Unexpected read"),
            (change, _) => {
                let receipt = self.operation.filter(|_| self.writes.is_empty());
                self.writes.push((change, uri, body));
                if self.is_full { incus::refused(StatusCode::BAD_REQUEST, "No space left") } else { incus::submitted(receipt) }
            }
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

struct Studio {
    incus: Arc<Mutex<Incus>>,
    project: Project,
    host: Host,
    environment: Name,
    disk: Address,
    _peer: AbortOnDropHandle<io::Result<()>>,
    _home: TempDir,
}

impl Studio {
    fn project(home: &Path, size: &str) -> Result<Project, DocumentError> { Self::declaring(home, Some(&json!({"size": size}))) }

    fn declaring(home: &Path, disk: Option<&Value>) -> Result<Project, DocumentError> {
        let web = json!({
            "id": "machine:web",
            "capacity": {"incus.machine": {"endpoint": {"unix": home.join("incus.socket")}, "project": "studio", "image": "debian/13", "pool": "fast"}},
            "connection": {"identity": {"sshAgent": {}}},
        });
        let stated = disk.iter().flat_map(|stated| stated.as_object().into_iter().flatten()).map(|(field, value)| (field.clone(), value.clone()));
        let placed = json!({"id": "disk:data", "on": "machine:web", "detached": true});
        let data = placed.as_object().into_iter().flatten().map(|(field, value)| (field.clone(), value.clone())).chain(stated).collect::<Value>();
        let (disks, first) = (disk.iter().map(|_| data.clone()).collect::<Vec<_>>(), json!({"id": "snapshot:first", "source": "disk:data"}));
        let snapshots = disk.iter().filter(|disk| disk.get("size").is_some()).map(|_| first.clone()).collect::<Vec<_>>();
        let production = json!({"id": "environment:production", "machines": [web], "disks": disks, "snapshots": snapshots});
        Project::from_json(json!({"schema": Version::VERSION, "backend": "tools", "environments": [production]}).to_string().as_bytes())
    }

    fn new() -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new_in("/tmp")?;
        let host = Host {
            root: home.path().to_owned(),
            home: home.path().to_owned(),
            path: env::var_os("PATH").unwrap_or_default(),
            engine: Engine::read(env::current_exe()?)?,
            auth_config: None,
            doppler_token: None,
            started: Timestamp::now(),
        };
        let incus = Arc::<Mutex<Incus>>::default();
        let endpoint = Arc::clone(&incus);
        let project = Self::project(home.path(), "20GiB")?;
        let peer = incus::serve(&home.path().join("incus.socket"), move |method, uri, body| endpoint.lock().answer(method, uri, body))?;
        Ok(Self { incus, project, host, environment: literal!(Name, "production"), disk: Segment::Disk(literal!(Name, "data")).into(), _peer: peer, _home: home })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock() }

    async fn apply(&self, project: &Project) -> Result<Applied, DeploymentError> { self.apply_until(project, CancellationToken::new()).await }

    async fn apply_until(&self, project: &Project, token: CancellationToken) -> Result<Applied, DeploymentError> {
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), project.document(), &self.environment, &BTreeSet::new(), &self.host).await?;
        Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()).with_cancellation(token), None)).await
    }

    async fn interrupt(&self, lookup: fn(&mut Incus) -> &mut Reply) -> Result<(), Box<dyn Error>> {
        let reached = Arc::new(Notify::new());
        *lookup(&mut self.peer()) = Reply::Held(Arc::clone(&reached));
        let stop = CancellationToken::new();
        let mut applying = pin!(self.apply_until(&self.project, stop.clone()));
        tokio::select! {
            () = reached.notified() => Ok(()),
            result = &mut applying => Err(format!("apply ended before the lookup: {result:?}")),
        }?;
        stop.cancel();
        let ended = applying.await?.outcome.failures;
        assert!(ended.iter().any(|failure| matches!(failure, DeploymentError::Ended { cancel: Cancel::Requested, .. })), "the run says that it was stopped: {ended:?}");
        Ok(())
    }

    async fn repair(&self) -> Result<Vec<(Address, Result<(), String>)>, DeploymentError> {
        let report = repair(&Run::new("state repair", Timestamp::now()), self.project.document(), &self.host, &self.environment, Some(&literal!(Name, "web"))).await?;
        Ok(report.resources.into_iter().collect())
    }

    async fn decide(&self, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
        decide(&Run::new("state settle", Timestamp::now()), self.project.document(), &self.host, &self.environment, request, object).await
    }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> {
        let store = ClaimStore::new(Files::new(EngineHome::User(&self.host.home).path(Location::Directory(Directory::Store))), &self.project.document().backend, None);
        Ok(store.read(&self.environment).await?)
    }

    async fn recorded(&self) -> Result<Request<Address>, Box<dyn Error>> {
        let Record { standing, latest, .. } = self.state().await?.record(&self.disk).cloned().ok_or("missing disk request")?;
        Ok(latest.or(standing).ok_or("missing disk request")?)
    }

    async fn pending(&self, request: &Request<Address>) -> Result<(), Box<dyn Error>> {
        assert_matches!(self.repair().await?.as_slice(), [(reported, Err(_))] if *reported == self.disk, "{}", self.disk);
        assert_same(&self.recorded().await?, request)?;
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

fn ledger(owner: Option<Uuid>) -> Reply {
    let config = owner.map_or_else(|| json!({"size": "20GiB"}), |owner| json!({"size": "20GiB", "user.owning-request": owner}));
    Reply::Found(json!({"name": "ledger", "content_type": "block", "config": config, "created_at": CREATED, "description": ""}))
}

#[track_caller]
fn assert_same(recorded: &Request<Address>, expected: &Request<Address>) -> Result<(), serde_json::Error> {
    assert_eq!(serde_json::to_value(recorded)?, serde_json::to_value(expected)?, "request {} stays as it was recorded", expected.id);
    Ok(())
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
fn failure(result: Result<Applied, DeploymentError>, target: &Address) -> Result<ChangeError<Address>, Box<dyn Error>> {
    match refusal(result, target)? {
        DeploymentError::Change(error) => Ok(error),
        error => Err(error.into()),
    }
}

#[track_caller]
fn unconfirmed(result: Result<Applied, DeploymentError>, target: &Address) -> Result<(), Box<dyn Error>> {
    assert_matches!(refusal(result, target)?, DeploymentError::Account(AccountError::Provider(ProviderError::Unconfirmed(_))), "{target}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_corrected_plan_replaces_an_order_that_was_never_sent() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Resize {
        config: Config,
    }

    let mut studio = Studio::new()?;
    studio.interrupt(|peer| &mut peer.volume).await?;
    let stopped = studio.recorded().await?;
    assert_eq!((stopped.receipt.is_none(), matches!(stopped.outcome, Some(Err(_)))), (true, true), "a request that never left the controller is closed, with its reason");

    let interrupted = mem::take(&mut *studio.peer());
    assert_eq!(interrupted.writes, []);
    let original = mem::replace(&mut studio.project, Studio::project(&studio.host.home, "37GiB")?);
    unconfirmed(studio.apply(&studio.project).await, &studio.disk)?;
    let (sent, disk) = studio.order().await?;
    assert_eq!((disk.content_type.as_str(), disk.config.size.parse::<ByteSize>()?), ("block", ByteSize::gib(37)));

    let reverted = studio.apply(&original).await;
    assert_matches!(failure(reverted, &studio.disk)?, ChangeError { fault: Fault::Open, .. });
    assert_same(&studio.recorded().await?, &sent)?;
    assert_eq!(studio.peer().writes.len(), 1, "a sent order holds against another plan");

    studio.peer().volume = disk.visible(CREATED);
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), Ok(()))]);
    unconfirmed(studio.apply(&Studio::project(&studio.host.home, "53GiB")?).await, &studio.disk)?;
    let growing = studio.recorded().await?;
    assert_eq!((growing.action, growing.outcome.is_none()), (Action::Update, true));
    let peer = studio.peer();
    let resized = match peer.writes.as_slice() {
        [_, (Method::PUT, at, body)] if at == format!("{VOLUMES}/{}?project=studio", disk.name).as_str() => Ok(read::<Resize>(body)?.config),
        writes => Err(format!("expected a resize on {}, got {writes:?}", disk.name)),
    }?;
    assert_eq!((resized.owner, resized.size.parse::<ByteSize>()?), (sent.id, ByteSize::gib(53)));
    Ok(())
}

#[rstest]
#[case::absent(|_| Reply::Absent)]
#[case::unreadable(|_| Reply::Forbidden)]
#[case::foreign_owner(|disk: Volume| Volume { config: Config { owner: uuid!("9ef941d1-8d13-4a98-94b7-4e58ea3c86bb"), ..disk.config }, ..disk }.visible(CREATED))]
#[tokio::test]
async fn repair_keeps_the_original_request_open_without_its_disk(#[case] listing: fn(Volume) -> Reply) -> Result<(), Box<dyn Error>> {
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

    studio.peer().volume = disk.visible(CREATED);
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), Ok(()))]);
    let recovered = studio.recorded().await?;
    assert_eq!((recovered.id, matches!(recovered.outcome, Some(Ok(_)))), (pending.id, true));

    studio.peer().volume = disk.visible(CREATED + SignedDuration::from_secs(1));
    let changed = studio.apply(&studio.project).await?;
    assert!(changed.plan.partial(), "the plan names the disk with another identity");
    assert_matches!(refusal(Ok(changed), &studio.disk)?, DeploymentError::Reported(_));
    assert_eq!(studio.peer().writes.len(), 2, "the replacement cannot supply the requested snapshot");

    studio.peer().volume = disk.visible(CREATED);
    let snapshot = Segment::Snapshot(literal!(Name, "first")).into();
    let applied = studio.apply(&studio.project).await?;
    assert!(applied.plan.to_string().contains("  disk:data: `object` of disk:data\n"), "the plan says what the snapshot takes: {}", applied.plan);
    unconfirmed(Ok(applied), &snapshot)?;
    assert_matches!(studio.peer().writes.as_slice(), [_, _, (Method::POST, at, _)] if at == format!("{VOLUMES}/{}/snapshots?project=studio", disk.name).as_str());
    let Some(Ok(Outputs { values, .. })) = recovered.outcome else { return Err("the recovered disk has no outputs".into()) };
    let ordered = studio.state().await?.record(&snapshot).and_then(|record| record.latest.clone()).ok_or("missing snapshot request")?;
    assert_eq!(ordered.inputs.values.get(&studio.disk.to_string()), values.get("object"), "the snapshot takes the identity its disk handed over");

    unconfirmed(studio.apply(&studio.project).await, &snapshot)?;
    assert_matches!(studio.peer().writes.as_slice(), [_, _, sent, again] if sent == again, "the order resumes with the identity it was sent with");
    Ok(())
}

#[tokio::test]
async fn a_visible_disk_waits_for_its_own_operation_to_finish() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let operation = uuid!("fa34a914-5f6d-48ab-9ec1-23ad3ab879e5");
    studio.peer().operation = Some(operation);
    studio.interrupt(|peer| &mut peer.status).await?;
    let (pending, disk) = studio.order().await?;

    studio.peer().volume = disk.visible(CREATED);
    studio.peer().status = Reply::status(pending.id, 200);
    let mismatch = refusal(studio.apply(&studio.project).await, &studio.disk)?;
    assert_matches!(mismatch, DeploymentError::Account(AccountError::Provider(ProviderError::Sdk { provider: Provider::Incus, .. })), "request {} is not operation {operation}", pending.id);
    assert_same(&studio.recorded().await?, &pending)?;

    studio.peer().status = Reply::status(operation, 103);
    studio.pending(&pending).await?;

    studio.peer().status = Reply::status(operation, 200);
    studio.peer().volume = Reply::Absent;
    studio.pending(&pending).await?;
    studio.peer().volume = disk.visible(CREATED);
    assert_eq!(studio.repair().await?, [(studio.disk.clone(), Ok(()))]);
    assert_eq!(studio.peer().writes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_operator_decides_a_lost_order_and_the_next_apply_follows_the_decision() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (lost, _) = studio.lost_reply().await?;
    assert_matches!(studio.decide(Uuid::from_u128(1), None).await, Err(DeploymentError::Unsupported { .. }));
    assert_same(&studio.recorded().await?, &lost)?;
    let absent = studio.decide(lost.id, None).await?;
    assert_eq!((&absent.address, absent.pending, matches!(studio.recorded().await?.outcome, Some(Err(_)))), (&studio.disk, None, true));

    studio.peer().writes.clear();
    let (second, disk) = studio.lost_reply().await?;
    assert_ne!(second.id, lost.id, "an absent order goes out again as a request of its own");
    let missing = studio.decide(second.id, Some("fast/elsewhere")).await?;
    assert!(missing.pending.is_some(), "an object its supplier does not show leaves the request open: {missing}");
    studio.peer().volume = disk.visible(CREATED);
    let named = studio.decide(second.id, Some(&format!("fast/{}", disk.name))).await?;
    let settled = studio.recorded().await?;
    assert_eq!((named.pending, settled.id, matches!(settled.outcome, Some(Ok(_)))), (None, second.id, true));
    assert_eq!(studio.peer().writes.len(), 1, "a decision orders nothing");
    Ok(())
}

#[tokio::test]
async fn a_disk_made_elsewhere_is_read_then_adopted_and_never_removed_unnamed() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let declaring = |disk: Option<Value>| Studio::declaring(&studio.host.home, disk.as_ref());
    let owner = async || -> Result<Option<Uuid>, Box<dyn Error>> { Ok(studio.state().await?.held(&studio.disk)?.ok_or("the disk is not recorded")?.owner) };
    let elsewhere = Uuid::from_u128(7);
    studio.peer().volume = ledger(Some(elsewhere));

    let refused = studio.apply(&declaring(Some(json!({"adopt": "fast/ledger", "size": "30GiB"})))?).await?;
    let plan = refused.plan.to_string();
    let held = format!("disk fast/ledger (ledger) belongs to another project through request {elsewhere}, owner conflicts: it has another owner, bytes changes");
    assert!(plan.contains(&held) && plan.contains("disk fields an owner manages: attached, bytes"), "the plan shows what the account holds before adoption: {plan}");
    assert_matches!(refusal(Ok(refused), &studio.disk)?, DeploymentError::Reported(_), "a disk another project owns is not taken over");
    assert_eq!(studio.peer().writes, [], "a refused adoption sends nothing");
    let read = declaring(Some(json!({"existing": "fast/ledger"})))?;
    drop(studio.apply(&read).await?);
    assert_eq!((owner().await?, studio.peer().writes.len()), (None, 0), "reading records the disk of another owner and changes nothing");

    studio.peer().volume = ledger(None);
    unconfirmed(studio.apply(&declaring(Some(json!({"adopt": "fast/ledger"})))?).await, &studio.disk)?;
    let request = studio.recorded().await?;
    assert_matches!(studio.peer().writes.as_slice(), [(Method::PUT, at, _)] if at == format!("{VOLUMES}/ledger?project=studio").as_str());
    studio.peer().volume = ledger(Some(request.id));
    drop(studio.apply(&declaring(Some(json!({"adopt": "fast/ledger"})))?).await?);
    assert_eq!((owner().await?, studio.peer().writes.len()), (Some(request.id), 1), "adoption marks the disk once");

    let moved = studio.apply(&declaring(Some(json!({"existing": "fast/other"})))?).await?;
    assert!(moved.plan.partial(), "another ID is refused while the environment manages the first disk: {}", moved.plan);
    drop(studio.apply(&read).await?);
    assert_eq!(owner().await?, None, "`existing` on the same disk lets go of it");
    let absent = studio.apply(&declaring(None)?).await?;
    assert!(absent.plan.to_string().contains("undeclared: disk:data stays at its provider"), "{}", absent.plan);
    assert_eq!(studio.peer().writes.len(), 1, "nothing removes a disk the environment only read");
    Ok(())
}

#[tokio::test]
async fn an_adopted_disk_that_could_not_grow_stays_on_record_and_grows_with_a_later_apply() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let growing = Studio::declaring(&studio.host.home, Some(&json!({"adopt": "fast/ledger", "size": "30GiB"})))?;
    studio.peer().volume = ledger(None);
    unconfirmed(studio.apply(&growing).await, &studio.disk)?;
    let adopted = studio.recorded().await?;
    (studio.peer().volume, studio.peer().is_full) = (ledger(Some(adopted.id)), true);
    assert_matches!(refusal(studio.apply(&growing).await, &studio.disk)?, DeploymentError::Account(AccountError::Provider(ProviderError::Answered { status: StatusCode::BAD_REQUEST, .. })));
    let record = studio.state().await?.record(&studio.disk).cloned().ok_or("missing disk request")?;
    assert_eq!((record.basis(), record.open().is_none(), record.left().count()), (Some(adopted.id), true, 1), "{record:?}");

    studio.peer().is_full = false;
    unconfirmed(studio.apply(&growing).await, &studio.disk)?;
    assert_matches!(studio.peer().writes.as_slice(), [_, (Method::PUT, _, refused), (Method::PUT, _, sent)] if refused == sent, "the growth goes out again to the disk that carries the first mark");
    Ok(())
}
