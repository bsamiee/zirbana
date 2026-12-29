use core::error::Error;
use core::future::ready;
use core::{assert_matches, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{env, io};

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
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inspection::{Decision, decide, repair};
use zirbana_deployment::plan::{Proposal, Target, inspect};
use zirbana_deployment::rollout::Applied;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_provisioning::execution::{ChangeError, Fault, Outputs};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Files, Scope, StateFailure};

use super::environments::holder;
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

struct Incus {
    volume: Result<Value, StatusCode>,
    sought: BTreeSet<String>,
    writes: Vec<(Method, Uri, Bytes)>,
}

impl Incus {
    fn answer(&mut self, method: Method, uri: Uri, body: Bytes) -> Response {
        let address = uri.to_string();
        let path = address.strip_prefix("/1.0/").and_then(|path| path.strip_suffix("?project=studio")).unwrap_or_default().split('/').collect::<Vec<_>>();
        let read = match (method, path.as_slice()) {
            (Method::GET, ["resources"]) => Ok(json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}})),
            (Method::GET, ["projects", "studio", "state"]) => Ok(json!({"resources": {}})),
            (Method::GET, ["storage-pools", "fast", "volumes", "custom", name]) => {
                self.sought.insert((*name).to_owned());
                self.volume.clone()
            }
            (Method::GET, ["storage-pools", "fast", "volumes", "custom", _, "snapshots", _]) => Err(StatusCode::NOT_FOUND),
            (Method::GET, _) if address == format!("{VOLUMES}?project=studio&recursion=1") => self.volume.clone().map(|volume| json!([volume])),
            (Method::GET, _) => Err(StatusCode::NOT_IMPLEMENTED),
            (change, _) => {
                self.writes.push((change, uri, body));
                let lost = stream::iter([Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))]);
                return (StatusCode::ACCEPTED, Body::from_stream(lost)).into_response();
            }
        };
        match read {
            Ok(metadata) => ([(header::ETAG, "\"v1\"")], json!({"type": "sync", "metadata": metadata}).to_string()).into_response(),
            Err(status) => (status, json!({"type": "error", "error_code": status.as_u16(), "error": status.canonical_reason()}).to_string()).into_response(),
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
        let host = Host {
            root: home.path().to_owned(),
            secret_root: None,
            sql: None,
            home: home.path().to_owned(),
            path: env::var_os("PATH").unwrap_or_default(),
            engine: Engine::read(env::current_exe()?)?,
            started: Timestamp::now(),
        };
        let incus = Arc::new(Mutex::new(Incus { volume: Err(StatusCode::NOT_FOUND), sought: BTreeSet::new(), writes: Vec::new() }));
        let endpoint = Arc::clone(&incus);
        let project = Self::declaring(home.path(), Some(&json!({"size": "20GiB"})))?;
        let router = Router::new().fallback(move |method, uri, body| ready(endpoint.lock().answer(method, uri, body)));
        let peer = AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(home.path().join("incus.socket"))?, router).into_future()));
        Ok(Self { incus, project, host, environment: literal!(Name, "production"), disk: Segment::Disk(literal!(Name, "data")).into(), _peer: peer, _home: home })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock() }

    async fn apply(&self, project: &Project) -> Result<Applied, DeploymentError> {
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), project.document(), &self.environment, &BTreeSet::new(), &self.host).await?;
        Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await
    }

    async fn repair(&self) -> Result<Vec<(Address, Result<(), String>)>, DeploymentError> {
        let report = repair(&Run::new("state repair", Timestamp::now()), self.project.document(), &self.host, &self.environment, Some(&literal!(Name, "web"))).await?;
        Ok(report.resources.into_iter().collect())
    }

    async fn decide(&self, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
        decide(&Run::new("state settle", Timestamp::now()), self.project.document(), &self.host, &self.environment, request, object).await
    }

    fn store(&self) -> ClaimStore { ClaimStore::new(Files::new(EngineHome::User(&self.host.home).path(Location::Directory(Directory::Store))), &self.project.document().backend, None) }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store().read(&self.environment).await?) }

    async fn attached(&self, disk: &str, machine: &str) -> Result<(), Box<dyn Error>> {
        let address = format!("{disk}/attachment").parse::<Address>()?;
        let mut record = Record::default();
        record.intend(&address, Action::Update, json!(machine), Value::Null, None)?;
        record.complete(Outputs::default().with("attachment", &json!({"machine": machine, "object": {"identity": {"id": "studio", "immutable": "studio"}}, "interface": null}))?);
        let claim = self.store().open(&self.environment, Scope::everything(), &holder()).await?;
        let recorded = claim.update(|state| Ok::<_, StateFailure>(state.records.insert(address, record))).await;
        Ok(claim.release().await.and(recorded.map(drop))?)
    }

    async fn recorded(&self) -> Result<Request<Address>, Box<dyn Error>> {
        let Record { standing, latest, .. } = self.state().await?.record(&self.disk).cloned().ok_or("missing disk request")?;
        Ok(latest.or(standing).ok_or("missing disk request")?)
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
    assert_eq!((recovered.id, matches!(recovered.outcome, Some(Ok(_)))), (pending.id, true));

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
    let Some(Ok(Outputs { values, .. })) = recovered.outcome else { return Err("the recovered disk has no outputs".into()) };
    let ordered = studio.state().await?.record(&snapshot).and_then(|record| record.latest.clone()).ok_or("missing snapshot request")?;
    let object = values.get("object").ok_or("the recovered disk has no identity")?;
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
    assert_eq!((repaired, settled.id, matches!(settled.outcome, Some(Ok(_)))), (vec![(studio.disk.clone(), Ok(()))], resize.id, true), "the disk holds the 37 GiB it was sent");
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
    assert_eq!((&absent.address, absent.pending, matches!(studio.recorded().await?.outcome, Some(Err(_)))), (&studio.disk, None, true));

    studio.peer().writes.clear();
    let (second, disk) = studio.lost_reply().await?;
    assert_ne!(second.id, lost.id, "an absent order goes out again as a request of its own");
    let missing = studio.decide(second.id, Some("fast/elsewhere")).await?;
    assert!(missing.pending.is_some(), "an object its supplier does not show leaves the request open: {missing}");
    studio.peer().volume = Ok(disk.visible(CREATED));
    let named = studio.decide(second.id, Some(&format!("fast/{}", disk.name))).await?;
    let settled = studio.recorded().await?;
    assert_eq!((named.pending, settled.id, matches!(settled.outcome, Some(Ok(_)))), (None, second.id, true));
    assert_eq!(studio.peer().writes.len(), 1, "a decision orders nothing");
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
        studio.attached(disk, from).await?;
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
        assert!(changes.iter().any(|change| change.address == source && change.dependencies.contains(&release)), "{source} starts after {release}");
        assert!(changes.iter().any(|change| change.address == attachment && change.dependencies.contains(&release)), "{attachment} moves after {release}");
    }
    Ok(())
}

#[tokio::test]
async fn a_disk_stated_as_detached_leaves_its_machine_before_that_machine_starts() -> Result<(), Box<dyn Error>> {
    let studio = Studio::new()?;
    studio.attached("disk:data", "machine:web").await?;
    let plan = Box::pin(inspect(&Run::new("plan", Timestamp::now()), studio.project.document(), &Target::Named(studio.environment.clone()), &BTreeSet::new(), &studio.host, false)).await?;
    let changes = plan.changes.ok_or("the plan names no changes")?;
    let attachment = "disk:data/attachment".parse::<Address>()?;
    let left = changes.iter().filter(|change| change.address == attachment).map(|change| change.action).collect::<Vec<_>>();
    assert_eq!(left, [Action::Remove]);
    let release = attachment.child(Segment::Release);
    let machine = "machine:web".parse::<Address>()?;
    assert!(changes.iter().any(|change| change.address == release && change.action.is_change()));
    assert!(changes.iter().any(|change| change.address == attachment && change.dependencies.contains(&release)));
    assert!(changes.iter().any(|change| change.address == machine && change.dependencies.contains(&release)));
    Ok(())
}
