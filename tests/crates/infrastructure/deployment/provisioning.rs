use core::error::Error;
use core::pin::pin;
use core::{assert_matches, mem};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
use zirbana::reference::Segment;
use zirbana_accounts::{Provider, ProviderError};
use zirbana_deployment::accounts::AccountError;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inspection::repair;
use zirbana_deployment::journal::{Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::rollout::Applied;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_deployment::{Cancel, DeploymentError};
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
            (Method::GET, _) if address == format!("{VOLUMES}?project=studio&recursion=2") => match &self.volume {
                Reply::Found(volume) => incus::found(&json!([volume])),
                held => held.answer(),
            },
            (Method::GET, _) => incus::refused(StatusCode::NOT_IMPLEMENTED, "Unexpected read"),
            (change, _) => {
                let receipt = self.operation.filter(|_| self.writes.is_empty());
                self.writes.push((change, uri, body));
                incus::submitted(receipt)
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
    disk: OperationTarget,
    _peer: AbortOnDropHandle<io::Result<()>>,
    _home: TempDir,
}

impl Studio {
    fn project(home: &Path, size: &str) -> Result<Project, DocumentError> {
        let web = json!({
            "id": "machine:web",
            "capacity": {"incus.machine": {"endpoint": {"unix": home.join("incus.socket")}, "project": "studio", "image": "debian/13", "pool": "fast"}},
            "connection": {"identity": {"sshAgent": {}}},
        });
        let data = json!({"id": "disk:data", "on": "machine:web", "detached": true, "size": size});
        let first = json!({"id": "snapshot:first", "source": "disk:data"});
        let production = json!({"id": "environment:production", "machines": [web], "disks": [data], "snapshots": [first]});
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
        let peer = incus::serve(&home.path().join("incus.socket"), move |method, uri, body| endpoint.lock().unwrap_or_else(PoisonError::into_inner).answer(method, uri, body))?;
        Ok(Self { incus, project, host, environment: literal!(Name, "production"), disk: OperationTarget::Disk(literal!(Name, "data")), _peer: peer, _home: home })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock().unwrap_or_else(PoisonError::into_inner) }

    async fn apply(&self, project: &Project) -> Result<Applied, DeploymentError> { self.apply_until(project, CancellationToken::new()).await }

    async fn apply_until(&self, project: &Project, token: CancellationToken) -> Result<Applied, DeploymentError> {
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), project.document(), &self.environment, &self.host).await?;
        Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()).with_cancellation(token), None)).await
    }

    async fn interrupt(&self, lookup: fn(&mut Incus) -> &mut Reply) -> Result<(OperationId, Operation), Box<dyn Error>> {
        let reached = Arc::new(Notify::new());
        *lookup(&mut self.peer()) = Reply::Held(Arc::clone(&reached));
        let stop = CancellationToken::new();
        let mut applying = pin!(self.apply_until(&self.project, stop.clone()));
        tokio::select! {
            () = reached.notified() => Ok(()),
            result = &mut applying => Err(format!("apply ended before the lookup: {result:?}")),
        }?;
        let recorded = self.recorded().await?;
        stop.cancel();
        let ended = applying.await?.outcome.failures;
        assert!(ended.iter().any(|failure| matches!(failure, DeploymentError::Ended { cancel: Cancel::Requested, .. })), "the run says that it was stopped: {ended:?}");
        Ok(recorded)
    }

    async fn repair(&self) -> Result<Vec<(OperationId, Result<OperationOutcome, String>)>, DeploymentError> {
        let report = repair(&Run::new("state repair", Timestamp::now()), self.project.document(), &self.host, &self.environment, Some(&literal!(Name, "web"))).await?;
        Ok(report.operations)
    }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> {
        let store = ClaimStore::new(Files::new(EngineHome::User(&self.host.home).path(Location::Directory(Directory::Store))), &self.project.document().backend, None);
        Ok(store.read(&self.environment).await?)
    }

    async fn recorded(&self) -> Result<(OperationId, Operation), Box<dyn Error>> {
        let state = self.state().await?;
        let (id, operation) = state.journal().latest_where(&self.disk, |_, _| true).ok_or("missing disk request")?;
        Ok((id.clone(), operation.clone()))
    }

    async fn settled(&self, id: &OperationId) -> Result<Operation, Box<dyn Error>> { Ok(self.state().await?.journal().require(id)?.clone()) }

    async fn pending(&self, id: &OperationId, request: &Operation) -> Result<(), Box<dyn Error>> {
        assert_matches!(self.repair().await?.as_slice(), [(reported, Err(_))] if reported == id, "{id}");
        let (recorded, operation) = self.recorded().await?;
        assert_eq!((&recorded, &operation), (id, request), "repair must keep {id} open");
        assert_eq!(self.peer().writes.len(), 1, "repair can only observe {id}");
        Ok(())
    }

    async fn lost_reply(&self) -> Result<(OperationId, Operation, Volume), Box<dyn Error>> {
        unconfirmed(self.apply(&self.project).await, &self.disk)?;
        self.order().await
    }

    async fn order(&self) -> Result<(OperationId, Operation, Volume), Box<dyn Error>> {
        let (id, operation) = self.recorded().await?;
        let mut peer = self.peer();
        let volume = match peer.writes.as_slice() {
            [(Method::POST, at, body)] if at == format!("{VOLUMES}?project=studio").as_str() => Ok(read::<Volume>(body)?),
            writes => Err(format!("expected one volume order, got {writes:?}")),
        }?;
        assert_eq!((id.action, operation.outcome(), volume.config.owner), (OperationAction::Create, None, operation.request()), "pending order for {}", volume.name);
        assert_eq!(mem::take(&mut peer.sought), BTreeSet::from([volume.name.clone()]), "request {} looks for the disk it orders", operation.request());
        Ok((id, operation, volume))
    }
}

#[track_caller]
fn failure(result: Result<Applied, DeploymentError>, target: &OperationTarget) -> Result<DeploymentError, Box<dyn Error>> {
    let address = match target {
        OperationTarget::Disk(name) => Segment::Disk(name.clone()),
        OperationTarget::Snapshot(name) => Segment::Snapshot(name.clone()),
        _ => return Err(format!("{target} is neither a disk nor a snapshot").into()),
    };
    let expected = Subject::Declared(address.into());
    let found = result?.outcome.failures.into_iter().find_map(|failure| match failure {
        DeploymentError::At { subject, source } if subject == expected => Some(*source),
        _ => None,
    });
    found.ok_or_else(|| format!("expected a failure for {target}").into())
}

#[track_caller]
fn unconfirmed(result: Result<Applied, DeploymentError>, target: &OperationTarget) -> Result<(), Box<dyn Error>> {
    assert_matches!(failure(result, target)?, DeploymentError::Account(AccountError::Provider(ProviderError::Unconfirmed(_))), "{target}");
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
    let (id, prepared) = studio.interrupt(|peer| &mut peer.volume).await?;
    assert_eq!((id.action, prepared.outcome()), (OperationAction::Create, None));
    assert_eq!(studio.peer().writes, [], "request {} has not left the controller", prepared.request());

    let interrupted = mem::take(&mut *studio.peer());
    assert_eq!(interrupted.writes, []);
    let original = mem::replace(&mut studio.project, Studio::project(&studio.host.home, "37GiB")?);
    unconfirmed(studio.apply(&studio.project).await, &studio.disk)?;
    let planned = format!("volume-{}", prepared.request().simple());
    assert!(studio.peer().sought.remove(&planned), "the plan looks for {planned} while its request is open");
    let (replacement, sent, disk) = studio.order().await?;
    assert_ne!((&replacement, sent.request()), (&id, prepared.request()), "the corrected plan has a request of its own");
    assert_eq!((disk.content_type.as_str(), disk.config.size.parse::<ByteSize>()?), ("block", ByteSize::gib(37)));
    let replaced = studio.settled(&id).await?;
    assert_eq!((replaced.request(), replaced.receipts()), (prepared.request(), prepared.receipts()), "the first request keeps its ID and intent");
    assert_matches!(replaced.outcome(), Some(OperationOutcome::Rejected { .. }));

    let reverted = studio.apply(&original).await;
    assert_matches!(failure(reverted, &studio.disk)?, DeploymentError::Resource { .. });
    assert_eq!(studio.recorded().await?, (replacement.clone(), sent.clone()), "a sent order holds against another plan");
    assert_eq!(studio.peer().writes.len(), 1);

    studio.peer().volume = disk.visible(CREATED);
    assert_eq!(studio.repair().await?, [(replacement, Ok(OperationOutcome::Applied))]);
    unconfirmed(studio.apply(&Studio::project(&studio.host.home, "53GiB")?).await, &studio.disk)?;
    let (growth, growing) = studio.recorded().await?;
    assert_eq!((growth.action, growing.outcome()), (OperationAction::Grow, None));
    let peer = studio.peer();
    let resized = match peer.writes.as_slice() {
        [_, (Method::PUT, at, body)] if at == format!("{VOLUMES}/{}?project=studio", disk.name).as_str() => Ok(read::<Resize>(body)?.config),
        writes => Err(format!("expected a resize on {}, got {writes:?}", disk.name)),
    }?;
    assert_eq!((resized.owner, resized.size.parse::<ByteSize>()?), (sent.request(), ByteSize::gib(53)));
    Ok(())
}

#[rstest]
#[case::absent(|_| Reply::Absent)]
#[case::unreadable(|_| Reply::Forbidden)]
#[case::foreign_owner(|disk: Volume| Volume { config: Config { owner: uuid!("9ef941d1-8d13-4a98-94b7-4e58ea3c86bb"), ..disk.config }, ..disk }.visible(CREATED))]
#[tokio::test]
async fn repair_keeps_the_original_request_open_without_its_disk(#[case] listing: fn(Volume) -> Reply) -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (id, pending, disk) = studio.lost_reply().await?;
    let ordered = BTreeSet::from([disk.name.clone()]);
    studio.peer().volume = listing(disk);
    studio.pending(&id, &pending).await?;
    assert_eq!(studio.peer().sought, ordered, "repair of {id} reads its own disk");
    Ok(())
}

#[tokio::test]
async fn only_the_recovered_disk_releases_its_snapshot() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let (id, pending, disk) = studio.lost_reply().await?;
    let retry = studio.apply(&studio.project).await;
    assert_eq!(studio.peer().writes.len(), 1, "an absent disk with a lost reply cannot be ordered again");
    assert_matches!(failure(retry, &studio.disk)?, DeploymentError::Resource { .. });
    assert_eq!(studio.recorded().await?, (id.clone(), pending.clone()));

    studio.peer().volume = disk.visible(CREATED);
    assert_eq!(studio.repair().await?, [(id.clone(), Ok(OperationOutcome::Applied))]);
    let (recorded, recovered) = studio.recorded().await?;
    assert_eq!((recorded, recovered.request(), recovered.outcome()), (id, pending.request(), Some(&OperationOutcome::Applied)));

    studio.peer().volume = disk.visible(CREATED + SignedDuration::from_secs(1));
    let changed = studio.apply(&studio.project).await?;
    assert!(changed.plan.partial(), "the plan names the disk with another identity");
    failure(Ok(changed), &studio.disk)?;
    assert_eq!(studio.peer().writes.len(), 1, "the replacement cannot supply the requested snapshot");

    studio.peer().volume = disk.visible(CREATED);
    let snapshot = OperationTarget::Snapshot(literal!(Name, "first"));
    unconfirmed(studio.apply(&studio.project).await, &snapshot)?;
    let repeated = studio.apply(&studio.project).await;
    assert_matches!(studio.peer().writes.as_slice(), [_, (Method::POST, at, _)] if at == format!("{VOLUMES}/{}/snapshots?project=studio", disk.name).as_str());
    assert_matches!(failure(repeated, &snapshot)?, DeploymentError::Resource { .. });
    Ok(())
}

#[tokio::test]
async fn a_visible_disk_waits_for_its_own_operation_to_finish() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    let operation = uuid!("fa34a914-5f6d-48ab-9ec1-23ad3ab879e5");
    studio.peer().operation = Some(operation);
    let polling = studio.interrupt(|peer| &mut peer.status).await?;
    let (id, pending, disk) = studio.order().await?;
    assert_eq!(polling, (id.clone(), pending.clone()), "the receipt survives interruption at the first poll");

    studio.peer().volume = disk.visible(CREATED);
    studio.peer().status = Reply::status(pending.request(), 200);
    let mismatch = failure(studio.apply(&studio.project).await, &studio.disk)?;
    assert_matches!(mismatch, DeploymentError::Account(AccountError::Provider(ProviderError::Sdk { provider: Provider::Incus, .. })), "request {} is not operation {operation}", pending.request());
    assert_eq!(studio.recorded().await?, (id.clone(), pending.clone()));

    studio.peer().status = Reply::status(operation, 103);
    studio.pending(&id, &pending).await?;

    studio.peer().status = Reply::status(operation, 200);
    studio.peer().volume = Reply::Absent;
    studio.pending(&id, &pending).await?;
    studio.peer().volume = disk.visible(CREATED);
    assert_eq!(studio.repair().await?, [(id, Ok(OperationOutcome::Applied))]);
    assert_eq!(studio.peer().writes.len(), 1);
    Ok(())
}
