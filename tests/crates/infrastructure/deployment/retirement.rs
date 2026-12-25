use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures::stream;
use itertools::Itertools;
use jiff::Timestamp;
use proptest::array::uniform4;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_oneof};
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana::machine::Retirement;
use zirbana::project::{Document, DocumentError, Project};
use zirbana::reference::{Address, Id};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::Snapshot;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;

use crate::environments::{Checkout, runtime};

// --- [VALUES] --------------------------------------------------------------------------

const VOLUMES: &str = "/1.0/storage-pools/fast/volumes/custom?project=studio";

const ELSEWHERE: Uuid = uuid!("9ef941d1-8d13-4a98-94b7-4e58ea3c86bb");

const ORIGINAL: Uuid = uuid!("6d1f0c52-93b7-4e08-a5c4-27e81b90d3f6");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIER]

#[derive(Debug, Clone, Copy)]
enum Unknown {
    Forbidden,
    NoRoute,
    Garbled,
    Silent,
}

impl IntoResponse for Unknown {
    fn into_response(self) -> Response {
        match self {
            Self::Forbidden => StatusCode::FORBIDDEN.into_response(),
            Self::NoRoute => (StatusCode::NOT_FOUND, "{}").into_response(),
            Self::Garbled => "<html>".into_response(),
            Self::Silent => Body::from_stream(stream::iter([Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))])).into_response(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Answer {
    Holds,
    Unlisted(Unknown),
    Unread(Unknown),
    Replaced,
}

#[derive(Debug, Default)]
struct Incus {
    answers: BTreeMap<String, Answer>,
    loss: Option<(bool, Answer)>,
    removed: Vec<String>,
}

impl Incus {
    fn said(&mut self, method: &Method, uri: &Uri) -> Option<Response> {
        let path = uri.path().trim_start_matches("/1.0/");
        let subject = path.strip_suffix("/snapshots").unwrap_or(path);
        let answer = self.answers.get(subject).copied();
        let is_expired = self.loss.is_some() && (path.starts_with("operations/") || answer.is_none() && self.removed.iter().any(|removed| removed == subject));
        match (method, answer) {
            _ if uri.query().is_none_or(|query| query.split('&').all(|pair| pair != "project=studio")) => Some(Unknown::Forbidden.into_response()),
            (&Method::GET, Some(Answer::Unread(unknown))) => Some(unknown.into_response()),
            (&Method::GET, Some(Answer::Unlisted(unknown))) if subject != path => Some(unknown.into_response()),
            (&Method::GET, Some(Answer::Holds)) if subject != path => Some(json!({"metadata": ["by-hand"]}).to_string().into_response()),
            (&Method::GET, _) if is_expired => Some((StatusCode::NOT_FOUND, json!({"type": "error", "error_code": 404, "error": "Not Found"}).to_string()).into_response()),
            (&Method::DELETE, _) => {
                self.removed.push(path.to_owned());
                let (has_receipt, then) = self.loss?;
                self.answers.insert(path.to_owned(), then);
                let accepted = json!({"metadata": {"id": ORIGINAL, "status_code": 103, "err": ""}}).to_string();
                Some((StatusCode::ACCEPTED, if has_receipt { accepted.into_response() } else { Unknown::Silent.into_response() }).into_response())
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

// --- [DEFINITION]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Object {
    Restored,
    Snapshot,
    Source,
    Ledger,
}

impl Object {
    const ALL: [Self; 4] = [Self::Restored, Self::Snapshot, Self::Source, Self::Ledger];

    const fn needs(self) -> Option<Self> {
        match self {
            Self::Restored => Some(Self::Snapshot),
            Self::Snapshot => Some(Self::Source),
            Self::Source | Self::Ledger => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Restored => "disk:restored",
            Self::Snapshot => "snapshot:daily",
            Self::Source => "disk:data",
            Self::Ledger => "disk:ledger",
        }
    }

    fn at(address: &str) -> Option<Self> { Self::ALL.into_iter().find(|object| object.name() == address.trim_end_matches("-renamed")) }
}

#[derive(Debug, Clone, Copy)]
struct Ledger {
    owner: Option<Uuid>,
    is_adopted: bool,
}

#[derive(Debug, Clone)]
struct Stated {
    declared: Vec<Object>,
    protected: Vec<Object> = Vec::new(),
    renamed: Vec<Object> = Vec::new(),
}

impl Stated {
    fn address(&self, object: Object, is_former: bool) -> String { format!("{}{}", object.name(), if self.renamed.contains(&object) == is_former { "" } else { "-renamed" }) }

    fn states(&self, object: Object) -> bool { self.declared.contains(&object) && (object != Object::Snapshot || self.declared.contains(&Object::Source)) }

    fn needs(&self, object: Object) -> Option<Object> { object.needs().filter(|needed| self.states(*needed)) }

    fn document(&self, home: &Path, ledger: Ledger) -> Result<Document, DocumentError> {
        let placed = json!({"on": "machine:web", "detached": true});
        let row = |object: Object| {
            let common = json!({"id": self.address(object, false), "aliases": [self.address(object, true)], "protect": self.protected.contains(&object)});
            let own = match object {
                Object::Restored => joined(&placed, &json!({"size": "20GiB", "snapshot": self.needs(object).map(|needed| self.address(needed, false))})),
                Object::Snapshot => json!({"source": self.address(Object::Source, false)}),
                Object::Source => joined(&placed, &json!({"size": "20GiB"})),
                Object::Ledger => joined(&placed, &json!({(if ledger.is_adopted { "adopt" } else { "existing" }): "fast/ledger"})),
            };
            joined(&common, &own)
        };
        let stated = Object::ALL.into_iter().filter(|object| self.states(*object)).partition(|object| *object == Object::Snapshot);
        let [snapshots, disks] = <[Vec<_>; 2]>::from(stated).map(|objects| objects.into_iter().map(&row).collect::<Value>());
        let web = json!({
            "id": "machine:web",
            "capacity": {"incus.machine": {"endpoint": {"unix": home.join("incus.sock")}, "project": "studio", "image": "debian/13", "pool": "fast"}},
            "connection": {"identity": {"sshAgent": {"socket": home.join("agent.sock")}}},
        });
        let production = json!({"id": "environment:production", "machines": [web], "disks": disks, "snapshots": snapshots});
        Project::from_json(json!({"schema": env!("CARGO_PKG_VERSION"), "backend": "tools", "environments": [production]}).to_string().as_bytes()).map(Project::into_document)
    }
}

// --- [MODEL]

#[derive(Debug, Clone)]
struct Round {
    stated: Stated,
    is_applied: bool,
    named: Vec<Object> = Vec::new(),
    answers: BTreeMap<Object, Answer> = BTreeMap::new(),
    is_late: bool = false,
}

#[derive(Debug)]
struct Held {
    is_ours: bool,
    is_protected: bool,
    needs: Option<Object>,
}

#[derive(Debug, Default)]
struct Model {
    held: BTreeMap<Object, Held>,
    removed: Vec<String>,
}

impl Model {
    fn apply(&mut self, stated: &Stated, ledger: Ledger) -> Option<Object> {
        let is_gone = self.removed.iter().any(|path| path.ends_with("/ledger"));
        let refused = Some(Object::Ledger).filter(|object| stated.states(*object) && (is_gone || ledger.is_adopted && ledger.owner.is_some()));
        self.held.extend(Object::ALL.into_iter().filter(|object| stated.states(*object) && refused != Some(*object)).map(|object| {
            let is_ours = object != Object::Ledger || ledger.is_adopted;
            (object, Held { is_ours, is_protected: stated.protected.contains(&object), needs: stated.needs(object) })
        }));
        refused
    }

    fn leaving(&self, Round { stated, named, answers, .. }: &Round) -> BTreeSet<Object> {
        Object::ALL.into_iter().fold(BTreeSet::new(), |mut leaving, object| {
            let is_named = named.contains(&object) && !stated.states(object);
            let is_free = self.held.get(&object).is_some_and(|held| held.is_ours && !held.is_protected);
            let is_needed = self.held.iter().any(|(user, held)| held.needs == Some(object) && !leaving.contains(user));
            let is_known = !answers.contains_key(&object);
            leaving.extend((is_named && is_free && !is_needed && is_known).then_some(object));
            leaving
        })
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
        }));
        shelf.reset().await?;
        let mark = ledger.owner.map_or(Value::Null, |owner| json!({"user.owning-request": owner}));
        let volume = json!({"name": "ledger", "content_type": "block", "config": joined(&json!({"size": "20GiB"}), &mark)});
        assert_eq!(shelf.answer(Request::post(VOLUMES).body(volume.to_string().into())?).await.status(), StatusCode::ACCEPTED, "the ledger exists before the project does");
        let incus = Arc::<Mutex<Incus>>::default();
        let peer = Arc::clone(&incus);
        let router = Router::new().fallback(async move |method: Method, uri: Uri, body: Bytes| {
            let said = peer.lock().unwrap_or_else(PoisonError::into_inner).said(&method, &uri);
            let mut request = Request::new(body);
            (*request.method_mut(), *request.uri_mut()) = (method, uri.clone());
            match said {
                Some(said) => said,
                None => {
                    let answer = shelf.answer(request).await;
                    peer.lock().unwrap_or_else(PoisonError::into_inner).shown(&uri, answer)
                }
            }
        });
        let served = axum::serve(UnixListener::bind(checkout.host.home.join("incus.sock"))?, router).into_future();
        Ok(Self { checkout, incus, _server: AbortOnDropHandle::new(tokio::spawn(served)) })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock().unwrap_or_else(PoisonError::into_inner) }

    async fn apply(&self, document: &Document, refused: Option<Object>) -> Outcome {
        let Checkout { environment, host, .. } = &self.checkout;
        let t0 = std::time::Instant::now();
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), document, environment, &BTreeSet::new(), host).await?;
        eprintln!("T prepare {}", t0.elapsed().as_millis()); let t0 = std::time::Instant::now();
        let failures = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()), None)).await?.outcome.failures;
        eprintln!("T apply {}", t0.elapsed().as_millis());
        let failed = failures.iter().map(|failure| match failure {
            DeploymentError::At { subject: Subject::Declared(address), .. } => address.to_string(),
            DeploymentError::Change(error) => error.address.to_string(),
            other => other.to_string(),
        });
        let failed = failed.map(|address| Object::at(&address).map_or(address, |object| object.name().to_owned())).collect::<BTreeSet<_>>();
        assert_eq!(failed, refused.map(Object::name).into_iter().chain(["machine:web"]).map(str::to_owned).collect(), "{failures:#?}");
        let whole = BTreeSet::from(["release".parse::<Address>()?]);
        Ok(self.checkout.update(|state| state.commit_release(&whole).map(drop)).await??)
    }

    async fn destroy(&self, document: &Document, data: &BTreeSet<String>, answers: [&BTreeMap<String, Answer>; 2]) -> Result<Option<BTreeSet<String>>, DeploymentError> {
        let (Checkout { environment, host, .. }, [reviewed, applied], run) = (&self.checkout, answers, Run::new("destroy", Timestamp::now()));
        self.peer().answers.clone_from(reviewed);
        let t0 = std::time::Instant::now();
        let planned = Box::pin(plan(&run, document, environment, host, Selection::Obsolete { data: data.clone() })).await;
        eprintln!("T plan {} {:?}", t0.elapsed().as_millis(), reviewed.values().collect::<Vec<_>>()); let t0 = std::time::Instant::now();
        self.peer().answers.clone_from(applied);
        let settled = match planned {
            Ok(planned) => Box::pin(planned.apply(&run, document, host)).await,
            Err(error) => Err(error),
        };
        eprintln!("T destroy {} {:?}", t0.elapsed().as_millis(), applied.values().collect::<Vec<_>>());
        self.peer().answers.clear();
        match settled {
            Err(DeploymentError::Destination { .. }) => Ok(None),
            settled => {
                let left = settled?.outcomes.into_iter().filter(|outcome| matches!(outcome.settlement, Settlement::Removed | Settlement::Absent));
                Ok(Some(left.map(|outcome| outcome.target.to_string()).collect()))
            }
        }
    }

    async fn recorded(&self) -> Outcome<Vec<(Object, String, bool)>> {
        let state = self.checkout.state().await?;
        let held = state.records.iter().filter_map(|(address, record)| Some((Object::at(&address.to_string())?, address.to_string(), record.standing.as_ref()?.protected)));
        Ok(held.sorted().collect())
    }
}

fn joined(left: &Value, right: &Value) -> Value { [left, right].into_iter().filter_map(Value::as_object).flatten().map(|(field, held)| (field.clone(), held.clone())).collect() }

fn native(state: &Snapshot, address: &str) -> Outcome<String> {
    let id = state.held(&address.parse()?)?.ok_or_else(|| format!("{address} is not recorded"))?.identity.id;
    Ok(match id.split('/').collect::<Vec<_>>().as_slice() {
        [pool, volume] => format!("storage-pools/{pool}/volumes/custom/{volume}"),
        [pool, volume, snapshot] => format!("storage-pools/{pool}/volumes/custom/{volume}/snapshots/{snapshot}"),
        _ => format!("instances/{id}"),
    })
}

// --- [HISTORIES]

fn ledgers() -> impl Strategy<Value = Ledger> { (option::of(Just(ELSEWHERE)), any::<bool>()).prop_map(|(owner, is_adopted)| Ledger { owner, is_adopted }) }

fn answers() -> impl Strategy<Value = BTreeMap<Object, Answer>> {
    let unknown = || select(vec![Unknown::Forbidden, Unknown::NoRoute, Unknown::Garbled]);
    let answer = prop_oneof![Just(Answer::Holds), unknown().prop_map(Answer::Unlisted), unknown().prop_map(Answer::Unread), Just(Answer::Replaced)];
    uniform4(option::weighted(0.3, answer)).prop_map(|drawn| {
        let answered = Object::ALL.into_iter().zip(drawn).filter_map(|(object, said)| Some((object, said?)));
        answered.filter(|(object, said)| *object != Object::Snapshot || matches!(said, Answer::Unread(_) | Answer::Replaced)).collect()
    })
}

fn rounds() -> impl Strategy<Value = Vec<Round>> {
    let some = |least| subsequence(&Object::ALL[..], least..=Object::ALL.len());
    let round = subsequence(&Object::ALL[..], 0..=3).prop_flat_map(move |declared| {
        let undeclared = Object::ALL.into_iter().filter(|object| !declared.contains(object)).collect::<Vec<_>>();
        let count = undeclared.len();
        let named = prop_oneof![4 => subsequence(undeclared, 0..=count), 1 => some(0)];
        let protected = prop_oneof![3 => Just(Vec::<Object>::new()), 1 => some(1)];
        let stated = (Just(declared), protected, some(0)).prop_map(|(declared, protected, renamed)| Stated { declared, protected, renamed });
        (stated, any::<bool>(), named, answers(), any::<bool>()).prop_map(|(stated, is_applied, named, answers, is_late)| Round { stated, is_applied, named, answers, is_late })
    });
    let first = Round { stated: Stated { declared: Object::ALL.to_vec(), .. }, is_applied: true, .. };
    vec(round, 1..6).prop_map(move |later| iter::once(first.clone()).chain(later).collect())
}

async fn follows(ledger: Ledger, rounds: &[Round]) -> Outcome {
    let (account, mut model, healthy) = (Account::open(ledger).await?, Model::default(), BTreeMap::new());
    for round in rounds {
        let document = round.stated.document(&account.checkout.host.home, ledger)?;
        if round.is_applied {
            account.apply(&document, model.apply(&round.stated, ledger)).await?;
        }
        let (before, recorded) = (account.checkout.state().await?, account.recorded().await?);
        let paths = recorded.iter().map(|(object, address, _)| Ok((*object, native(&before, address)?))).collect::<Outcome<BTreeMap<_, _>>>()?;
        let answers = round.answers.iter().filter_map(|(object, answer)| Some((paths.get(object)?.clone(), *answer))).collect::<BTreeMap<_, _>>();
        let leaving = model.leaving(round);
        let named = recorded.into_iter().filter(|(object, ..)| round.named.contains(object)).map(|(_, address, _)| address).collect::<BTreeSet<_>>();

        match account.destroy(&document, &named, [if round.is_late { &healthy } else { &answers }, &answers]).await? {
            Some(reported) => {
                let reported = reported.iter().filter_map(|address| Object::at(address)).collect::<BTreeSet<_>>();
                assert_eq!(reported, leaving, "reported as gone after {round:?} from {model:?}");
                model.held.retain(|object, _| !leaving.contains(object));
                model.removed.extend(leaving.iter().filter_map(|object| paths.get(object)).cloned());
            }
            None => assert!(round.named.iter().any(|object| model.held.contains_key(object) && !leaving.contains(object)), "{named:?} may go, and was refused after {round:?} from {model:?}"),
        }

        let kept = account.recorded().await?.into_iter().map(|(object, _, is_protected)| (object, is_protected)).collect::<Vec<_>>();
        let held = model.held.iter().map(|(object, held)| (*object, held.is_protected)).collect::<Vec<_>>();
        let removed = account.peer().removed.iter().cloned().sorted().collect::<Vec<_>>();
        assert_eq!((removed, kept), (model.removed.iter().cloned().sorted().collect(), held), "deletions sent and records kept after {round:?}");
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(48))]
fn a_removal_deletes_what_was_named_and_nothing_else(#[strategy = ledgers()] ledger: Ledger, #[strategy = rounds()] rounds: Vec<Round>) {
    runtime()?.block_on(follows(ledger, &rounds)).map_err(|error| TestCaseError::fail(error.to_string()))?;
}

#[rstest]
#[case::disk(Some(Object::Restored))]
#[case::snapshot(Some(Object::Snapshot))]
#[case::machine(None)]
#[tokio::test]
async fn an_unconfirmed_deletion_stays_one_request_until_its_object_is_known_to_be_gone(
    #[case] target: Option<Object>,
    #[values(false, true)] has_receipt: bool,
    #[values(Answer::Unread(Unknown::Forbidden), Answer::Unread(Unknown::NoRoute), Answer::Unread(Unknown::Silent), Answer::Replaced)] unknown: Answer,
) -> Outcome {
    let ledger = Ledger { owner: None, is_adopted: false };
    let account = Account::open(ledger).await?;
    let retired = [("worker", "studio"), ("spare", "reserve")].into_iter().map(|(name, project)| {
        let capacity = json!({"incus.machine": {"endpoint": {"unix": account.checkout.host.home.join("incus.sock")}, "project": project}});
        read::<Retirement>(json!({"machine": format!("machine:{name}"), "capacity": capacity, "providerId": "build-03", "storage": "delete"}).to_string().as_bytes())
    });
    let retired = retired.collect::<Result<Vec<_>, _>>()?;
    let recording = account.checkout.update(|state| {
        for Retirement { machine, capacity, provider_id, .. } in &retired {
            let record = state.records.entry(machine.into()).or_default();
            _ = record.intend(Action::Create, Value::Null, Value::Null);
            let object = json!({"identity": {"id": provider_id, "immutable": ORIGINAL}, "owner": ELSEWHERE});
            record.complete(Outputs::default().with("object", &object)?.with("scope", &capacity.provider_scope())?);
            state.hosts.insert(machine.name().clone(), format!("host key of {machine}"));
        }
        Ok::<_, serde_json::Error>(())
    });
    recording.await??;
    let stated = Stated { declared: target.into_iter().chain([Object::Source]).collect(), .. };
    account.apply(&stated.document(&account.checkout.host.home, ledger)?, None).await?;
    let owned = account.checkout.state().await?;
    let address = target.map_or_else(|| "machine:worker".to_owned(), |object| object.name().to_owned());
    let (path, data) = (native(&owned, &address)?, target.map(|_| address.clone()).into_iter().collect::<BTreeSet<_>>());
    let production = Environment { retire_machines: if target.is_none() { retired } else { Vec::new() }, ..Environment::new(Id::parse_name("production")?) };
    let document = Document { environments: vec![production], ..Document::new(literal!(Name, "tools")) };
    let (plain, hidden) = (BTreeMap::new(), BTreeMap::from([(path.clone(), unknown)]));
    account.peer().loss = Some((has_receipt, unknown));
    let first = account.destroy(&document, &data, [&plain, &plain]).await?;
    assert_eq!((first, account.peer().removed.as_slice()), (Some(BTreeSet::new()), [path.clone()].as_slice()), "{address} was asked to go and nobody knows whether it did");
    let pending = account.checkout.state().await?;
    let request = pending.record(&address.parse()?).and_then(Record::open).ok_or("the deletion left no open request")?.id;

    for reviewed in [&hidden, &plain] {
        let repeated = account.destroy(&document, &data, [reviewed, &hidden]).await?;
        assert_eq!(
            (repeated.unwrap_or_default(), account.checkout.state().await?.basis()?),
            (BTreeSet::new(), pending.basis()?),
            "{address} stays open when reviewed with {reviewed:?} and removed with {unknown:?}"
        );
    }

    let confirmed = account.destroy(&document, &data, [&plain, &plain]).await?;
    let after = account.checkout.state().await?;
    let removal = after.record(&address.parse()?).ok_or("the deletion left no record")?;
    let settled = removal.latest.as_ref().map(|latest| (latest.id, latest.action, matches!(latest.outcome, Some(Ok(_)))));
    assert_eq!((confirmed, removal.standing.is_none(), settled), (Some(BTreeSet::from([address.clone()])), true, Some((request, Action::Remove, true))), "the original request gains its removal");
    let hosts = owned.hosts.into_iter().filter(|(name, _)| address != format!("machine:{name}")).collect::<BTreeMap<_, _>>();
    assert_eq!(after.hosts, hosts, "only a machine that left loses its host key");

    drop(account.destroy(&document, &data, [&plain, &plain]).await?);
    assert_eq!(account.peer().removed, [path], "one deletion reaches the selected project");
    Ok(())
}
