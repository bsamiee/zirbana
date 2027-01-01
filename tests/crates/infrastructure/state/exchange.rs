use core::cell::RefCell;
use core::num::Saturating;
use core::{assert_matches, fmt::Display, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use futures::FutureExt;
use object_store::{Error, path::Path};
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_assert_eq, prop_oneof};
use proptest::{property_test, sample::select};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_faults::{Failpoint, Fault, Schedule, SweepError, block_on_paused, cancel_after, sweep};
use zirbana_state::exchange::{Absence, Connection, ContractId, Declaration, Effect, Exchange, Home, Lease, Ledger, Offer, Participant, Permit, Reading, Receipt, Task, Use};
use zirbana_state::{Partition, Scope, StateFailure, StateKey, Store, records::Fingerprint};
use zirbana_state_tests::Memory;

use crate::key;

// --- [VALUES] --------------------------------------------------------------------------

const CONNECTIONS: Saturating<u32> = Saturating(2);
const DATABASE: &str = "db";
const GATEWAY: &str = "10.0.0.1";
const HOST: &str = "10.0.0.7";
const SHOP: &str = "exchange/documents/shop";
const STUDIO: &str = "exchange/documents/studio";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
struct Databases;

impl Exchange for Databases {
    type Terms = Access;
    type Supply = Database;
    type Credential = String;

    fn draw(server: &String, terms: &Access, generation: Uuid) -> String { format!("{terms:?} on {server} as {generation}") }
    fn fingerprint(supply: &Database) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&supply.url) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Access {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Database {
    url: String,
    members: Vec<String>,
}

impl Database {
    fn on(server: &str, members: &[&str]) -> Self { Self { url: format!("postgres://{server}/db"), members: members.iter().map(ToString::to_string).collect() } }
}

#[derive(Debug, derive_more::Display, derive_more::Error, derive_more::From)]
enum Failure {
    State(StateFailure),
    Absence(Absence),
}

#[derive(Debug, Clone, Copy)]
enum Side {
    Producer,
    Consumer,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Apply,
    RefusedApply,
    UnreadApply(&'static str),
    InterruptedApply(usize),
    Deploy,
    Start,
    InterruptedDeployment(usize),
    Rotate,
    Move(&'static str, bool),
    Offer(bool),
    Want(&'static str, bool),
}

struct World {
    store: Memory,
    silent: Arc<Mutex<Option<Path>>>,
    studio: Participant<Databases>,
    shop: Participant<Databases>,
    lent: RefCell<Declaration<Databases>>,
    ledger: RefCell<Ledger<Databases>>,
    logins: RefCell<BTreeMap<Uuid, (String, Saturating<u32>)>>,
    wanted: RefCell<BTreeMap<String, ContractId<String>>>,
    running: RefCell<BTreeMap<String, (ContractId<String>, Connection<Databases>)>>,
    retained: RefCell<BTreeSet<(String, ContractId<String>)>>,
    lost: RefCell<Vec<String>>,
}

impl World {
    async fn new() -> Result<Self, Failure> {
        let silent = Arc::<Mutex<Option<Path>>>::default();
        let unreachable = Arc::clone(&silent);
        let store = Memory::default().admitting(move |key, _| {
            let is_silent = unreachable.lock().as_ref().is_some_and(|prefix| key.prefix_matches(prefix));
            (!is_silent).ok_or_else(|| Error::Generic { store: "memory", source: "nobody answers".into() })
        });
        let [studio, shop] = ["studio", "shop"].map(|environment| key().map(|key| participant(&store, environment, Some(key))));
        let world = Self {
            store,
            silent,
            studio: studio?,
            shop: shop?,
            lent: RefCell::new(Declaration { scope: Scope::everything(), .. }),
            ledger: RefCell::default(),
            logins: RefCell::default(),
            wanted: RefCell::default(),
            running: RefCell::default(),
            retained: RefCell::default(),
            lost: RefCell::default(),
        };
        world.offer(Access::Read, true);
        world.place("one", true);
        world.apply(&world.studio).await?;
        world.want("api", Some(world.offered().await?));
        Ok(world)
    }

    async fn serving() -> Result<Self, Failure> {
        let world = Self::new().await?;
        world.assert_settles("at first").await?;
        Ok(world)
    }

    // --- [DECLARATIONS]

    fn offer(&self, terms: Access, to_shop: bool) {
        let consumers = iter::once("staging").chain(to_shop.then_some("shop")).map(ToOwned::to_owned).collect();
        self.lent.borrow_mut().offers = vec![Offer { object: DATABASE.to_owned(), terms, consumers }];
    }

    fn place(&self, server: &str, is_observed: bool) {
        let home = Home { server: server.to_owned(), supply: is_observed.then(|| Database::on(server, &["a"])) };
        self.lent.borrow_mut().homes = BTreeMap::from([(DATABASE.to_owned(), home)]);
    }

    fn want(&self, program: &str, contract: Option<ContractId<String>>) {
        let mut wanted = self.wanted.borrow_mut();
        drop(wanted.remove(program));
        wanted.extend(contract.map(|contract| (program.to_owned(), contract)));
    }

    fn rotate(&self, rotation: Uuid) {
        let ledger = self.ledger.take().rotate(&DATABASE.to_owned(), rotation);
        *self.ledger.borrow_mut() = ledger;
    }

    fn revoke(&self) -> Result<(), Failure> {
        let ledger = self.ledger.take().revoke(&DATABASE.to_owned(), &"shop".to_owned()).ok_or(Absence::Ungranted)?;
        *self.ledger.borrow_mut() = ledger;
        self.running.borrow_mut().clear();
        Ok(())
    }

    fn starting(&self) -> Declaration<Databases> {
        let hosts = [("web", HOST), ("gateway", GATEWAY)].map(|(target, host)| (target.to_owned(), Some(host.to_owned()))).into();
        let uses = self.wanted.borrow().iter().map(|(program, contract)| ((program.clone(), contract.clone()), used(Some("web"), None))).collect();
        Declaration { scope: Scope::everything(), hosts, uses, .. }
    }

    fn current(&self) -> Declaration<Databases> {
        let (starting, retained, running) = (self.starting(), self.retained.borrow(), self.running.borrow());
        let retained = retained.iter().cloned().map(|key| (key, used(None, Some(BTreeSet::new()))));
        let running = running.iter().map(|(program, (contract, connection))| ((program.clone(), contract.clone()), used(Some("web"), Some([connection.receipt.generation].into()))));
        Declaration { uses: retained.chain(starting.uses).chain(running).collect(), ..starting }
    }

    // --- [COMMANDS]

    async fn apply(&self, studio: &Participant<Databases>) -> Result<(), Failure> {
        let failures = self.reconcile(studio, async |tasks| self.perform(tasks)).await?;
        failures.into_iter().next().map_or(Ok(()), Err)
    }

    async fn apply_without_answers(&self, from: &str) -> Result<(), Failure> {
        *self.silent.lock() = Some(Path::from(from));
        let applied = self.apply(&self.studio).await;
        *self.silent.lock() = None;
        applied
    }

    async fn reconcile(&self, studio: &Participant<Databases>, perform: impl AsyncFnOnce(Vec<Task<Databases>>) -> Vec<Result<Task<Databases>, Failure>>) -> Result<Vec<Failure>, Failure> {
        let (ledger, lent) = (self.ledger.borrow().clone(), self.lent.borrow().clone());
        let save = async |ledger: &Ledger<Databases>| {
            *self.ledger.borrow_mut() = ledger.clone();
            Ok::<_, Failure>(())
        };
        Ok(studio.reconcile(ledger, &lent, save, perform).await?.1)
    }

    fn perform(&self, tasks: Vec<Task<Databases>>) -> Vec<Result<Task<Databases>, Failure>> {
        for task in &tasks {
            match &task.effect {
                Effect::Issue(connections) => drop(self.logins.borrow_mut().insert(task.generation, (task.server.clone(), *connections))),
                Effect::End => {
                    drop(self.logins.borrow_mut().remove(&task.generation));
                    let users = self.running.borrow().iter().filter(|(_, (_, connection))| connection.receipt.generation == task.generation).map(|(program, _)| program.clone()).collect::<Vec<_>>();
                    self.lost.borrow_mut().extend(users);
                }
            }
        }
        tasks.into_iter().map(Ok).collect()
    }

    async fn deploy(&self, shop: &Participant<Databases>) -> Result<BTreeMap<String, Absence>, Failure> {
        let refused = self.start(shop).await?;
        shop.publish(&self.current()).await?;
        Ok(refused)
    }

    async fn start(&self, shop: &Participant<Databases>) -> Result<BTreeMap<String, Absence>, Failure> {
        let (announcement, wanted) = (shop.begin(&self.starting()).await?, self.wanted.borrow().clone());
        self.running.borrow_mut().retain(|program, _| wanted.contains_key(program));
        let mut refused = BTreeMap::new();
        for (program, contract) in wanted {
            let is_lost = match announcement.supply(&program, &contract).await {
                Ok(connection) => {
                    let is_served = self.logins.borrow().get(&connection.receipt.generation).is_some_and(|(server, _)| connection.supply.url == Database::on(server, &[]).url);
                    drop(self.running.borrow_mut().insert(program.clone(), (contract, connection)));
                    !is_served
                }
                Err(absence) => {
                    let is_running = self.running.borrow().get(&program).is_some_and(|(current, _)| *current == contract);
                    let is_answered = !matches!(absence, Absence::Unread(_));
                    refused.insert(program.clone(), absence);
                    is_running && is_answered
                }
            };
            self.lost.borrow_mut().extend(is_lost.then_some(program));
        }
        Ok(refused)
    }

    async fn take(&self, step: Step, contract: &ContractId<String>) -> Result<(), Failure> {
        let refuse = async |tasks: Vec<Task<Databases>>| tasks.into_iter().map(|_| Err(Failure::Absence(Absence::Unissued))).collect::<Vec<_>>();
        match step {
            Step::Apply => self.apply(&self.studio).await?,
            Step::RefusedApply => drop(self.reconcile(&self.studio, refuse).await?),
            Step::UnreadApply(from) => drop(self.apply_without_answers(from).await),
            Step::InterruptedApply(polls) => drop(cancel_after(polls, self.apply(&self.studio)).await),
            Step::Deploy => drop(self.deploy(&self.shop).await?),
            Step::Start => drop(self.start(&self.shop).await?),
            Step::InterruptedDeployment(polls) => drop(cancel_after(polls, self.deploy(&self.shop)).await),
            Step::Rotate => self.rotate(Uuid::new_v4()),
            Step::Move(server, is_observed) => self.place(server, is_observed),
            Step::Offer(to_shop) => self.offer(Access::Read, to_shop),
            Step::Want(program, is_wanted) => self.want(program, is_wanted.then(|| contract.clone())),
        }
        Ok(())
    }

    // --- [OBSERVATIONS]

    async fn read(&self, shop: &Participant<Databases>) -> Reading<Databases> { shop.read([self.studio.environment.clone()]).await }

    async fn offered(&self) -> Result<ContractId<String>, Failure> {
        let (reading, producer) = (self.read(&self.shop).await, self.studio.environment.clone());
        let offered = reading.contracts(&producer)?.find(|(_, contract)| contract.object == DATABASE && contract.permit == Permit::Offered).map(|(revision, _)| revision);
        Ok(ContractId { producer, revision: offered.ok_or(Absence::Ungranted)? })
    }

    async fn import(&self, program: &str, contract: &ContractId<String>) -> Result<Receipt, Absence> {
        self.read(&self.shop).await.import(&program.to_owned(), contract).map(|connection| connection.receipt)
    }

    fn contract(&self) -> Result<ContractId<String>, Failure> { Ok(self.wanted.borrow().get("api").cloned().ok_or(Absence::Ungranted)?) }
    fn issued(&self) -> BTreeSet<Uuid> { self.logins.borrow().keys().copied().collect() }
    fn taken(&self) -> BTreeSet<Uuid> { self.running.borrow().values().map(|(_, connection)| connection.receipt.generation).collect() }
    fn sources(&self) -> Vec<(String, String)> { self.leases(|consumer, lease| lease.sources().map(|(_, host)| (consumer.clone(), host.clone())).collect()) }
    fn holders(&self, generation: Uuid) -> Vec<String> { self.leases(|_, lease| lease.holders(generation).map(|(_, host)| host.clone()).collect()) }
    fn leases<T>(&self, read: impl Fn(&String, &Lease<Databases>) -> Vec<T>) -> Vec<T> { self.ledger.borrow().leases().flat_map(|(_, consumer, lease)| read(consumer, lease)).collect() }

    async fn assert_settles(&self, context: impl Display) -> Result<(), Failure> {
        let is_reconciled = async || {
            let (ledger, lent) = (self.ledger.borrow().clone(), self.lent.borrow().clone());
            self.studio.is_reconciled(&ledger, &lent).await
        };
        let apply = async || if is_reconciled().await? { Ok(()) } else { self.apply(&self.studio).await };
        apply().await?;
        for _ in 0..2 {
            self.deploy(&self.shop).await?;
            apply().await?;
        }
        assert!(is_reconciled().await?, "{context}: the producer never comes to rest");
        let (issued, taken, running, wanted) = (self.issued(), self.taken(), self.running.borrow(), self.wanted.borrow());
        assert_eq!((self.lost.take(), &issued), (vec![], &taken), "{context}: programs without a login, and logins on the servers beside those in use");
        assert_eq!(running.keys().collect::<Vec<_>>(), wanted.keys().collect::<Vec<_>>(), "{context}: programs that run");
        let connections = self.logins.borrow().values().map(|(_, connections)| *connections).sum::<Saturating<u32>>();
        assert_eq!(connections, running.values().map(|_| CONNECTIONS).sum::<Saturating<u32>>(), "{context}: connections the servers admit");
        let home = self.lent.borrow().homes.get(DATABASE).map(|home| home.server.clone());
        assert!(self.logins.borrow().values().all(|(server, _)| Some(server) == home.as_ref()), "{context}: a login stays on a server that the database left");
        let paths = taken.iter().map(|_| ("shop".to_owned(), HOST.to_owned())).collect::<Vec<_>>();
        assert_eq!((self.sources(), self.leases(|_, lease| vec![lease.holds_former()]).contains(&true)), (paths, false), "{context}: paths, and a consumer that holds a former login");
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn used(target: Option<&str>, taken: Option<BTreeSet<Uuid>>) -> Use<Databases> {
    Use { on: target.map(ToOwned::to_owned).into_iter().collect(), demand: target.map_or_default(|_| CONNECTIONS), taken, yields: false }
}

fn participant(store: &Memory, environment: &str, key: Option<Arc<StateKey>>) -> Participant<Databases> {
    let readers = key.as_ref().map(|key| key.readers().clone());
    Participant { environment: environment.to_owned(), readers, exchange: Partition { store: Arc::new(store.clone()), root: Path::from("exchange"), key, .. }, renames: Arc::new(String::clone) }
}

fn behind(environment: &Participant<Databases>, memory: &Memory, point: &Arc<Failpoint>) -> Participant<Databases> {
    Participant { exchange: Partition { store: Arc::new(memory.behind(point)), ..environment.exchange.clone() }, ..environment.clone() }
}

fn renamed(environment: &Participant<Databases>, former: &'static str, current: &'static str) -> Participant<Databases> {
    let rename = move |address: &String| match address.as_str() {
        name if name == former => current.to_owned(),
        name => name.to_owned(),
    };
    Participant { renames: Arc::new(rename), ..environment.clone() }
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        4 => Just(Step::Apply),
        1 => Just(Step::RefusedApply),
        1 => select(vec![SHOP, ""]).prop_map(Step::UnreadApply),
        1 => (0_usize..40).prop_map(Step::InterruptedApply),
        3 => Just(Step::Deploy),
        2 => Just(Step::Start),
        1 => (0_usize..40).prop_map(Step::InterruptedDeployment),
        1 => Just(Step::Rotate),
        1 => (select(vec!["one", "two"]), any::<bool>()).prop_map(|(server, is_observed)| Step::Move(server, is_observed)),
        1 => any::<bool>().prop_map(Step::Offer),
        1 => (select(vec!["api", "worker"]), any::<bool>()).prop_map(|(program, is_wanted)| Step::Want(program, is_wanted)),
    ];
    vec(step, 1..24)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [USES]

#[tokio::test]
async fn a_first_use_needs_one_pass_of_each_side() -> Result<(), Failure> {
    let world = World::new().await?;
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Unissued));
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]), "no login and no path before the producer knows of a use");
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None);
    world.assert_settles("after its first use").await?;
    world.want("api", None);
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]), "after its last use");
    Ok(())
}

#[property_test]
fn a_running_program_keeps_its_login_through_any_story(#[strategy = steps()] steps: Vec<Step>) {
    block_on_paused(async {
        let world = World::serving().await?;
        let contract = world.contract()?;
        for step in steps {
            world.take(step, &contract).await?;
        }
        world.offer(Access::Read, true);
        world.place("two", true);
        world.assert_settles("at last").await
    })??;
}

#[rstest]
#[tokio::test]
async fn an_environment_killed_at_any_request_loses_no_login_and_sees_what_is_left_to_do(
    #[values(Side::Producer, Side::Consumer)] side: Side,
    #[values(&["api", "worker"], &[])] programs: &[&str],
    #[values(Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<Failure>> {
    sweep(fault, 1, async |point| {
        let world = World::serving().await?;
        let contract = world.contract()?;
        for program in ["api", "worker"] {
            world.want(program, programs.contains(&program).then(|| contract.clone()));
        }
        world.rotate(Uuid::new_v4());
        match side {
            Side::Producer => {
                world.deploy(&world.shop).await?;
                drop(point.run(world.apply(&behind(&world.studio, &world.store, point))).await);
            }
            Side::Consumer => {
                world.apply(&world.studio).await?;
                drop(point.run(world.deploy(&behind(&world.shop, &world.store, point))).await);
            }
        }
        world.assert_settles(point).await
    })
    .await
}

#[property_test]
fn a_login_never_ends_between_its_announcement_and_the_start(schedule: Schedule) {
    let lost = block_on_paused(async {
        let world = World::serving().await?;
        world.rotate(Uuid::new_v4());
        let applying = async || {
            world.apply(&world.studio).await?;
            world.apply(&world.studio).await
        };
        let deploying = async || {
            world.deploy(&world.shop).await?;
            world.deploy(&world.shop).await.map(drop)
        };
        schedule.run([applying().boxed_local(), deploying().boxed_local()]).await.into_iter().collect::<Result<(), Failure>>()?;
        Ok::<_, Failure>(world.lost.take())
    })??;
    prop_assert_eq!(lost, Vec::<String>::new());
}

#[tokio::test]
async fn a_partial_deployment_keeps_what_the_others_published_and_performs_none_of_their_work() -> Result<(), Failure> {
    let world = World::serving().await?;
    world.rotate(Uuid::new_v4());
    let offers = vec![Offer { object: "reports".to_owned(), terms: Access::Read, consumers: BTreeSet::from(["shop".to_owned()]) }];
    let database = world.lent.replace(Declaration { scope: Scope::write(["reports"]), offers, .. });
    world.apply(&world.studio).await?;
    let objects = world.read(&world.shop).await.contracts(&world.studio.environment)?.map(|(_, contract)| contract.object.clone()).collect::<BTreeSet<_>>();
    assert_eq!((objects, world.issued()), ([DATABASE, "reports"].map(ToOwned::to_owned).into(), world.taken()), "the next login of the database is no work of this deployment");

    for program in ["backup", "worker"] {
        world.want(program, Some(world.contract()?));
    }
    let [backup, worker] = ["backup", "worker"].map(|program| Declaration { scope: Scope::write([program]), ..world.starting() });
    let (first, second) = tokio::join!(world.shop.publish(&backup), world.shop.publish(&worker));
    first.and(second)?;
    world.lent.replace(database);
    world.apply(&world.studio).await?;
    let programs = world.leases(|_, lease| lease.uses.keys().cloned().collect());
    assert_eq!(programs, ["api", "backup", "worker"], "two deployments of one program each, side by side");
    world.assert_settles("after a deployment of one program alone").await
}

#[tokio::test]
async fn an_environment_that_lends_keeps_what_it_borrows() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (save, perform) = (async |_: &Ledger<Databases>| Ok::<_, Failure>(()), async |tasks: Vec<Task<Databases>>| world.perform(tasks));
    world.shop.reconcile(Ledger::default(), &world.current(), save, perform).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.lost.take(), world.issued()), (vec![], world.taken()));
    Ok(())
}

#[tokio::test]
async fn a_path_leads_to_each_login_from_the_hosts_of_programs_that_hold_it_or_are_starting() -> Result<(), Failure> {
    let world = World::serving().await?;
    let hosts = || world.leases(|_, lease| lease.hosts.keys().cloned().collect());
    assert_eq!(hosts(), ["gateway", "web"], "every host can stand on the way");
    world.shop.publish(&Declaration { hosts: BTreeMap::new(), ..world.current() }).await?;
    world.apply(&world.studio).await?;
    assert_eq!((hosts(), world.sources()), (vec!["web".to_owned()], vec![("shop".to_owned(), HOST.to_owned())]), "both hosts left the declaration, and a program runs on one");

    let (contract, former) = (world.contract()?, world.import("api", &world.contract()?).await?.generation);
    world.place("two", true);
    world.apply(&world.studio).await?;
    let next = world.import("api", &contract).await?.generation;
    assert_eq!((world.holders(former), world.holders(next)), (vec![HOST.to_owned()], vec![]), "nobody took the next login yet");
    let worker = Use { on: BTreeSet::from(["gateway".to_owned()]), ..used(None, None) };
    world.shop.publish(&Declaration { scope: Scope::write(["worker"]), uses: BTreeMap::from([(("worker".to_owned(), contract), worker)]), ..world.starting() }).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.holders(former), world.holders(next)), ([GATEWAY, HOST].map(ToOwned::to_owned).into(), vec![GATEWAY.to_owned()]), "a program without a login can start with either");
    world.assert_settles("once its programs took the next login").await
}

// --- [REVOCATION]

#[tokio::test]
async fn revoked_access_waits_for_nobody_and_stops_the_next_start_until_it_is_granted_anew() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, announcement) = (world.contract()?, world.shop.begin(&world.starting()).await?);
    assert_matches!(world.ledger.borrow().clone().revoke(&DATABASE.to_owned(), &"shpo".to_owned()), None, "nobody has that name");
    world.revoke()?;
    assert_matches!(world.apply_without_answers("").await, Err(Failure::State(_)));
    assert_eq!(world.issued().len(), 0, "its login, while the exchange itself is away");
    world.apply_without_answers(SHOP).await?;
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]), "login and path, while the consumer does not answer");
    assert_matches!(announcement.supply(&"api".to_owned(), &contract).await, Err(Absence::Revoked), "a deployment under way");
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Revoked), "while the definition still offers it");
    world.offer(Access::Write, true);
    world.apply(&world.studio).await?;
    assert_matches!(world.import("api", &contract).await, Err(Absence::Revoked), "with other terms");
    assert_eq!(world.issued().len(), 0);
    world.offer(Access::Read, false);
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Ungranted));
    world.offer(Access::Read, true);
    world.assert_settles("granted anew").await
}

#[tokio::test]
async fn a_revocation_taken_back_gives_the_next_login_at_the_present_terms_alone() -> Result<(), Failure> {
    let world = World::serving().await?;
    let former = world.contract()?;
    world.offer(Access::Write, true);
    world.apply(&world.studio).await?;
    let (current, ended) = (world.offered().await?, world.issued());
    world.revoke()?;
    world.apply(&world.studio).await?;
    let restore = |consumer: &str| world.ledger.borrow().clone().restore(&DATABASE.to_owned(), &consumer.to_owned(), |terms| *terms == Access::Write);
    assert_matches!(restore("staging"), None, "nobody revoked its access");
    let restored = restore("shop").ok_or(Absence::Ungranted)?;
    world.ledger.replace(restored);
    world.apply(&world.studio).await?;
    assert_matches!(world.import("api", &former).await, Err(Absence::Ungranted), "the revision it had before the terms changed");
    assert_eq!(world.issued(), BTreeSet::new(), "logins, before a program asks for the present revision");
    world.want("api", Some(current));
    world.assert_settles("at the present terms").await?;
    assert!(world.taken().is_disjoint(&ended), "a login that ended works again");
    Ok(())
}

// --- [CONTRACTS]

#[tokio::test]
async fn a_renamed_object_and_a_renamed_program_keep_their_login() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, issued) = (world.contract()?, world.issued());
    let (studio, shop) = (renamed(&world.studio, DATABASE, "orders"), renamed(&world.shop, "api", "web-api"));
    let leases = world.ledger.take().leases.into_iter().map(|((_, revision, consumer), lease)| (("orders".to_owned(), revision, consumer), lease)).collect();
    world.ledger.replace(Ledger { leases });
    let homes = world.lent.borrow().homes.values().cloned().map(|home| ("orders".to_owned(), home)).collect();
    world.lent.replace(Declaration { scope: Scope::write(["orders"]), homes, .. });
    world.apply(&studio).await?;

    let using = |taken| Declaration { scope: Scope::write(["web-api"]), uses: BTreeMap::from([(("web-api".to_owned(), contract.clone()), used(Some("web"), taken))]), .. };
    let announcement = shop.begin(&using(None)).await?;
    assert_eq!(announcement.contracts(&world.studio.environment)?.map(|(_, contract)| contract.object.as_str()).collect::<Vec<_>>(), ["orders"]);
    assert_matches!(announcement.supply(&"web-api".to_owned(), &contract).await, Ok(_), "it used the withdrawn contract before, under its former name");
    shop.publish(&using(Some(issued.clone()))).await?;
    world.apply(&studio).await?;
    let programs = world.leases(|_, lease| lease.uses.keys().cloned().collect());
    assert_eq!((programs, world.issued()), (vec!["web-api".to_owned()], issued), "a deployment of that program alone");
    Ok(())
}

#[tokio::test]
async fn an_object_offered_on_two_terms_names_both() -> Result<(), Failure> {
    let world = World::new().await?;
    let offers = [Access::Read, Access::Write].map(|terms| Offer { object: DATABASE.to_owned(), terms, consumers: BTreeSet::from(["shop".to_owned()]) });
    world.lent.borrow_mut().offers = offers.into();
    world.apply(&world.studio).await?;
    let reading = world.read(&world.shop).await;
    let terms = reading.contracts(&world.studio.environment)?.filter(|(_, contract)| contract.object == DATABASE && contract.permit == Permit::Offered).map(|(_, contract)| contract.terms);
    assert_eq!(terms.collect::<BTreeSet<_>>(), BTreeSet::from([Access::Read, Access::Write]));
    Ok(())
}

#[tokio::test]
async fn a_release_kept_for_a_rollback_holds_its_older_revision() -> Result<(), Failure> {
    let world = World::serving().await?;
    let former = world.contract()?;
    world.offer(Access::Write, true);
    world.apply(&world.studio).await?;
    let current = world.offered().await?;
    assert_matches!(world.import("api", &former).await, Ok(_), "it uses that revision");
    assert_matches!(world.import("worker", &former).await, Err(Absence::Superseded { revision }) if revision == current.revision, "nobody else starts to");

    world.retained.borrow_mut().insert(("api".to_owned(), former.clone()));
    world.want("api", Some(current));
    for _ in 0..2 {
        world.deploy(&world.shop).await?;
        world.apply(&world.studio).await?;
    }
    assert_eq!(world.issued().len(), 2, "one login per revision");
    world.want("api", Some(former));
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None, "the rollback");
    world.revoke()?;
    world.apply(&world.studio).await?;
    assert_eq!(world.issued().len(), 0, "a revocation ends the logins of both");
    Ok(())
}

#[tokio::test]
async fn a_lease_keeps_the_time_since_which_nobody_uses_it() -> Result<(), Failure> {
    let world = World::serving().await?;
    let unused = || world.leases(|consumer, lease| (consumer == "shop").then_some(lease.unused).into_iter().collect());
    assert_eq!(unused(), [None], "while a program uses the object");
    world.want("api", None);
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    let since = unused();
    assert_matches!(since.as_slice(), [Some(_)], "after its last program let go");
    world.apply(&world.studio).await?;
    assert_eq!(unused(), since, "after one more apply");
    Ok(())
}

// --- [LOGINS]

#[tokio::test]
async fn a_rotation_asked_for_twice_issues_one_login() -> Result<(), Failure> {
    let (world, rotation) = (World::serving().await?, Uuid::new_v4());
    for _ in 0..2 {
        world.rotate(rotation);
        world.apply(&world.studio).await?;
        assert_eq!(world.issued().len(), 2, "the next login beside the present one");
    }
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None, "with the next login");
    world.rotate(rotation);
    world.assert_settles("asked for once more after its end").await?;
    let issued = world.issued();
    world.rotate(rotation);
    world.apply(&world.studio).await?;
    assert_eq!(world.issued(), issued, "a rotation that is over");
    Ok(())
}

#[tokio::test]
async fn another_member_reaches_the_consumer_without_a_release() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, receipt, announcement) = (world.contract()?, world.import("api", &world.contract()?).await?, world.shop.begin(&world.starting()).await?);
    world.studio.resupply(|_, _| Some(Database::on("one", &["a", "b"]))).await?;
    let supplied = announcement.supply(&"api".to_owned(), &contract).await?;
    assert_eq!((supplied.supply.members.len(), &supplied.receipt), (2, &receipt), "also in a deployment under way");
    world.studio.resupply(|_, _| Some(Database::on("elsewhere", &["a"]))).await?;
    let moved = world.import("api", &contract).await?;
    assert_eq!((moved.generation, moved.supply == receipt.supply), (receipt.generation, false), "another address is a reason to release");
    Ok(())
}

#[tokio::test]
async fn only_the_readers_of_the_consumer_open_a_login() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, api, bob) = (world.contract()?, "api".to_owned(), key()?);
    let shop = |key: &Arc<StateKey>| Participant { exchange: Partition { key: Some(Arc::clone(key)), ..world.shop.exchange.clone() }, ..world.shop.clone() };
    let shared = shop(&bob);
    let studio = world.studio.exchange.key.as_ref().map(shop);
    for stranger in studio.iter().chain([&shared]) {
        assert_matches!(world.read(stranger).await.import(&api, &contract), Err(Absence::Unread(failure)) if matches!(*failure, StateFailure::Key(_)));
    }

    let readers = world.shop.readers.as_ref().map(|readers| readers | bob.readers());
    Participant { readers, ..world.shop.clone() }.publish(&world.current()).await?;
    let former = world.issued();
    world.apply(&world.studio).await?;
    assert_eq!(world.issued(), former, "a new reader changes no login");
    assert_eq!(BTreeSet::from([world.read(&shared).await.import(&api, &contract)?.receipt.generation]), former);

    let left = Participant { readers: Some(bob.readers().clone()), ..shared };
    for _ in 0..2 {
        world.deploy(&left).await?;
        world.apply(&world.studio).await?;
    }
    assert_eq!((world.issued(), world.issued().is_disjoint(&former)), (world.taken(), true), "whoever left still knows the former login");
    Ok(())
}

#[tokio::test]
async fn an_environment_without_a_key_gets_no_login_in_plain_text() -> Result<(), Failure> {
    let world = World::new().await?;
    let plain = participant(&world.store, "shop", None);
    world.deploy(&plain).await?;
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&plain).await?.get("api"), Some(Absence::Unsealed));
    assert_eq!(world.issued().len(), 0);
    Ok(())
}

#[tokio::test]
async fn a_producer_that_does_not_answer_keeps_its_consumer_running() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, announcement) = (world.contract()?, world.shop.begin(&world.starting()).await?);
    *world.silent.lock() = Some(Path::from(STUDIO));
    assert_matches!(announcement.supply(&"api".to_owned(), &contract).await, Ok(_), "a login the producer confirmed before");
    assert_matches!(announcement.supply(&"worker".to_owned(), &contract).await, Err(Absence::Unannounced), "a program nobody announced");
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Unread(_)), "a new deployment");
    *world.silent.lock() = None;
    world.assert_settles("once it answers again").await?;
    world.store.remove(&Path::from(STUDIO).join("head")).await.map_err(StateFailure::from)?;
    assert_matches!(announcement.supply(&"api".to_owned(), &contract).await, Err(Absence::Ungranted), "a producer that publishes nothing any more");
    Ok(())
}
