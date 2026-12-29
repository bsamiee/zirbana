use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{error::Report, io, sync::Arc};

use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Router, body::Body};
use futures::stream;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::project::{Document, DocumentError, Project};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Adoption, Id, Origin};
use zirbana::{decoding::read, environment::Environment, errors::Subject, literal, machine::Retirement};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf};
use zirbana_compute::machines::DiskRetention;
use zirbana_deployment::retirement::report::{Effect, Settlement, Target};
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::{DeploymentError, host::Run, plan::Proposal};
use zirbana_provisioning::{graph::Action, outputs::Outputs, record::Record};

use crate::environments::Checkout;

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
    cancels: Option<CancellationToken>,
}

impl Incus {
    fn said(&mut self, method: &Method, uri: &Uri, body: &[u8]) -> Option<Response> {
        let path = uri.path().trim_start_matches("/1.0/");
        let answer = self.answers.get(path).copied();
        let is_expired = self.loss.is_some() && (path.starts_with("operations/") || answer.is_none() && self.removed.iter().any(|removed| removed == path));
        match (method, answer) {
            _ if uri.query().is_none_or(|query| query.split('&').all(|pair| pair != "project=studio")) => Answer::Forbidden.response(),
            (&Method::GET, Some(answer)) => answer.response(),
            (&Method::GET, None) if is_expired => Some((StatusCode::NOT_FOUND, json!({"type": "error", "error_code": 404, "error": "Not Found"}).to_string()).into_response()),
            (&Method::PUT, _) if self.is_full && !String::from_utf8_lossy(body).contains("20GiB") =>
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
    _server: AbortOnDropHandle<io::Result<()>>,
}

impl Account {
    async fn open(ledger: Ledger) -> Outcome<Self> {
        let checkout = Checkout::of(Document::new(literal!(Name, "tools")))?;
        let shelf = Arc::new(Shelf::incus(|objects| {
            objects.stock("resources", "resources", &json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}}));
            objects.stock("state", "projects/studio/state", &json!({"resources": {}}));
            objects.stock("instances", "instances/build-03", &json!({"name": "build-03", "config": {"user.owning-request": ELSEWHERE, "volatile.uuid": ORIGINAL}}));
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
        let peer = Arc::clone(&incus);
        let router = Router::new().fallback(async move |method: Method, uri: Uri, body: Bytes| {
            let said = peer.lock().said(&method, &uri, &body);
            let mut request = Request::new(body);
            (*request.method_mut(), *request.uri_mut()) = (method, uri.clone());
            match said {
                Some(said) => said,
                None => {
                    let answer = shelf.answer(request).await;
                    peer.lock().shown(&uri, answer)
                }
            }
        });
        let served = axum::serve(UnixListener::bind(checkout.host.home.join("incus.sock"))?, router).into_future();
        Ok(Self { checkout, incus, _server: AbortOnDropHandle::new(tokio::spawn(served)) })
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

    async fn retiring(&self, machine: &str, project: &str, server: &str) -> Outcome<Retirement> {
        let capacity = json!({"incus.machine": {"endpoint": {"unix": self.checkout.host.home.join("incus.sock")}, "project": project}});
        let retired = read::<Retirement>(json!({"machine": format!("machine:{machine}"), "capacity": capacity, "providerId": server, "storage": "delete"}).to_string().as_bytes())?;
        let object = json!({"identity": {"id": server, "immutable": ORIGINAL}, "owner": ELSEWHERE});
        let made = Outputs::default().with("object", &object)?;
        let recording = self.checkout.update(|state| {
            let address = Address::from(&retired.machine);
            let record = state.records.entry(address.clone()).or_default();
            record.intend(&address, Action::Create, json!({"capacity": capacity}), Value::Null, None)?;
            record.complete(made);
            state.hosts.insert(retired.machine.name().clone(), format!("host key of {}", retired.machine));
            Ok::<_, DeploymentError>(())
        });
        recording.await??;
        Ok(retired)
    }

    async fn apply(&self, document: &Document, refused: Option<&str>) -> Outcome<String> {
        let Checkout { environment, host, .. } = &self.checkout;
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), document, environment, &BTreeSet::new(), host).await?;
        let failures = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await?.outcome.failures;
        let expected = refused.into_iter().chain(["machine:web"]).map(str::parse::<Address>).collect::<Result<BTreeSet<_>, _>>()?;
        let failed = failures.iter().map(|failure| match failure {
            DeploymentError::At { subject: Subject::Declared(address), .. } => Some(address),
            DeploymentError::Change(error) => Some(&error.address),
            _ => None,
        });
        assert_eq!(failed.collect::<Option<BTreeSet<_>>>(), Some(expected.iter().collect()), "{failures:#?}");
        let whole = BTreeSet::from(["release".parse::<Address>()?]);
        self.checkout.update(|state| state.commit_release(&whole).map(drop)).await??;
        Ok(failures.iter().map(Report::new).join("\n"))
    }

    async fn destroy(&self, document: &Document, data: &BTreeSet<String>, answers: [&BTreeMap<String, Answer>; 2]) -> Result<Option<BTreeSet<String>>, DeploymentError> {
        let (Checkout { environment, host, .. }, [reviewed, applied], run) = (&self.checkout, answers, Run::new("destroy", Timestamp::now()));
        self.peer().answers.clone_from(reviewed);
        let planned = Box::pin(plan(&run, document, environment, host, Selection::Obsolete { data: data.clone() })).await;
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
    let id = state.held(&address.parse()?)?.ok_or_else(|| format!("{address} is not recorded"))?.identity.id;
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

// --- [TESTS] ---------------------------------------------------------------------------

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
    let named = BTreeSet::from([address.to_owned()]);
    let gone = account.destroy(&emptied(Vec::new())?, &named, [&plain, &plain]).await?;
    let is_recorded = account.checkout.state().await?.record(&address.parse()?).is_some_and(|record| record.current.is_some());
    assert_eq!((gone, account.peer().removed.len(), is_recorded), (Some(named), 1, false));
    Ok(())
}

#[tokio::test]
async fn a_disk_whose_adoption_failed_stays_until_it_is_named() -> Outcome {
    let (ledger, plain, address) = (Ledger { owner: None, origin: "adopt" }, BTreeMap::new(), "disk:ledger");
    let (account, size) = (Account::open(ledger).await?, "30GiB".parse::<Size>()?);
    let mut growing = account.document(&[address], "", ledger)?;
    growing.environments.iter_mut().flat_map(|environment| &mut environment.disks).for_each(|disk| disk.size = Some(size));
    account.peer().is_full = true;
    account.apply(&growing, Some(address)).await?;

    let (dropped, Checkout { environment, host, .. }) = (emptied(Vec::new())?, &account.checkout);
    let planned = Box::pin(plan(&Run::new("destroy", Timestamp::now()), &dropped, environment, host, Selection::Obsolete { data: BTreeSet::new() })).await?;
    let disk = Target::Resource(address.parse()?);
    let told = planned.outcomes.iter().find(|outcome| outcome.target == disk).map(|outcome| &outcome.settlement);
    assert!(matches!(told, Some(Settlement::Kept(_))), "{told:?}");
    let unnamed = account.destroy(&dropped, &BTreeSet::new(), [&plain, &plain]).await?;
    assert_eq!((unnamed, account.peer().removed.len()), (Some(BTreeSet::new()), 0));
    let named = BTreeSet::from([address.to_owned()]);
    assert_eq!((account.destroy(&dropped, &named, [&plain, &plain]).await?, account.peer().removed.len()), (Some(named), 1));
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
    let current = state.held(&owner)?.ok_or("no current disk")?;
    let failed = state.held(&other)?.ok_or("no replacement disk")?;
    let order = failed.owner.ok_or("no order for the replacement")?;
    let name = owner.child(zirbana::reference::Segment::Order(order)).to_string();
    account
        .checkout
        .update(|state| {
            let mut request = state.records.remove(&other).and_then(|record| record.current).ok_or("no request for the replacement")?;
            request.receipt = Some(json!({ "call": 1, "sent": request.at, "object": failed }));
            request.outcome = Some(zirbana_provisioning::record::Outcome { at: request.at, result: Err("the replacement failed after creation".to_owned()) });
            state.records.entry(owner.clone()).or_default().abandoned.push(request);
            Ok::<_, &'static str>(())
        })
        .await??;

    let mut growing = account.document(&[disk], "", ledger)?;
    let size = "30GiB".parse::<Size>()?;
    growing.environments.iter_mut().flat_map(|environment| &mut environment.disks).for_each(|disk| disk.size = Some(size));
    let refusal = account.apply(&growing, Some(disk)).await?;
    assert!(refusal.contains(&name), "{refusal}");
    let named = BTreeSet::from([name]);
    let plain = BTreeMap::new();
    let removed = account.destroy(&growing, &named, [&plain, &plain]).await?;
    let after = account.checkout.state().await?;
    assert_eq!((removed, after.held(&owner)?, account.peer().removed.clone()), (Some(named), Some(current), vec![native(&state, replacement)?]));
    account.apply(&growing, None).await?;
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
    let order = account.checkout.state().await?.record(&address.parse()?).and_then(Record::basis).ok_or("the failed order is not recorded")?;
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
    assert_eq!(adopted.held(&owner)?.and_then(|object| object.owner), Some(adoption));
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
    let planned = Box::pin(plan(&run, &document, environment, host, Selection::Obsolete { data: BTreeSet::from(["disk:restored".to_owned()]) })).await?;
    account.peer().cancels = Some(cancellation);
    let applied = Box::pin(planned.apply(&run, &document, host)).await?;
    assert_eq!((applied.is_partial(), account.peer().removed.len()), (false, 1), "{:?}", applied.failures);
    Ok(())
}

#[rstest]
#[case::unreadable_disk("disk:restored", true, Answer::Forbidden)]
#[case::disk_made_again("disk:restored", false, Answer::Replaced)]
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
    let hosts = owned.hosts.into_iter().filter(|(name, _)| *address != format!("machine:{name}")).collect::<BTreeMap<_, _>>();
    assert_eq!(after.hosts, hosts, "only a machine that left loses its host key");

    drop(account.destroy(&document, &data, [&plain, &plain]).await?);
    assert_eq!(account.peer().removed, [path], "one deletion reaches the selected project");
    Ok(())
}
