use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{error::Report, io, sync::Arc};

use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Router, body::Body};
use futures::stream;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nebts;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::backups::Backups;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Adoption, Id, Origin, Segment};
use zirbana::{Document, DocumentError, Project, decoding::read, environment::Environment, errors::Subject, literal, machine::Retirement};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf};
use zirbana_certificates::Domain;
use zirbana_certificates::acme::OrderRequest;
use zirbana_compute::machines::{DiskRetention, Machine};
use zirbana_deployment::inspection::repair;
use zirbana_deployment::plan::{Intended, Proposal};
use zirbana_deployment::retirement::report::{Effect, Reason, Settlement, Target};
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::certificates::{CertificateRequest, Issuer, OrderProgress, OrderStage};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::{self, Supplied};
use zirbana_deployment::{DeploymentError, SuggestedCall, host::Run};
use zirbana_provisioning::{graph::Action, outputs::Outputs, record::Record};

use crate::environments::Checkout;
use crate::plan::certified;

// --- [VALUES] --------------------------------------------------------------------------

const OBJECTS: [&str; 4] = ["disk:data", "disk:ledger", "disk:restored", "snapshot:daily"];

const VOLUMES: &str = "/1.0/storage-pools/fast/volumes/custom?project=studio";

const OPERATION: &str = "6916c8a6-9b7d-4abd-90b3-aedfec7ec7da";

const ELSEWHERE: Uuid = uuid!("9ef941d1-8d13-4a98-94b7-4e58ea3c86bb");

const ORIGINAL: Uuid = uuid!("6d1f0c52-93b7-4e08-a5c4-27e81b90d3f6");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Answer {
    Failed,
    Forbidden,
    NoRoute,
    Replaced,
}

impl Answer {
    fn response(self) -> Option<Response> {
        match self {
            Self::Failed => Some(json!({"metadata": {"id": OPERATION, "status_code": 400, "err": "No space left on device"}}).to_string().into_response()),
            Self::Forbidden => Some(StatusCode::FORBIDDEN.into_response()),
            Self::NoRoute => Some((StatusCode::NOT_FOUND, "{}").into_response()),
            Self::Replaced => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Ledger {
    owner: Option<Uuid>,
    origin: &'static str,
}

#[derive(Debug, Default)]
struct Incus {
    answers: BTreeMap<String, Answer>,
    loss: Option<(bool, Answer)>,
    is_full: bool,
    removed: Vec<String>,
    stopped: Vec<String>,
    cancels: Option<CancellationToken>,
}

impl Incus {
    fn said(&mut self, method: &Method, uri: &Uri, body: &[u8]) -> Option<Response> {
        let path = uri.path().trim_start_matches("/1.0/");
        let answer = self.answers.get(path).copied();
        let stated = String::from_utf8_lossy(body);
        let is_growing = match path.split_once('/') {
            Some(("instances", _)) => stated.contains("limits.cpu"),
            _ => !stated.contains("20GiB"),
        };
        let is_expired = self.loss.is_some() && (path.starts_with("operations/") || answer.is_none() && self.removed.iter().any(|removed| removed == path));
        match (method, answer) {
            _ if uri.query().is_none_or(|query| query.split('&').all(|pair| pair != "project=studio")) => Answer::Forbidden.response(),
            (&Method::GET, Some(answer)) => answer.response(),
            (&Method::GET, None) if is_expired => Some((StatusCode::NOT_FOUND, json!({"type": "error", "error_code": 404, "error": "Not Found"}).to_string()).into_response()),
            (&Method::PUT, _) if path.ends_with("/state") && stated.contains("stop") => {
                self.stopped.push(path.to_owned());
                None
            }
            (&Method::PUT, _) if self.is_full && is_growing =>
                Some((StatusCode::BAD_REQUEST, json!({"type": "error", "error_code": 400, "error": "No space left on device"}).to_string()).into_response()),
            (&Method::DELETE, _) => {
                self.removed.push(path.to_owned());
                self.cancels.take().into_iter().for_each(|run| run.cancel());
                let (has_receipt, then) = self.loss?;
                self.answers.insert(path.to_owned(), then);
                let accepted = json!({"metadata": {"id": ORIGINAL, "status_code": 103, "err": ""}}).to_string();
                if has_receipt {
                    Some((StatusCode::ACCEPTED, accepted).into_response())
                } else {
                    Some(Body::from_stream(stream::iter([Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))])).into_response())
                }
            }
            _ => None,
        }
    }

    fn shown(&self, uri: &Uri, answer: Response<Bytes>) -> Response {
        let is_replaced = matches!(self.answers.get(uri.path().trim_start_matches("/1.0/")), Some(Answer::Replaced));
        answer
            .map(|body| if is_replaced { String::from_utf8_lossy(&body).replace("2026-12-24", "2026-12-25").replace(&ORIGINAL.to_string(), &ELSEWHERE.to_string()).into() } else { body })
            .map(Body::from)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

struct Account {
    checkout: Checkout,
    incus: Arc<Mutex<Incus>>,
    shelf: Arc<Shelf>,
    _server: AbortOnDropHandle<io::Result<()>>,
}

impl Account {
    async fn open(ledger: Ledger) -> Outcome<Self> {
        let checkout = Checkout::of(Document::new(literal!(Name, "tools")))?;
        let shelf = Arc::new(Shelf::incus(|objects| {
            objects.stock("resources", "resources", &json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}}));
            objects.stock("state", "projects/studio/state", &json!({"resources": {}}));
            objects.stock("instances", "instances/build-03", &json!({"name": "build-03", "config": {"user.owning-request": ELSEWHERE, "volatile.uuid": ORIGINAL}}));
            objects.stock("instances", "instances/build-05", &json!({"name": "build-05", "status_code": 102, "config": {"user.owning-request": ELSEWHERE, "volatile.uuid": ELSEWHERE}}));
            let boot = json!({"type": "disk", "pool": "fast", "path": "/"});
            let attached = json!({"type": "disk", "pool": "fast", "source": "ledger"});
            objects.stock(
                "instances",
                "instances/build-04",
                &json!({"name": "build-04", "config": {"user.owning-request": ELSEWHERE, "volatile.uuid": ORIGINAL}, "expanded_devices": {"root": boot, "data": attached}}),
            );
        }));
        shelf.reset().await?;
        let mark = ledger.owner.map_or(Value::Null, |owner| json!({"user.owning-request": owner}));
        let volume = json!({"name": "ledger", "content_type": "block", "config": joined(&json!({"size": "20GiB"}), &mark)});
        assert_eq!(shelf.answer(Request::post(VOLUMES).body(volume.to_string().into())?).await.status(), StatusCode::ACCEPTED, "the ledger exists before the project does");
        let incus = Arc::<Mutex<Incus>>::default();
        let (peer, supplier) = (Arc::clone(&incus), Arc::clone(&shelf));
        let router = Router::new().fallback(async move |method: Method, uri: Uri, body: Bytes| {
            let said = peer.lock().said(&method, &uri, &body);
            let mut request = Request::new(body);
            (*request.method_mut(), *request.uri_mut()) = (method, uri.clone());
            match said {
                Some(said) => said,
                None => {
                    let answer = supplier.answer(request).await;
                    peer.lock().shown(&uri, answer)
                }
            }
        });
        let served = axum::serve(UnixListener::bind(checkout.host.home.join("incus.sock"))?, router).into_future();
        Ok(Self { checkout, incus, shelf, _server: AbortOnDropHandle::new(tokio::spawn(served)) })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock() }

    fn document(&self, stated: &[&str], protected: &str, ledger: Ledger) -> Result<Document, DocumentError> {
        let placed = json!({"on": "machine:web", "detached": true});
        let row = |address: &&str| {
            let own = match *address {
                "snapshot:daily" => json!({"source": "disk:data"}),
                "disk:ledger" => joined(&placed, &json!({(ledger.origin): "fast/ledger"})),
                "disk:restored" if stated.contains(&"snapshot:daily") => joined(&placed, &json!({"size": "20GiB", "snapshot": "snapshot:daily"})),
                _ => joined(&placed, &json!({"size": "20GiB"})),
            };
            joined(&own, &json!({"id": address, "protect": *address == protected}))
        };
        let [snapshots, disks] = [true, false].map(|is_snapshot| stated.iter().filter(|address| address.starts_with("snapshot:") == is_snapshot).map(row).collect::<Value>());
        let web = json!({
            "id": "machine:web",
            "capacity": {"incus.machine": {"endpoint": {"unix": self.checkout.host.home.join("incus.sock")}, "project": "studio", "pool": "fast", "launch": {"image": "debian/13"}}},
            "connection": {"identity": {"sshAgent": {"socket": self.checkout.host.home.join("agent.sock")}}},
        });
        let production = json!({"id": "environment:production", "machines": [web], "disks": disks, "snapshots": snapshots});
        Project::from_json(json!({"schema": env!("CARGO_PKG_VERSION"), "backend": "tools", "environments": [production]}).to_string().as_bytes()).map(Project::into_document)
    }

    fn capacity(&self, project: &str) -> Value { json!({"incus.machine": {"endpoint": {"unix": self.checkout.host.home.join("incus.sock")}, "project": project}}) }

    fn retirement(&self, machine: &str, project: &str, server: &str) -> Outcome<Retirement> {
        Ok(read(json!({"machine": format!("machine:{machine}"), "capacity": self.capacity(project), "providerId": server, "storage": "delete"}).to_string().as_bytes())?)
    }

    async fn retiring(&self, machine: &str, project: &str, server: &str) -> Outcome<Retirement> {
        let retired = self.retirement(machine, project, server)?;
        let object = ObjectReference::new::<Machine>(Identity { id: server.to_owned(), immutable: ORIGINAL.to_string() }, Some(ELSEWHERE));
        let made = Outputs::new(work::Outputs::Machine(Supplied { object, origin: Origin::Create, details: () }));
        let order = MachineOrder { capacity: retired.capacity.clone(), origin: Origin::Create, login: None, boot: None };
        let recording = self.checkout.update(|state| {
            let address = Address::from(&retired.machine);
            let record = state.records.entry(address.clone()).or_default();
            record.intend(&address, Action::Create, order.into(), None, None)?;
            record.complete(made);
            state.hosts.insert(retired.machine.clone(), format!("host key of {}", retired.machine));
            Ok::<_, DeploymentError>(())
        });
        recording.await??;
        Ok(retired)
    }

    async fn attempt(&self, document: &Document) -> Outcome<Vec<DeploymentError>> {
        let Checkout { environment, host, .. } = &self.checkout;
        let run = Run::new("plan", Timestamp::now());
        let intended = Intended::read(&run, document, environment, host).await?;
        let proposal = Proposal::prepare(&run, &intended, &BTreeSet::new(), host).await?;
        let failures = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await?.outcome.into_errors().collect();
        let whole = BTreeSet::from(["release".parse::<Address>()?]);
        self.checkout.update(|state| state.commit_release(&whole).map(drop)).await??;
        Ok(failures)
    }

    async fn apply(&self, document: &Document, refused: Option<&str>) -> Outcome<String> {
        let failures = self.attempt(document).await?;
        let expected = refused.into_iter().chain(["machine:web"]).map(str::parse::<Address>).collect::<Result<BTreeSet<_>, _>>()?;
        let failed = failures.iter().map(|failure| match failure {
            DeploymentError::At { subject: Subject::Declared(address), .. } => Some(address),
            DeploymentError::Change(error) => Some(&error.address),
            _ => None,
        });
        assert_eq!(failed.collect::<Option<BTreeSet<_>>>(), Some(expected.iter().collect()), "{failures:#?}");
        Ok(failures.iter().map(Report::new).join("\n"))
    }

    async fn left_at(&self, address: &str) -> Outcome<Address> {
        let owner = address.parse::<Address>()?;
        let failed = self.checkout.state().await?.record(&owner).and_then(|record| Some(record.abandoned.first()?.id));
        Ok(owner.child(Segment::Order(failed.ok_or_else(|| format!("no failed order of {address} is recorded"))?)))
    }

    fn adopting(&self, server: &str) -> Outcome<Document> {
        let mut capacity = self.capacity("studio");
        capacity.pointer_mut("/incus.machine").and_then(Value::as_object_mut).ok_or("the capacity names no server")?.extend([("cpus".to_owned(), json!(4))]);
        let connection = json!({"identity": {"sshAgent": {"socket": self.checkout.host.home.join("agent.sock")}}});
        let worker = json!({"id": "machine:worker", "capacity": capacity, "adopt": server, "mark": ELSEWHERE, "connection": connection});
        let worker = read::<zirbana::machine::Machine>(worker.to_string().as_bytes())?;
        let mut document = self.document(&[], "", Ledger { owner: None, origin: "existing" })?;
        document.environments.iter_mut().for_each(|environment| environment.machines.push(worker.clone()));
        Ok(document)
    }

    async fn leave(&self, failed: &Address, owner: &Address, action: Action) -> Outcome<String> {
        let leaving = self.checkout.update(|state| {
            let mut request = state.records.remove(failed).and_then(|record| record.current).ok_or("no request for the replacement")?;
            let left = owner.child(Segment::Order(request.id)).to_string();
            let failure = "the replacement failed at its supplier".to_owned();
            (request.action, request.outcome) = (action, Some(zirbana_provisioning::record::Outcome { at: request.at, result: Err(failure) }));
            state.records.entry(owner.clone()).or_default().abandoned.push(request);
            Ok::<_, &'static str>(left)
        });
        Ok(leaving.await??)
    }

    async fn release(&self, document: &Document, data: BTreeSet<Address>, target: &Address) -> Outcome<(Option<String>, Option<Settlement>)> {
        let (Checkout { environment, host, .. }, run, target) = (&self.checkout, Run::new("destroy", Timestamp::now()), Target::Resource(target.clone()));
        let planned = Box::pin(plan(&run, document, environment, host, Selection::Obsolete { data })).await?;
        let told = planned.actions.iter().find(|(object, _)| *object == target).and_then(|(_, effect)| effect.to_string().split_whitespace().next().map(str::to_owned));
        let applied = Box::pin(planned.apply(&run, document, host)).await?;
        Ok((told, applied.outcomes.into_iter().find(|outcome| outcome.target == target).map(|outcome| outcome.settlement)))
    }

    async fn destroy(&self, document: &Document, data: &BTreeSet<String>, answers: [&BTreeMap<String, Answer>; 2]) -> Outcome<Option<BTreeSet<String>>> {
        let data = data.iter().map(|address| address.parse()).collect::<Result<_, _>>()?;
        let (Checkout { environment, host, .. }, [reviewed, applied], run) = (&self.checkout, answers, Run::new("destroy", Timestamp::now()));
        self.peer().answers.clone_from(reviewed);
        let planned = Box::pin(plan(&run, document, environment, host, Selection::Obsolete { data })).await;
        self.peer().answers.clone_from(applied);
        let settled = match planned {
            Ok(planned) => Box::pin(planned.apply(&run, document, host)).await,
            Err(error) => Err(error),
        };
        self.peer().answers.clear();
        match settled {
            Err(DeploymentError::Destination { .. }) => Ok(None),
            settled => {
                let left = settled?.outcomes.into_iter().filter(|outcome| matches!(outcome.settlement, Settlement::Removed | Settlement::Absent));
                Ok(Some(left.map(|outcome| outcome.target.to_string()).collect()))
            }
        }
    }
}

pub(super) fn joined(left: &Value, right: &Value) -> Value { [left, right].into_iter().filter_map(Value::as_object).flatten().map(|(field, held)| (field.clone(), held.clone())).collect() }

fn native(state: &Snapshot, address: &str) -> Outcome<String> {
    let id = &state.object(&address.parse()?).ok_or_else(|| format!("{address} is not recorded"))?.identity.id;
    Ok(match id.split('/').collect::<Vec<_>>().as_slice() {
        [pool, volume] => format!("storage-pools/{pool}/volumes/custom/{volume}"),
        [pool, volume, snapshot] => format!("storage-pools/{pool}/volumes/custom/{volume}/snapshots/{snapshot}"),
        _ => format!("instances/{id}"),
    })
}

fn emptied(retire_machines: Vec<Retirement>) -> Outcome<Document> {
    let production = Environment { id: Id::parse_name("production")?, retire_machines, .. };
    Ok(Document { environments: vec![production], ..Document::new(literal!(Name, "tools")) })
}

fn archiving(document: Document) -> Outcome<(Document, Settlement)> {
    let store = json!({"s3Compatible": {"bucket": "archives", "endpoint": "http://127.0.0.1:1", "region": "main"}});
    let backup = read::<Backups>(json!({"store": store}).to_string().as_bytes())?;
    let archived = Reason::Archived { store: backup.store.to_string().into(), prefix: "tools/production/".into() };
    let environments = document.environments.into_iter().map(|environment| Environment { backup: Some(backup.clone()), ..environment }).collect();
    Ok((Document { environments, ..document }, Settlement::Kept(archived)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_its_workloads(Selection::Workloads, true, true)]
#[case::after_its_last_machine(Selection::Obsolete { data: BTreeSet::new() }, false, true)]
#[case::while_a_machine_stands(Selection::Obsolete { data: BTreeSet::new() }, true, false)]
#[tokio::test]
async fn a_removal_names_the_archives_of_an_environment_that_leaves(#[case] selection: Selection, #[case] has_machine: bool, #[case] is_told: bool) -> Outcome {
    let ledger = Ledger { owner: None, origin: "existing" };
    let account = Account::open(ledger).await?;
    let (document, archived) = archiving(if has_machine { account.document(&[], "", ledger)? } else { emptied(Vec::new())? })?;
    let Checkout { environment, host, .. } = &account.checkout;
    let planned = Box::pin(plan(&Run::new("destroy", Timestamp::now()), &document, environment, host, selection)).await?;
    let store = Target::Resource(Address::from(Segment::Backup));
    let told = planned.outcomes.into_iter().filter(|outcome| outcome.target == store).map(|outcome| outcome.settlement).collect::<Vec<_>>();
    assert_eq!(told, is_told.then_some(archived).into_iter().collect::<Vec<_>>());
    Ok(())
}

#[tokio::test]
async fn a_backup_store_that_is_down_holds_up_no_removal() -> Outcome {
    let account = Account::open(Ledger { owner: None, origin: "existing" }).await?;
    let (document, archived) = archiving(emptied(Vec::new())?)?;
    let (Checkout { environment, host, .. }, run) = (&account.checkout, Run::new("destroy", Timestamp::now()));
    let planned = Box::pin(plan(&run, &document, environment, host, Selection::Workloads)).await?;
    let applied = Box::pin(planned.apply(&run, &document, host)).await?;
    let is_partial = applied.is_partial();
    assert_eq!((is_partial, applied.outcomes.into_iter().map(|outcome| outcome.settlement).collect::<Vec<_>>()), (false, vec![archived]));
    Ok(())
}

#[rstest]
#[case::that_answer(true, false)]
#[case::whose_renewal_is_ordered(true, true)]
#[case::whose_first_order_is_unfinished(false, true)]
#[tokio::test]
async fn an_environment_that_leaves_takes_its_certificates_along(#[case] is_issued: bool, #[case] is_ordered: bool) -> Outcome {
    let (account, document) = (Account::open(Ledger { owner: None, origin: "existing" }).await?, emptied(Vec::new())?);
    let (certificate, mut record) = ("route:example.com/certificate".parse::<Address>()?, if is_issued { certified("example.com")? } else { Record::default() });
    if is_ordered {
        let work = CertificateRequest { issuer: Issuer::Public { directory: "https://ca.example/directory".to_owned(), profile: None } };
        let order = OrderRequest { names: nebts!["example.com".parse::<Domain>()?], .. };
        record.intend(&certificate, Action::Update, work.into(), Some(OrderProgress::from(OrderStage::Ordering(order.into())).into()), None)?;
    }
    let (trial, run) = (&account.checkout, Run::new("destroy", Timestamp::now()));
    trial.update(|state| state.records.insert(certificate.clone(), record)).await?;
    let planned = Box::pin(plan(&run, &document, &trial.environment, &trial.host, Selection::Workloads)).await?;
    assert_eq!(planned.actions.iter().map(|(target, _)| target).collect::<Vec<_>>(), [&Target::Resource(certificate.clone())]);
    let applied = Box::pin(planned.apply(&run, &document, &trial.host)).await?;
    let is_recorded = trial.state().await?.record(&certificate).is_some_and(|record| record.current.is_some() || record.open().is_some());
    assert_eq!((applied.is_partial(), is_recorded), (false, false));
    Ok(())
}

#[tokio::test]
async fn a_retired_server_takes_its_boot_disk_along_and_leaves_every_other() -> Outcome {
    let account = Account::open(Ledger { owner: None, origin: "existing" }).await?;
    let document = emptied(vec![account.retiring("worker", "studio", "build-04").await?])?;
    let Checkout { environment, host, .. } = &account.checkout;
    let planned = Box::pin(plan(&Run::new("destroy", Timestamp::now()), &document, environment, host, Selection::Obsolete { data: BTreeSet::new() })).await?;
    let machine = Target::Resource("machine:worker".parse()?);
    let allocation = planned.actions.iter().find_map(|(target, effect)| match effect {
        Effect::Machine(impact) if *target == machine => impact.allocation.as_ref(),
        _ => None,
    });
    let disks = &allocation.ok_or("the plan omitted the retired server")?.disks;
    let ledger = disks.iter().find(|disk| disk.id.as_deref() == Some("fast/ledger")).ok_or("the attached disk is absent")?;
    assert_eq!(ledger.retention, DiskRetention::Retain);
    assert!(disks.iter().any(|disk| disk.boot && disk.retention == DiskRetention::Delete));
    let plain = BTreeMap::new();
    let removed = account.destroy(&document, &BTreeSet::new(), [&plain, &plain]).await?;
    assert_eq!((removed, account.peer().removed.as_slice()), (Some(BTreeSet::from(["machine:worker".to_owned()])), ["instances/build-04".to_owned()].as_slice()));
    Ok(())
}

#[tokio::test]
async fn a_jump_host_stays_until_the_silent_machine_behind_it_is_forgotten() -> Outcome {
    let ledger = Ledger { owner: None, origin: "existing" };
    let account = Account::open(ledger).await?;
    let document = emptied(vec![account.retiring("web", "studio", "build-04").await?])?;
    let app = json!({"id": "machine:app", "capacity": {"ssh": {"host": "127.0.0.1", "port": 1}}, "connection": {"jump": "machine:web"}});
    let app = read::<zirbana::machine::Machine>(app.to_string().as_bytes())?;
    let mut declared = account.document(&[], "", ledger)?.environments.pop().ok_or("no environment")?;
    declared.machines.push(app.clone());
    let recording = account.checkout.update(|state| {
        state.declared = Some(Box::new(declared));
        state.hosts.insert(app.id, "host key of machine:app".to_owned());
    });
    recording.await?;

    let plain = BTreeMap::new();
    let unnamed = account.destroy(&document, &BTreeSet::new(), [&plain, &plain]).await?;
    let hosts = account.checkout.state().await?.hosts.len();
    assert_eq!((unnamed, account.peer().removed.len(), hosts), (Some(BTreeSet::new()), 0, 2), "nothing else leads to the machine that did not answer");
    let forgotten = account.destroy(&document, &BTreeSet::from(["machine:app".to_owned()]), [&plain, &plain]).await?;
    assert_eq!((forgotten, account.peer().removed.as_slice()), (Some(BTreeSet::from(["machine:web".to_owned()])), ["instances/build-04".to_owned()].as_slice()));
    Ok(())
}

#[rstest]
#[case::protected(Ledger { owner: None, origin: "adopt" }, "disk:restored", &[("disk:restored", ""), ("disk:ledger", "disk:ledger")])]
#[case::needed_by_what_stays(
    Ledger { owner: None, origin: "adopt" },
    "",
    &[("disk:data", ""), ("snapshot:daily", ""), ("disk:restored", "disk:restored"), ("disk:data snapshot:daily", "disk:data snapshot:daily")]
)]
#[case::read_alone(Ledger { owner: None, origin: "existing" }, "", &[("disk:ledger", ""), ("disk:restored", "disk:restored")])]
#[case::of_another_owner(Ledger { owner: Some(ELSEWHERE), origin: "adopt" }, "", &[("disk:ledger", ""), ("disk:restored", "disk:restored")])]
#[tokio::test]
async fn a_removal_deletes_what_was_named_and_nothing_else(#[case] ledger: Ledger, #[case] protected: &str, #[case] steps: &[(&str, &str)]) -> Outcome {
    let (account, plain) = (Account::open(ledger).await?, BTreeMap::new());
    let refused = ledger.owner.map(|_| "disk:ledger");
    account.apply(&account.document(&OBJECTS, protected, ledger)?, refused).await?;
    let (document, owned) = (emptied(Vec::new())?, account.checkout.state().await?);
    let mut kept = OBJECTS.into_iter().filter(|address| Some(*address) != refused).map(|address| (address.to_owned(), address == protected)).collect::<BTreeMap<_, _>>();
    let mut removed = Vec::new();
    for (named, gone) in steps {
        let [named, gone] = [named, gone].map(|addresses| addresses.split_whitespace().map(str::to_owned).collect::<BTreeSet<_>>());
        let reported = account.destroy(&document, &named, [&plain, &plain]).await?.unwrap_or_default();
        removed.extend(gone.iter().map(|address| native(&owned, address)).collect::<Outcome<Vec<_>>>()?);
        kept.retain(|address, _| !gone.contains(address));
        let held = account.checkout.state().await?.records.into_iter().filter_map(|(address, record)| Some((address.to_string(), record.current?.protected)));
        let sent = account.peer().removed.iter().cloned().sorted().collect::<Vec<_>>();
        assert_eq!((reported, sent, held.collect()), (gone, removed.iter().cloned().sorted().collect(), kept.clone()), "after {named:?} was named");
    }
    Ok(())
}

#[tokio::test]
async fn a_removal_deletes_the_disk_that_a_failed_order_left() -> Outcome {
    let (ledger, plain, address) = (Ledger { owner: None, origin: "existing" }, BTreeMap::new(), "disk:restored");
    let account = Account::open(ledger).await?;
    account.peer().answers = BTreeMap::from([(format!("operations/{OPERATION}"), Answer::Failed)]);
    account.apply(&account.document(&[address], "", ledger)?, Some(address)).await?;
    let (named, order) = (BTreeSet::from([address.to_owned()]), account.left_at(address).await?);
    let gone = account.destroy(&emptied(Vec::new())?, &named, [&plain, &plain]).await?;
    let is_recorded = account.checkout.state().await?.record(&address.parse()?).is_some();
    assert_eq!((gone, account.peer().removed.len(), is_recorded), (Some(BTreeSet::from([order.to_string()])), 1, false));
    let again = account.destroy(&emptied(Vec::new())?, &named, [&plain, &plain]).await?;
    assert_eq!((again, account.peer().removed.len()), (Some(BTreeSet::from([order.to_string()])), 1), "the same removal finds nothing left to do");
    Ok(())
}

#[rstest]
#[case::by_what_the_error_suggests(false)]
#[case::by_both_of_its_names(true)]
#[tokio::test]
async fn a_first_order_that_failed_leaves_once_and_makes_room_for_the_next(#[case] by_address: bool, #[values(true, false)] is_declared: bool) -> Outcome {
    let (ledger, plain, address) = (Ledger { owner: None, origin: "existing" }, BTreeMap::new(), "disk:restored");
    let account = Account::open(ledger).await?;
    let document = account.document(&[address], "", ledger)?;
    account.peer().answers = BTreeMap::from([(format!("operations/{OPERATION}"), Answer::Failed)]);
    account.apply(&document, Some(address)).await?;
    account.peer().answers.clear();

    let production = "environment:production".parse::<Address>()?;
    let suggested = account.attempt(&document).await?.into_iter().find_map(|failure| match failure.at(production.clone()).advice()? {
        SuggestedCall::Destroy(removal) => Some(removal.delete),
        _ => None,
    });
    let suggested = suggested.ok_or("no failure suggests a removal")?.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
    let (left, reported) = (if is_declared { document.clone() } else { emptied(Vec::new())? }, suggested.clone());
    let unnamed = account.destroy(&left, &BTreeSet::new(), [&plain, &plain]).await?;
    assert_eq!((unnamed, account.peer().removed.len()), (Some(BTreeSet::new()), 0), "a failed order stays until somebody names it");
    let named = suggested.into_iter().chain(by_address.then(|| address.to_owned())).collect();
    let gone = account.destroy(&left, &named, [&plain, &plain]).await?;
    let is_recorded = account.checkout.state().await?.record(&address.parse()?).is_some_and(|record| record.current.is_some());
    assert_eq!((gone, account.peer().removed.len(), is_recorded), (Some(reported), 1, false), "after {named:?} was named");
    account.apply(&document, None).await?;
    Ok(())
}

#[tokio::test]
async fn a_disk_whose_adoption_failed_stays_until_it_is_named_and_is_then_free_for_another() -> Outcome {
    let (ledger, plain, address) = (Ledger { owner: None, origin: "adopt" }, BTreeMap::new(), "disk:ledger");
    let (account, size) = (Account::open(ledger).await?, "30GiB".parse::<Size>()?);
    let mut growing = account.document(&[address], "", ledger)?;
    growing.environments.iter_mut().flat_map(|environment| &mut environment.disks).for_each(|disk| disk.size = Some(size));
    account.peer().is_full = true;
    account.apply(&growing, Some(address)).await?;

    let (dropped, Checkout { environment, host, .. }) = (emptied(Vec::new())?, &account.checkout);
    let planned = Box::pin(plan(&Run::new("destroy", Timestamp::now()), &dropped, environment, host, Selection::Obsolete { data: BTreeSet::new() })).await?;
    let (owner, order) = (address.parse::<Address>()?, account.left_at(address).await?);
    let disk = Target::Resource(order.clone());
    let told = planned.outcomes.iter().find(|outcome| outcome.target == disk).map(|outcome| &outcome.settlement);
    assert!(matches!(told, Some(Settlement::Kept(_))), "{told:?}");
    let unnamed = account.destroy(&dropped, &BTreeSet::new(), [&plain, &plain]).await?;
    assert_eq!((unnamed, account.peer().removed.len()), (Some(BTreeSet::new()), 0));
    let released = account.release(&dropped, BTreeSet::from([owner.clone(), order.clone()]), &order).await?;
    assert_eq!((released, account.peer().removed.len()), ((Some("release".to_owned()), Some(Settlement::Released)), 0));
    assert_eq!(account.checkout.state().await?.record(&owner), None, "the environment lets go of it");
    account.apply(&account.document(&[address], "", ledger)?, None).await?;
    Ok(())
}

#[tokio::test]
async fn a_server_whose_adoption_failed_runs_on_once_it_is_retired() -> Outcome {
    let (account, address) = (Account::open(Ledger { owner: None, origin: "existing" }).await?, "machine:worker");
    account.peer().is_full = true;
    account.apply(&account.adopting("build-05")?, Some(address)).await?;
    account.peer().stopped.clear();

    let document = emptied(vec![account.retirement("worker", "studio", "build-05")?])?;
    let released = account.release(&document, BTreeSet::new(), &address.parse()?).await?;
    let stopped = account.peer().stopped.len();
    assert_eq!((released, stopped, account.peer().removed.len()), ((Some("release".to_owned()), Some(Settlement::Released)), 0, 0));
    Ok(())
}

#[tokio::test]
async fn a_server_whose_adoption_failed_is_planned_and_reported_as_one_the_environment_lacks() -> Outcome {
    let account = Account::open(Ledger { owner: None, origin: "existing" }).await?;
    let (adopting, worker) = (account.adopting("build-05")?, "machine:worker".parse::<Address>()?);
    account.peer().is_full = true;
    account.apply(&adopting, Some("machine:worker")).await?;
    let stopping = Request::put("/1.0/instances/build-05/state?project=studio").body(Bytes::from_static(br#"{"action":"stop"}"#))?;
    assert_eq!(account.shelf.answer(stopping).await.status(), StatusCode::ACCEPTED, "somebody switches the server off, so nobody has to sign in for a plan");
    let Checkout { environment, host, .. } = &account.checkout;
    let run = Run::new("plan", Timestamp::now());
    let intended = Intended::read(&run, &adopting, environment, host).await?;
    let proposal = Proposal::prepare(&run, &intended, &BTreeSet::new(), host).await?;
    let plan = proposal.report();
    let planned = plan.changes.iter().flat_map(|changes| changes.iter()).find(|change| change.address == worker).map(|change| change.action);
    let differing = plan.drift.iter().flat_map(|report| &report.differences).filter(|difference| difference.address == worker).flat_map(|difference| &difference.fields);
    assert_eq!((planned, differing.filter(|field| field.is_drifted()).count()), (Some(Action::Adopt), 0), "{plan}");

    let repaired = repair(&Run::new("state repair", Timestamp::now()), &adopting, host, environment, None).await?;
    let settled = repaired.resources.iter().filter(|(address, _)| worker.contains(address)).map(|(address, settlement)| (address, settlement.is_open())).collect::<Vec<_>>();
    assert_eq!(settled, [(&worker, false)], "{repaired}");
    Ok(())
}

#[tokio::test]
async fn a_disk_left_by_a_failed_replacement_has_its_own_removal() -> Outcome {
    let ledger = Ledger { owner: None, origin: "existing" };
    let account = Account::open(ledger).await?;
    let (disk, replacement) = ("disk:data", "disk:restored");
    account.apply(&account.document(&[disk, replacement], "", ledger)?, None).await?;
    let (owner, other) = (disk.parse::<Address>()?, replacement.parse::<Address>()?);
    let state = account.checkout.state().await?;
    let current = state.object(&owner).ok_or("no current disk")?;
    let name = account.leave(&other, &owner, Action::Create).await?;

    let mut growing = account.document(&[disk], "", ledger)?;
    let size = "30GiB".parse::<Size>()?;
    growing.environments.iter_mut().flat_map(|environment| &mut environment.disks).for_each(|disk| disk.size = Some(size));
    let refusal = account.apply(&growing, Some(disk)).await?;
    let (_, order) = name.rsplit_once(':').ok_or("the failed order has no ID")?;
    assert!(refusal.contains(&format!("of request {order}")), "{refusal}");
    let named = BTreeSet::from([name]);
    let plain = BTreeMap::new();
    let removed = account.destroy(&growing, &named, [&plain, &plain]).await?;
    let after = account.checkout.state().await?;
    assert_eq!((removed, after.object(&owner), account.peer().removed.clone()), (Some(named), Some(current), vec![native(&state, replacement)?]));
    account.apply(&growing, None).await?;
    Ok(())
}

#[tokio::test]
async fn a_disk_left_by_a_failed_adoption_is_never_deleted() -> Outcome {
    let ledger = Ledger { owner: None, origin: "existing" };
    let account = Account::open(ledger).await?;
    account.apply(&account.document(&["disk:data", "disk:restored"], "", ledger)?, None).await?;
    let named = account.leave(&"disk:restored".parse()?, &"disk:data".parse()?, Action::Adopt).await?;
    let order = named.parse::<Address>()?;
    let released = account.release(&account.document(&["disk:data"], "", ledger)?, BTreeSet::from([order.clone()]), &order).await?;
    assert_eq!((released, account.peer().removed.len()), ((Some("release".to_owned()), Some(Settlement::Released)), 0));
    Ok(())
}

#[tokio::test]
async fn a_disk_whose_copy_failed_is_never_used_before_somebody_adopts_it() -> Outcome {
    let (ledger, address) = (Ledger { owner: None, origin: "existing" }, "disk:restored");
    let account = Account::open(ledger).await?;
    account.apply(&account.document(&["disk:data", "snapshot:daily"], "", ledger)?, None).await?;
    let restoring = account.document(&["disk:data", "snapshot:daily", address], "", ledger)?;
    account.peer().answers = BTreeMap::from([(format!("operations/{OPERATION}"), Answer::Failed)]);
    account.apply(&restoring, Some(address)).await?;
    let left = account.left_at(address).await?;
    let [.., Segment::Order(order)] = *left.segments() else { return Err("the failed order has no ID".into()) };
    let volume = format!("fast/volume-{}", order.simple());

    account.peer().answers.clear();
    let told = account.apply(&restoring, Some(address)).await?;
    assert!(told.contains(&volume) && told.contains("No space left on device"), "{told}");
    let mut adopting = restoring;
    for disk in adopting.environments.iter_mut().flat_map(|environment| &mut environment.disks).filter(|disk| disk.id.to_string() == address) {
        (disk.origin, disk.snapshot) = (Origin::Adopt(Adoption { id: volume.clone(), .. }), None);
    }
    account.apply(&adopting, None).await?;
    let adopted = account.checkout.state().await?;
    let owner = address.parse()?;
    let adoption = adopted.record(&owner).and_then(Record::basis).ok_or("the adoption is not recorded")?;
    assert_eq!(adopted.object(&owner).and_then(|object| object.owner), Some(adoption));
    assert_ne!(adoption, order);
    Ok(())
}

#[tokio::test]
async fn a_removal_cancelled_during_its_last_step_ends_as_done() -> Outcome {
    let ledger = Ledger { owner: None, origin: "existing" };
    let account = Account::open(ledger).await?;
    account.apply(&account.document(&["disk:data", "disk:restored"], "", ledger)?, None).await?;
    let (Checkout { environment, host, .. }, document, cancellation) = (&account.checkout, emptied(Vec::new())?, CancellationToken::new());
    let run = Run::new("destroy", Timestamp::now()).with_cancellation(cancellation.clone());
    let planned = Box::pin(plan(&run, &document, environment, host, Selection::Obsolete { data: BTreeSet::from(["disk:restored".parse()?]) })).await?;
    account.peer().cancels = Some(cancellation);
    let applied = Box::pin(planned.apply(&run, &document, host)).await?;
    assert_eq!((applied.is_partial(), account.peer().removed.len()), (false, 1), "{:?}", applied.failures);
    Ok(())
}

#[rstest]
#[case::unreadable_disk("disk:restored", true, Answer::Forbidden)]
#[case::snapshot_without_a_route("snapshot:daily", true, Answer::NoRoute)]
#[case::unreadable_machine("machine:worker", false, Answer::Forbidden)]
#[tokio::test]
async fn an_unconfirmed_deletion_stays_one_request_until_its_object_is_known_to_be_gone(#[case] address: &str, #[case] has_receipt: bool, #[case] unknown: Answer) -> Outcome {
    let (ledger, is_machine) = (Ledger { owner: None, origin: "existing" }, address.starts_with("machine:"));
    let account = Account::open(ledger).await?;
    let retired = vec![account.retiring("worker", "studio", "build-03").await?, account.retiring("spare", "reserve", "build-03").await?];
    let stated = ["disk:data", address].into_iter().filter(|address| address != &"machine:worker").collect::<Vec<_>>();
    account.apply(&account.document(&stated, "", ledger)?, None).await?;
    let owned = account.checkout.state().await?;
    let (path, data) = (native(&owned, address)?, (!is_machine).then(|| address.to_owned()).into_iter().collect::<BTreeSet<_>>());
    let document = emptied(if is_machine { retired } else { Vec::new() })?;
    let (plain, hidden) = (BTreeMap::new(), BTreeMap::from([(path.clone(), unknown)]));
    account.peer().loss = Some((has_receipt, unknown));
    let first = account.destroy(&document, &data, [&plain, &plain]).await?;
    assert_eq!((first, account.peer().removed.as_slice()), (Some(BTreeSet::new()), [path.clone()].as_slice()), "{address} was asked to go and nobody knows whether it did");
    let pending = account.checkout.state().await?;
    let request = pending.record(&address.parse()?).and_then(Record::open).ok_or("the deletion left no open request")?.id;

    for reviewed in [&hidden, &plain] {
        let repeated = account.destroy(&document, &data, [reviewed, &hidden]).await?;
        assert_eq!(
            (repeated.unwrap_or_default(), account.checkout.state().await?.fingerprint()?),
            (BTreeSet::new(), pending.fingerprint()?),
            "{address} stays open when reviewed with {reviewed:?} and removed with {unknown:?}"
        );
    }

    let confirmed = account.destroy(&document, &data, [&plain, &plain]).await?;
    let after = account.checkout.state().await?;
    let removal = after.record(&address.parse()?).ok_or("the deletion left no record")?;
    let settled = removal.latest.as_ref().map(|latest| (latest.id, latest.action, latest.outputs().is_some()));
    assert_eq!((confirmed, removal.current.is_none(), settled), (Some(BTreeSet::from([address.to_owned()])), true, Some((request, Action::Remove, true))), "the original request gains its removal");
    let hosts = owned.hosts.into_iter().filter(|(machine, _)| *address != machine.to_string()).collect::<BTreeMap<_, _>>();
    assert_eq!(after.hosts, hosts, "only a machine that left loses its host key");

    drop(account.destroy(&document, &data, [&plain, &plain]).await?);
    assert_eq!(account.peer().removed, [path], "one deletion reaches the selected project");
    Ok(())
}

#[tokio::test]
async fn a_removal_without_an_answer_is_done_once_another_disk_has_that_name() -> Outcome {
    let (ledger, address, plain) = (Ledger { owner: None, origin: "existing" }, "disk:restored", BTreeMap::new());
    let account = Account::open(ledger).await?;
    account.apply(&account.document(&["disk:data", address], "", ledger)?, None).await?;
    let path = native(&account.checkout.state().await?, address)?;
    let (document, data) = (emptied(Vec::new())?, BTreeSet::from([address.to_owned()]));
    account.peer().loss = Some((false, Answer::Replaced));
    let removed = account.destroy(&document, &data, [&plain, &plain]).await?;
    let is_recorded = account.checkout.state().await?.object(&address.parse()?).is_some();
    assert_eq!((removed, is_recorded), (Some(data.clone()), false), "the disk of this environment is gone, whoever made the next one");
    account.peer().loss = None;
    drop(account.destroy(&document, &data, [&plain, &plain]).await?);
    assert_eq!(account.peer().removed, [path], "nobody deletes the disk of somebody else");
    Ok(())
}
