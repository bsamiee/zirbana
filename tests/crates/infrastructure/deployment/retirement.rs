use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use itertools::Itertools;
use jiff::Timestamp;
use proptest::array::uniform4;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, any, prop_oneof};
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use tokio_util::task::AbortOnDropHandle;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::machine::Retirement;
use zirbana::project::{Document, DocumentError, Project};
use zirbana::reference::{Address, Id, Segment};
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
use crate::incus::{found, refused, serve, submitted};

// --- [VALUES] --------------------------------------------------------------------------

const CREATED: Timestamp = Timestamp::constant(1_795_592_607, 0);

const RECREATED: Timestamp = Timestamp::constant(1_795_593_018, 0);

const LEDGER: &str = "storage-pools/fast/volumes/custom/ledger";

const ORIGINAL: Uuid = uuid!("6d1f0c52-93b7-4e08-a5c4-27e81b90d3f6");

const ELSEWHERE: Uuid = uuid!("9ef941d1-8d13-4a98-94b7-4e58ea3c86bb");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIER]

#[derive(Debug, Clone, Copy)]
enum Unknown {
    Forbidden,
    NoRoute,
    Silent,
}

impl Unknown {
    fn response(self) -> Response {
        match self {
            Self::Forbidden => refused(StatusCode::FORBIDDEN, "Forbidden"),
            Self::NoRoute => (StatusCode::NOT_FOUND, json!({"message": "Route not found"}).to_string()).into_response(),
            Self::Silent => submitted(None),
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
    objects: BTreeMap<String, Value>,
    answers: BTreeMap<String, Answer>,
    loss: Option<(Option<Uuid>, Answer)>,
    removed: Vec<String>,
}

impl Incus {
    fn is_gone(&self, path: &str) -> bool { self.removed.iter().any(|removed| removed == path) }

    fn read(&self, path: &str, lists_objects: bool) -> Response {
        let inside = |folder: &str| self.objects.iter().filter(|(held, _)| !self.is_gone(held) && held.rsplit_once('/').is_some_and(|(parent, _)| parent == folder)).collect::<Vec<_>>();
        let (subject, lists_names) = path.strip_suffix("/snapshots").map_or((path, false), |holder| (holder, true));
        match (self.answers.get(subject), self.objects.get(subject)) {
            _ if path == "resources" => found(&json!({"cpu": {"architecture": "x86_64", "total": 8}, "memory": {"total": 34_359_738_368_u64, "used": 1_073_741_824}})),
            _ if path == "projects/studio/state" => found(&json!({"resources": {}})),
            _ if lists_objects => found(&inside(path).into_iter().map(|(_, held)| held.clone()).collect()),
            (Some(Answer::Unread(unknown)), _) => unknown.response(),
            (Some(Answer::Unlisted(unknown)), _) if lists_names => unknown.response(),
            (Some(Answer::Holds), _) if lists_names => found(&json!(["by-hand"])),
            _ if lists_names => found(&inside(path).into_iter().map(|(held, _)| held.clone()).collect()),
            (Some(Answer::Replaced), Some(held)) => {
                let config = joined(held.get("config").unwrap_or(&Value::Null), &json!({"volatile.uuid": ELSEWHERE}));
                found(&joined(held, &json!({"created_at": RECREATED, "config": config})))
            }
            (_, Some(held)) if !self.is_gone(subject) => found(held),
            _ => refused(StatusCode::NOT_FOUND, "Not found"),
        }
    }

    fn answer(&mut self, method: &Method, uri: &Uri, body: &[u8]) -> Response {
        let (path, query) = (uri.path().trim_start_matches("/1.0/"), uri.query().unwrap_or_default());
        let stated = read::<Value>(body).unwrap_or_default();
        match *method {
            _ if query.split('&').all(|pair| pair != "project=studio") => refused(StatusCode::FORBIDDEN, "Forbidden"),
            Method::GET => self.read(path, query.ends_with("recursion=2")),
            Method::DELETE => {
                self.removed.push(path.to_owned());
                self.loss.map_or_else(
                    || found(&Value::Null),
                    |(receipt, unknown)| {
                        self.answers.insert(path.to_owned(), unknown);
                        submitted(receipt)
                    },
                )
            }
            Method::PUT => {
                self.objects.entry(path.to_owned()).and_modify(|held| *held = joined(held, &stated));
                found(&Value::Null)
            }
            _ => {
                let source = path.strip_suffix("/snapshots").and_then(|holder| self.objects.get(holder)).cloned();
                let made = joined(&source.unwrap_or_else(|| json!({"created_at": CREATED, "description": ""})), &stated);
                self.objects.insert(format!("{path}/{}", made.get("name").and_then(Value::as_str).unwrap_or_default()), made);
                found(&Value::Null)
            }
        }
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

    fn address(self, is_renamed: bool) -> String {
        let name = match self {
            Self::Restored => "disk:restored",
            Self::Snapshot => "snapshot:daily",
            Self::Source => "disk:data",
            Self::Ledger => "disk:ledger",
        };
        format!("{name}{}", if is_renamed { "-renamed" } else { "" })
    }
}

#[derive(Debug, Clone, Copy)]
struct Ledger {
    owner: Option<Uuid>,
    is_adopted: bool,
}

#[derive(Debug, Clone, Default)]
struct Stated {
    declared: Vec<Object>,
    protected: Vec<Object>,
    renamed: Vec<Object>,
}

impl Stated {
    fn address(&self, object: Object) -> String { object.address(self.renamed.contains(&object)) }

    fn states(&self, object: Object) -> bool { self.declared.contains(&object) && (object != Object::Snapshot || self.declared.contains(&Object::Source)) }

    fn needs(&self, object: Object) -> Option<Object> { object.needs().filter(|needed| self.states(*needed)) }

    fn document(&self, home: &Path, ledger: Ledger) -> Result<Document, DocumentError> {
        let placed = json!({"on": "machine:web", "detached": true});
        let row = |object: Object| {
            let common = json!({"id": self.address(object), "aliases": [object.address(!self.renamed.contains(&object))], "protect": self.protected.contains(&object)});
            let own = match object {
                Object::Restored => joined(&placed, &json!({"size": "20GiB", "snapshot": self.needs(object).map(|needed| self.address(needed))})),
                Object::Snapshot => json!({"source": self.address(Object::Source)}),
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

#[derive(Debug, Clone, Default)]
struct Round {
    stated: Stated,
    is_applied: bool,
    named: Vec<Object>,
    answers: BTreeMap<Object, Answer>,
    is_late: bool,
}

#[derive(Debug)]
struct Held {
    address: String,
    is_ours: bool,
    is_protected: bool,
    needs: Option<Object>,
}

#[derive(Debug, Default)]
struct Model {
    held: BTreeMap<Object, Held>,
    removed: BTreeSet<String>,
}

impl Model {
    fn apply(&mut self, stated: &Stated, ledger: Ledger) {
        let is_foreign = ledger.is_adopted && ledger.owner.is_some();
        let applied = Object::ALL.into_iter().filter(|object| stated.states(*object) && (*object != Object::Ledger || !is_foreign && !self.removed.contains(LEDGER)));
        self.held.extend(applied.map(|object| {
            let is_ours = object != Object::Ledger || ledger.is_adopted;
            (object, Held { address: stated.address(object), is_ours, is_protected: stated.protected.contains(&object), needs: stated.needs(object) })
        }));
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
    fn open(ledger: Ledger) -> io::Result<Self> {
        let checkout = Checkout::of(Document::new(literal!(Name, "tools")))?;
        let mark = ledger.owner.map_or(Value::Null, |owner| json!({"user.owning-request": owner}));
        let volume = json!({"name": "ledger", "content_type": "block", "config": joined(&json!({"size": "20GiB"}), &mark), "created_at": CREATED, "description": ""});
        let incus = Arc::new(Mutex::new(Incus { objects: BTreeMap::from([(LEDGER.to_owned(), volume)]), ..Incus::default() }));
        let peer = Arc::clone(&incus);
        let server = serve(&checkout.host.home.join("incus.sock"), move |method, uri, body| peer.lock().unwrap_or_else(PoisonError::into_inner).answer(&method, &uri, &body))?;
        Ok(Self { checkout, incus, _server: server })
    }

    fn peer(&self) -> MutexGuard<'_, Incus> { self.incus.lock().unwrap_or_else(PoisonError::into_inner) }

    async fn apply(&self, document: &Document) -> Result<(), Box<dyn Error>> {
        let Checkout { environment, host, .. } = &self.checkout;
        let proposal = Proposal::prepare(&Run::new("plan", Timestamp::now()), document, environment, &BTreeSet::new(), host).await?;
        drop(Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()), None)).await?);
        let whole = BTreeSet::from(["release".parse::<Address>()?]);
        Ok(self.checkout.update(|state| state.commit_release(&whole).map(drop)).await??)
    }

    async fn destroy(&self, document: &Document, data: &BTreeSet<String>, answers: [&BTreeMap<String, Answer>; 2]) -> Result<(bool, Option<BTreeSet<String>>), DeploymentError> {
        let (Checkout { environment, host, .. }, [reviewed, applied]) = (&self.checkout, answers);
        let run = Run::new("destroy", Timestamp::now());
        self.peer().answers.clone_from(reviewed);
        let planned = Box::pin(plan(&run, document, environment, host, Selection::Obsolete { data: data.clone() })).await;
        let is_opened = planned.is_ok();
        self.peer().answers.clone_from(applied);
        let settled = match planned {
            Ok(planned) => Box::pin(planned.apply(&run, document, host)).await,
            Err(error) => Err(error),
        };
        match settled {
            Ok(settled) => {
                let left = settled.outcomes.into_iter().filter(|outcome| matches!(outcome.settlement, Settlement::Removed | Settlement::Absent));
                Ok((is_opened, Some(left.map(|outcome| outcome.target.to_string()).collect())))
            }
            Err(DeploymentError::Destination { .. }) => Ok((is_opened, None)),
            Err(error) => Err(error),
        }
    }
}

fn joined(left: &Value, right: &Value) -> Value { [left, right].into_iter().filter_map(Value::as_object).flatten().map(|(field, held)| (field.clone(), held.clone())).collect() }

fn native(state: &Snapshot, address: &str) -> Result<String, Box<dyn Error>> {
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
    let unknown = || select(vec![Unknown::Forbidden, Unknown::NoRoute, Unknown::Silent]);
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
    vec(round, 1..6)
}

async fn follows(ledger: Ledger, rounds: &[Round]) -> Result<(), Box<dyn Error>> {
    let (account, mut model, healthy) = (Account::open(ledger)?, Model::default(), BTreeMap::new());
    let first = Round { stated: Stated { declared: Object::ALL.to_vec(), ..Stated::default() }, is_applied: true, ..Round::default() };
    for round in iter::once(&first).chain(rounds) {
        let document = round.stated.document(&account.checkout.host.home, ledger)?;
        if round.is_applied {
            account.apply(&document).await?;
            model.apply(&round.stated, ledger);
        }
        let before = account.checkout.state().await?;
        let paths = model.held.iter().map(|(object, held)| Ok((*object, native(&before, &held.address)?))).collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
        let answers = round.answers.iter().filter_map(|(object, answer)| Some((paths.get(object)?.clone(), *answer))).collect::<BTreeMap<_, _>>();
        let (leaving, addressed) = (model.leaving(round), |object: &Object| Some(model.held.get(object)?.address.clone()));
        let (named, expected) = (round.named.iter().filter_map(addressed).collect::<BTreeSet<_>>(), leaving.iter().filter_map(addressed).collect::<BTreeSet<_>>());
        let (is_opened, reported) = account.destroy(&document, &named, [if round.is_late { &healthy } else { &answers }, &answers]).await?;
        match reported {
            Some(reported) => {
                assert_eq!(reported, expected, "reported as gone after {round:?} from {model:?}");
                model.held.retain(|object, _| !leaving.contains(object));
                model.removed.extend(leaving.iter().filter_map(|object| paths.get(object)).cloned());
            }
            None => assert!(!named.is_subset(&expected), "{named:?} may go, and was refused after {round:?} from {model:?}"),
        }
        let renamed = model.held.iter_mut().filter(|(object, _)| is_opened && round.stated.states(**object));
        renamed.for_each(|(object, held)| held.address = round.stated.address(*object));

        let after = account.checkout.state().await?;
        let records = after.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Disk(_) | Segment::Snapshot(_)]));
        let recorded = records.filter_map(|(address, record)| Some((address.to_string(), record.standing.as_ref()?.protected))).collect::<BTreeMap<_, _>>();
        let held = model.held.values().map(|held| (held.address.clone(), held.is_protected)).collect::<BTreeMap<_, _>>();
        let removed = account.peer().removed.iter().cloned().sorted().collect::<Vec<_>>();
        assert_eq!((removed, recorded), (model.removed.iter().cloned().collect(), held), "deletions sent and records kept after {round:?}");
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
    #[values(None, Some(uuid!("5ccce042-e8d3-4432-9dca-9c9ce03f0ff4")))] receipt: Option<Uuid>,
    #[values(Answer::Unread(Unknown::Forbidden), Answer::Unread(Unknown::NoRoute), Answer::Unread(Unknown::Silent), Answer::Replaced)] unknown: Answer,
) -> Result<(), Box<dyn Error>> {
    let ledger = Ledger { owner: None, is_adopted: false };
    let account = Account::open(ledger)?;
    let retired = [("worker", "studio"), ("spare", "reserve")].into_iter().map(|(name, project)| {
        let capacity = json!({"incus.machine": {"endpoint": {"unix": account.checkout.host.home.join("incus.sock")}, "project": project}});
        read::<Retirement>(json!({"machine": format!("machine:{name}"), "capacity": capacity, "providerId": "build-03", "storage": "delete"}).to_string().as_bytes())
    });
    let retired = retired.collect::<Result<Vec<_>, _>>()?;
    let recording = account.checkout.update(|state| {
        for Retirement { machine, capacity, provider_id, .. } in &retired {
            let record = state.records.entry(machine.into()).or_default();
            let owner = record.intend(Action::Create, Value::Null, Value::Null);
            let object = json!({"identity": {"id": provider_id, "immutable": ORIGINAL}, "owner": owner});
            record.complete(Outputs::default().with("object", &object)?.with("scope", &capacity.provider_scope())?);
            state.hosts.insert(machine.name().clone(), format!("host key of {machine}"));
        }
        Ok::<_, serde_json::Error>(())
    });
    recording.await??;
    let stated = Stated { declared: target.into_iter().chain([Object::Source]).collect(), ..Stated::default() };
    account.apply(&stated.document(&account.checkout.host.home, ledger)?).await?;
    let owned = account.checkout.state().await?;
    let owner = owned.held(&"machine:worker".parse()?)?.and_then(|held| held.owner);
    let root = json!({"root": {"type": "disk", "path": "/", "pool": "default"}});
    let instance = json!({
        "name": "build-03", "location": "none", "status": "Stopped", "status_code": 102, "type": "virtual-machine", "architecture": "x86_64",
        "config": {"user.owning-request": owner, "volatile.uuid": ORIGINAL}, "devices": root, "expanded_devices": root,
        "description": "", "ephemeral": false, "profiles": ["default"], "stateful": false
    });
    account.peer().objects.insert(native(&owned, "machine:worker")?, instance);

    let address = target.map_or_else(|| "machine:worker".to_owned(), |object| object.address(false));
    let (path, data) = (native(&owned, &address)?, target.map(|_| address.clone()).into_iter().collect::<BTreeSet<_>>());
    let production = Environment { retire_machines: if target.is_none() { retired } else { Vec::new() }, ..Environment::new(Id::parse_name("production")?) };
    let document = Document { environments: vec![production], ..Document::new(literal!(Name, "tools")) };
    let (plain, hidden) = (BTreeMap::new(), BTreeMap::from([(path.clone(), unknown)]));
    account.peer().loss = Some((receipt, unknown));
    let (_, first) = account.destroy(&document, &data, [&plain, &plain]).await?;
    assert_eq!((first, account.peer().removed.as_slice()), (Some(BTreeSet::new()), [path.clone()].as_slice()), "{address} was asked to go and nobody knows whether it did");
    let pending = account.checkout.state().await?;
    let request = pending.record(&address.parse()?).and_then(Record::open).ok_or("the deletion left no open request")?.id;

    for reviewed in [&hidden, &plain] {
        let (_, repeated) = account.destroy(&document, &data, [reviewed, &hidden]).await?;
        assert_eq!(
            (repeated.unwrap_or_default(), account.checkout.state().await?.basis()?),
            (BTreeSet::new(), pending.basis()?),
            "{address} stays open when reviewed with {reviewed:?} and removed with {unknown:?}"
        );
    }

    let (_, confirmed) = account.destroy(&document, &data, [&plain, &plain]).await?;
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
