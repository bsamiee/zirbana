use core::error::Error;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{env, io};

use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::incus::{Endpoint, Machine};
use zirbana::reference::Id;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_deployment::record::Allocation;
use zirbana_deployment::retirement::report::{self, Outcome, Retained};
use zirbana_deployment::retirement::{self, Applied, Selection};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_state::records::Revision;
use zirbana_state::{Files, Holder};

use crate::incus::{found, refused, serve, submitted};

// --- [VALUES] --------------------------------------------------------------------------

const INSTANCE: &str = "/1.0/instances/build-03?project=fleet";
const ORIGINAL: Uuid = uuid!("6d1f0c52-93b7-4e08-a5c4-27e81b90d3f6");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Instance {
    Stopped(Uuid),
    Missing,
    Forbidden,
    RouteMissing,
}

struct Incus {
    owner: Uuid,
    instance: Instance,
    receipt: Option<Uuid>,
    polled: Option<Uuid>,
    changes: Vec<(Method, Uri)>,
}

impl Incus {
    fn answer(&mut self, method: Method, uri: Uri) -> Response {
        match (method, self.receipt) {
            (Method::GET, _) if uri == INSTANCE || uri == format!("{INSTANCE}&recursion=1").as_str() => match self.instance {
                Instance::Stopped(immutable) => {
                    let devices = json!({"root": {"type": "disk", "path": "/", "pool": "default"}});
                    found(&json!({
                        "name": "build-03", "location": "none", "status": "Stopped", "status_code": 102, "type": "virtual-machine", "architecture": "x86_64",
                        "config": {"user.owning-request": self.owner, "volatile.uuid": immutable}, "devices": devices, "expanded_devices": devices,
                        "description": "", "ephemeral": false, "profiles": ["default"], "stateful": false
                    }))
                }
                Instance::Missing => refused(StatusCode::NOT_FOUND, "Instance not found"),
                Instance::Forbidden => refused(StatusCode::FORBIDDEN, "Forbidden"),
                Instance::RouteMissing => (StatusCode::NOT_FOUND, json!({"message": "Route not found"}).to_string()).into_response(),
            },
            (Method::GET, Some(id)) if uri == format!("/1.0/operations/{id}?project=fleet").as_str() => {
                self.polled = Some(id);
                refused(StatusCode::NOT_FOUND, "Operation not found")
            }
            (Method::GET, _) => refused(StatusCode::FORBIDDEN, "Forbidden"),
            (Method::DELETE, receipt) if uri == INSTANCE => {
                self.changes.push((Method::DELETE, uri));
                self.instance = Instance::Forbidden;
                submitted(receipt)
            }
            (change, _) => {
                self.changes.push((change, uri));
                refused(StatusCode::FORBIDDEN, "Forbidden")
            }
        }
    }
}

struct Fleet {
    home: TempDir,
    environment: Name,
    document: Document,
    store: ClaimStore,
    incus: Arc<Mutex<Incus>>,
    _server: AbortOnDropHandle<io::Result<()>>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

impl Fleet {
    async fn start(receipt: Option<Uuid>) -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new_in("/tmp")?;
        let socket = home.path().join("incus.sock");
        let retire = |name, project: &str| {
            let capacity = Capacity::Incus(Machine {
                endpoint: Endpoint::Unix(socket.clone()),
                project: project.to_owned(),
                cpus: None,
                memory_bytes: None,
                image: None,
                remote: None,
                pool: None,
                network: None,
                profiles: Vec::new(),
                credential: None,
            });
            Ok::<_, Box<dyn Error>>(Retirement { machine: Id::parse_name(name)?, capacity, provider_id: "build-03".to_owned(), storage: StorageDisposition::Delete })
        };
        let worker = retire("worker", "fleet")?;
        let spare = retire("spare", "reserve")?;
        let environment = Name::try_new("production")?;
        let backend = Name::try_new("tools")?;
        let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Directory(Directory::Store))), &backend, None);
        let started = Timestamp::now();
        let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana 1.0.0".into(), command: "create".to_owned(), started };
        let claim = store.open(&environment, &holder).await?;
        let owner = claim
            .update(|state| {
                let mut record = |Retirement { machine, capacity, provider_id, .. }: &Retirement, immutable: Uuid| {
                    let created = OperationId { revision: Revision::new(started), target: OperationTarget::Machine(machine.clone()), action: OperationAction::Create };
                    let request = state.journal_mut().intend(&created, started, Some(machine.clone()))?;
                    state.journal_mut().complete(&created, NativeReceipt::Machine { identity: immutable.to_string() }, started)?;
                    let allocation = Allocation {
                        request: request.to_string(),
                        launch: None,
                        dispatch: None,
                        id: Some(provider_id.clone()),
                        immutable_id: Some(immutable.to_string()),
                        scope: Some(serde_json::to_value(capacity.provider_scope())?),
                        operation: Some(created),
                        submission: None,
                    };
                    state.contents.servers.insert(machine.name().clone(), allocation);
                    state.contents.hosts.insert(machine.name().clone(), format!("host key of {machine}"));
                    Ok::<_, Box<dyn Error>>(request)
                };
                record(&spare, uuid!("91c3e6da-08f5-4b72-8a1d-5b0e47f2c96a"))?;
                record(&worker, ORIGINAL)
            })
            .await?;
        claim.release().await?;
        let named = Environment { retire_machines: vec![worker, spare], ..Environment::new(Id::try_from(environment.clone())?) };
        let document = Document { environments: vec![named], ..Document::new(backend) };
        let incus = Arc::new(Mutex::new(Incus { owner, instance: Instance::Stopped(ORIGINAL), receipt, polled: None, changes: Vec::new() }));
        let peer = Arc::clone(&incus);
        let server = serve(&socket, move |method, uri, _| peer.lock().unwrap_or_else(PoisonError::into_inner).answer(method, uri))?;
        Ok(Self { home, environment, document, store, incus, _server: server })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock().unwrap_or_else(PoisonError::into_inner) }

    fn checkout(&self, folder: &str) -> io::Result<Host> {
        let root = self.home.path().join(folder);
        fs_err::create_dir(&root)?;
        let engine = Engine::read(env::current_exe()?)?;
        Ok(Host { root, home: self.home.path().to_owned(), path: OsString::new(), engine, auth_config: None, doppler_token: None, started: Timestamp::now() })
    }

    async fn plan(&self, host: &Host) -> Result<retirement::Retirement, DeploymentError> {
        retirement::plan(&Run::new("retire", host.started), &self.document, &self.environment, host, Selection::Obsolete { data: BTreeSet::new() }).await
    }

    async fn apply(&self, plan: &retirement::Retirement, host: &Host) -> Result<Applied, DeploymentError> { Box::pin(plan.apply(&Run::new("retire", host.started), &self.document, host)).await }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store.read(&self.environment).await?) }
}

#[track_caller]
fn assert_report(outcomes: &[Outcome], completed: Option<&OperationId>, unavailable: &[&str]) {
    let (blocked, settled): (BTreeSet<&str>, Vec<_>) = outcomes
        .iter()
        .filter(|outcome| !matches!(outcome, Outcome::Retained { machine, resource: Retained::Machine } if unavailable.contains(&machine.as_ref())))
        .partition_map(|outcome| match outcome {
            Outcome::Unavailable { location: report::Location::Machine(machine), .. } => Either::Left(machine.as_ref()),
            Outcome::Removed(id) | Outcome::Recovered(id) => Either::Right(Some(id)),
            _ => Either::Right(None),
        });
    assert_eq!((settled, blocked), (completed.map(Some).into_iter().collect(), unavailable.iter().copied().collect()), "{outcomes:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::gateway_after_lost_reply(None, Instance::RouteMissing)]
#[case::namesake_after_lost_reply(None, Instance::Stopped(uuid!("2b84e7a9-160d-4c3f-9e52-f07ca6d1485b")))]
#[case::expired_operation_with_unreadable_target(Some(uuid!("5ccce042-e8d3-4432-9dca-9c9ce03f0ff4")), Instance::Forbidden)]
#[tokio::test]
async fn only_confirmed_instance_absence_completes_the_original_delete(#[case] receipt: Option<Uuid>, #[case] unknown: Instance) -> Result<(), Box<dyn Error>> {
    let fleet = Fleet::start(receipt).await?;
    let worker = Id::parse_name("worker")?;
    let mut owned = fleet.state().await?.contents;
    let first = fleet.checkout("first")?;
    assert_report(&fleet.apply(&fleet.plan(&first).await?, &first).await?.outcomes, None, &["worker", "spare"]);
    assert_eq!(fleet.peer().polled, receipt, "the issued operation expired while the instance was unreadable");
    let pending = fleet.state().await?;
    let (id, request) = pending.journal().unsettled_for(&OperationTarget::Machine(worker.clone()), OperationAction::Retire).ok_or("missing pending retirement")?;

    let second = fleet.checkout("second")?;
    fleet.peer().instance = unknown;
    let unresolved = fleet.plan(&second).await?;
    assert_report(&fleet.apply(&unresolved, &second).await?.outcomes, None, &["worker", "spare"]);
    assert_report(unresolved.outcomes(), None, &["worker", "spare"]);

    fleet.peer().instance = Instance::Missing;
    let reviewed = fleet.plan(&second).await?;
    fleet.peer().instance = unknown;
    assert_report(&fleet.apply(&reviewed, &second).await?.outcomes, None, &["worker", "spare"]);
    assert_eq!(fleet.state().await?.basis()?, pending.basis()?, "{unknown:?} preserves the pending request and ownership");

    fleet.peer().instance = Instance::Missing;
    assert_report(&fleet.apply(&reviewed, &second).await?.outcomes, Some(id), &["spare"]);
    let after = fleet.state().await?;
    let removal = after.journal().require(id)?;
    assert_eq!(
        (removal.request(), removal.machine(), removal.outcome(), removal.receipts().split_last()),
        (request.request(), Some(&worker), Some(&OperationOutcome::Applied), Some((&NativeReceipt::Removed, request.receipts()))),
        "the original request gains its removal"
    );
    owned.servers.remove(worker.name());
    owned.hosts.remove(worker.name());
    assert_eq!(serde_json::to_value(&after.contents)?, serde_json::to_value(&owned)?, "only the worker loses its server and host key");
    assert_report(fleet.plan(&second).await?.outcomes(), None, &["spare"]);
    assert_eq!(fleet.peer().changes, [(Method::DELETE, Uri::from_static(INSTANCE))], "one delete reaches the selected project");
    Ok(())
}
