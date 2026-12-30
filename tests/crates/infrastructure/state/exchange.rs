use core::assert_matches;
use core::cell::RefCell;
use core::iter;
use core::num::Saturating;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::FutureExt;
use object_store::{Error, Result as Answered, UpdateVersion, path::Path};
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof};
use proptest::property_test;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_faults::{Failpoint, Fault, Schedule, SweepError, block_on_paused, cancel_after, sweep};
use zirbana_state::exchange::{
    Absence, Announcement, Borrowing, Connection, ContractId, Effect, Exchange, Grant, Holding, Home, Import, Lease, Ledger, Lending, Offer, Participant, Reading, Receipt, Refusal, Task, Use,
};
use zirbana_state::{Partition, Scope, StateFailure, StateKey, Store, records::Fingerprint, store::Stored};
use zirbana_state_tests::Memory;

use crate::key;

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "db";
const HOST: &str = "10.0.0.7";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

#[derive(Debug, Clone, PartialEq)]
struct Databases;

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

impl Exchange for Databases {
    type Terms = Access;
    type Supply = Database;
    type Credential = String;

    fn draw(server: &String, terms: &Access, generation: Uuid) -> String { format!("{terms:?} on {server} as {generation}") }

    fn fingerprint(supply: &Database) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&supply.url) }
}

// --- [STORES]

#[derive(Debug, Clone, derive_more::Display)]
#[display("a store with outages")]
struct Unreliable {
    memory: Memory,
    silent: Arc<Mutex<Option<Path>>>,
}

impl Unreliable {
    fn answer(&self, key: &Path) -> Answered<&Memory> {
        let is_silent = self.silent.lock().as_ref().is_some_and(|prefix| key.prefix_matches(prefix));
        (!is_silent).ok_or_else(|| Error::Generic { store: "memory", source: "nobody answers".into() }).map(|()| &self.memory)
    }
}

#[async_trait]
impl Store for Unreliable {
    async fn read(&self, key: &Path) -> Answered<Option<Stored>> { self.answer(key)?.read(key).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Answered<Option<UpdateVersion>> { self.answer(key)?.write(key, at, bytes).await }

    async fn list(&self, prefix: &Path) -> Answered<Vec<Path>> { self.answer(prefix)?.list(prefix).await }

    async fn remove(&self, key: &Path) -> Answered<()> { self.answer(key)?.remove(key).await }
}

// --- [ENVIRONMENTS]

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
    Deploy,
    InterruptedApply(usize),
    InterruptedDeployment(usize),
    Rotate,
    Move(&'static str),
    Offer(bool),
    Want(&'static str, bool),
}

struct World {
    store: Unreliable,
    studio: Participant<Databases>,
    shop: Participant<Databases>,
    lent: RefCell<Lending<Databases>>,
    ledger: RefCell<Ledger<Databases>>,
    logins: RefCell<BTreeMap<Uuid, (String, Saturating<u32>)>>,
    wanted: RefCell<BTreeMap<String, ContractId<String>>>,
    running: RefCell<BTreeMap<String, (ContractId<String>, Connection<Databases>)>>,
    retained: RefCell<BTreeSet<(String, ContractId<String>)>>,
    lost: RefCell<Vec<String>>,
}

impl World {
    async fn new() -> Result<Self, Failure> {
        let store = Unreliable { memory: Memory::default(), silent: Arc::default() };
        let hosts = [("web", HOST), ("gateway", "10.0.0.1")].map(|(target, host)| (target.to_owned(), Some(host.to_owned())));
        let studio = participant(&store, "studio", Some(key()?));
        let shop = Participant { hosts: hosts.into(), ..participant(&store, "shop", Some(key()?)) };
        let world = Self {
            store,
            studio,
            shop,
            lent: RefCell::new(Lending { scope: Scope::everything(), offers: Vec::new(), homes: BTreeMap::new() }),
            ledger: RefCell::default(),
            logins: RefCell::default(),
            wanted: RefCell::default(),
            running: RefCell::default(),
            retained: RefCell::default(),
            lost: RefCell::default(),
        };
        world.offer(Access::Read, true);
        world.place("one");
        world.apply(&world.studio).await?;
        world.want("api", Some(world.offered().await?));
        Ok(world)
    }

    async fn serving() -> Result<Self, Failure> {
        let world = Self::new().await?;
        world.deploy(&world.shop).await?;
        world.apply(&world.studio).await?;
        let refused = world.deploy(&world.shop).await?;
        assert_matches!(refused.first_key_value(), None, "{refused:?}");
        Ok(world)
    }

    // --- [DECLARATIONS]

    fn offer(&self, terms: Access, to_shop: bool) {
        let consumers = iter::once("staging").chain(to_shop.then_some("shop")).map(ToOwned::to_owned).collect();
        self.lent.borrow_mut().offers = vec![Offer { object: DATABASE.to_owned(), terms, consumers }];
    }

    fn place(&self, server: &str) { self.lent.borrow_mut().homes = BTreeMap::from([(DATABASE.to_owned(), Home { server: server.to_owned(), supply: Some(Database::on(server, &["a"])) })]); }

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
        Ok(())
    }

    fn starting(&self) -> Borrowing<Databases> {
        let uses = self.wanted.borrow().iter().map(|(program, contract)| ((program.clone(), contract.clone()), used(Some("web"), Holding::Awaited))).collect();
        Borrowing { scope: Scope::everything(), uses }
    }

    fn current(&self) -> Borrowing<Databases> {
        let retained = self.retained.borrow();
        let retained = retained.iter().cloned().map(|key| (key, used(None, Holding::Taken(BTreeSet::new()))));
        let running = self.running.borrow();
        let running = running.iter().map(|(program, (contract, connection))| ((program.clone(), contract.clone()), used(Some("web"), Holding::Taken([connection.receipt.generation].into()))));
        let Borrowing { scope, uses } = self.starting();
        Borrowing { scope, uses: retained.chain(uses).chain(running).collect() }
    }

    // --- [COMMANDS]

    async fn apply(&self, studio: &Participant<Databases>) -> Result<(), Failure> {
        let failures = self.reconcile(studio, async |tasks| self.perform(tasks)).await?;
        failures.into_iter().next().map_or(Ok(()), Err)
    }

    async fn reconcile(&self, studio: &Participant<Databases>, perform: impl AsyncFnOnce(Vec<Task<Databases>>) -> Vec<Result<Task<Databases>, Failure>>) -> Result<Vec<Failure>, Failure> {
        let (ledger, lent) = (self.ledger.borrow().clone(), self.lent.borrow().clone());
        let save = async |ledger: &Ledger<Databases>| {
            *self.ledger.borrow_mut() = ledger.clone();
            Ok::<_, Failure>(())
        };
        Ok(studio.reconcile(ledger, &lent, save, perform).await?.1)
    }

    async fn is_reconciled(&self) -> Result<bool, Failure> {
        let (ledger, lent) = (self.ledger.borrow().clone(), self.lent.borrow().clone());
        Ok(self.studio.is_reconciled(&ledger, &lent).await?)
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

    async fn begin(&self, shop: &Participant<Databases>) -> Result<Announcement<Databases>, Failure> { Ok(shop.begin(&self.starting()).await?) }

    async fn deploy(&self, shop: &Participant<Databases>) -> Result<BTreeMap<String, Absence>, Failure> {
        let announcement = self.begin(shop).await?;
        let wanted = self.wanted.borrow().clone();
        self.running.borrow_mut().retain(|program, _| wanted.contains_key(program));
        let mut refused = BTreeMap::new();
        for (program, contract) in &wanted {
            refused.extend(self.start(&announcement, program, contract).await.err().map(|Refusal { absence, .. }| (program.clone(), absence)));
        }
        shop.publish(&self.current()).await?;
        Ok(refused)
    }

    async fn start(&self, announcement: &Announcement<Databases>, program: &str, contract: &ContractId<String>) -> Result<(), Refusal<String>> {
        for (contract, connection) in announcement.supply(&program.to_owned(), [contract]).await? {
            let is_served = self.logins.borrow().get(&connection.receipt.generation).is_some_and(|(server, _)| connection.supply.url == Database::on(server, &[]).url);
            self.lost.borrow_mut().extend((!is_served).then(|| program.to_owned()));
            drop(self.running.borrow_mut().insert(program.to_owned(), (contract, connection)));
        }
        Ok(())
    }

    // --- [OBSERVATIONS]

    async fn read(&self, shop: &Participant<Databases>) -> Reading<Databases> { shop.read([self.studio.environment.clone()]).await }

    async fn offered(&self) -> Result<ContractId<String>, Failure> {
        let (reading, database) = (self.read(&self.shop).await, DATABASE.to_owned());
        let mut offers = reading.offers(&self.studio.environment, &database)?;
        Ok(offers.next().map(|(contract, _)| contract).ok_or(Absence::Ungranted)?)
    }

    async fn import(&self, program: &str, contract: &ContractId<String>) -> Result<Receipt, Absence> {
        self.read(&self.shop).await.import(&program.to_owned(), contract).map(|Import { receipt, .. }| receipt)
    }

    fn contract(&self) -> Result<ContractId<String>, Failure> { Ok(self.wanted.borrow().get("api").cloned().ok_or(Absence::Ungranted)?) }

    fn issued(&self) -> BTreeSet<Uuid> { self.logins.borrow().keys().copied().collect() }

    fn taken(&self) -> BTreeSet<Uuid> { self.running.borrow().values().map(|(_, connection)| connection.receipt.generation).collect() }

    fn sources(&self) -> Vec<(String, String)> { self.leases(|consumer, lease| lease.sources().map(|(_, host)| (consumer.clone(), host.clone())).collect()) }

    fn holders(&self, generation: Uuid) -> Vec<String> { self.leases(|_, lease| lease.holders(generation).map(|(_, host)| host.clone()).collect()) }

    fn holds_former(&self) -> bool { self.leases(|_, lease| vec![lease.holds_former()]).contains(&true) }

    fn leases<T>(&self, read: impl Fn(&String, &Lease<Databases>) -> Vec<T>) -> Vec<T> {
        self.ledger.borrow().grants.values().flat_map(Grant::leases).flat_map(|(consumer, _, lease)| read(consumer, lease)).collect()
    }

    async fn take(&self, step: Step) -> Result<(), Failure> {
        let contract = self.contract();
        match step {
            Step::Apply => self.apply(&self.studio).await?,
            Step::Deploy => drop(self.deploy(&self.shop).await?),
            Step::InterruptedApply(polls) => drop(cancel_after(polls, self.apply(&self.studio)).await),
            Step::InterruptedDeployment(polls) => drop(cancel_after(polls, self.deploy(&self.shop)).await),
            Step::Rotate => self.rotate(Uuid::new_v4()),
            Step::Move(server) => self.place(server),
            Step::Offer(to_shop) => self.offer(Access::Read, to_shop),
            Step::Want(program, is_wanted) => self.want(program, is_wanted.then_some(contract?)),
        }
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn used(target: Option<&str>, holding: Holding) -> Use<Databases> {
    Use { on: target.map(ToOwned::to_owned).into_iter().collect(), demand: Saturating(target.map_or(0, |_| 2)), holding, yields: false }
}

fn participant(store: &(impl Store + Clone + 'static), environment: &str, key: Option<Arc<StateKey>>) -> Participant<Databases> {
    let readers = key.as_ref().map(|key| key.readers().clone());
    Participant { environment: environment.to_owned(), readers, exchange: Partition { store: Arc::new(store.clone()), root: Path::from("exchange"), key, .. }, .. }
}

fn behind(environment: &Participant<Databases>, memory: &Memory, point: &Arc<Failpoint>) -> Participant<Databases> {
    Participant { exchange: Partition { store: Arc::new(memory.behind(point)), ..environment.exchange.clone() }, ..environment.clone() }
}

fn renamed(environment: &Participant<Databases>, former: &'static str, current: &'static str) -> Participant<Databases> {
    let rename = move |address: &String| match address.as_str() {
        name if name == former => current.to_owned(),
        name => name.to_owned(),
    };
    Participant { renames: Some(Arc::new(rename)), ..environment.clone() }
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        4 => Just(Step::Apply),
        4 => Just(Step::Deploy),
        2 => (0_usize..60).prop_map(Step::InterruptedApply),
        2 => (0_usize..60).prop_map(Step::InterruptedDeployment),
        1 => Just(Step::Rotate),
        1 => proptest::sample::select(vec!["one", "two"]).prop_map(Step::Move),
        1 => proptest::bool::ANY.prop_map(Step::Offer),
        1 => proptest::bool::ANY.prop_map(|is_wanted| Step::Want("worker", is_wanted)),
    ];
    vec(step, 1..24)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [USES]

#[tokio::test]
async fn a_first_use_needs_one_pass_of_each_side() -> Result<(), Failure> {
    let world = World::new().await?;
    let refused = world.deploy(&world.shop).await?;
    assert_matches!(refused.get("api"), Some(Absence::Unissued));
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]), "no login and no path before the producer knows of a use");
    world.apply(&world.studio).await?;
    let logins = world.logins.borrow().values().cloned().collect::<Vec<_>>();
    assert_eq!((logins, world.sources()), (vec![("one".to_owned(), Saturating(2))], vec![("shop".to_owned(), HOST.to_owned())]), "one login, for the environment that announced a use");
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None);
    assert_eq!(world.taken(), world.issued());
    world.want("api", None);
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]), "after the last use");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_environment_killed_at_any_request_loses_no_login_and_leaves_none(
    #[values(Side::Producer, Side::Consumer)] side: Side,
    #[values(Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<Failure>> {
    sweep(fault, 1, async |point| {
        let world = World::serving().await?;
        world.want("worker", Some(world.contract()?));
        world.rotate(Uuid::new_v4());
        match side {
            Side::Producer => drop(point.run(world.apply(&behind(&world.studio, &world.store.memory, point))).await),
            Side::Consumer => {
                world.apply(&world.studio).await?;
                drop(point.run(world.deploy(&behind(&world.shop, &world.store.memory, point))).await);
            }
        }
        for _ in 0..2 {
            world.apply(&world.studio).await?;
            world.deploy(&world.shop).await?;
        }
        world.apply(&world.studio).await?;
        assert_eq!((world.lost.take(), world.issued()), (vec![], world.taken()), "{point}");
        assert_eq!(world.running.borrow().len(), 2, "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_producer_killed_at_any_request_sees_what_is_left_to_do() -> Result<(), SweepError<Failure>> {
    sweep(Fault::CrashAfter, 1, async |point| {
        let world = World::serving().await?;
        world.want("api", None);
        world.deploy(&world.shop).await?;
        assert!(!world.is_reconciled().await?, "the last use ended");
        drop(point.run(world.apply(&behind(&world.studio, &world.store.memory, point))).await);
        if !world.is_reconciled().await? {
            world.apply(&world.studio).await?;
        }
        assert_eq!((world.is_reconciled().await?, world.issued().len()), (true, 0), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_start_that_nobody_recorded_keeps_its_login() -> Result<(), Failure> {
    let world = World::serving().await?;
    let contract = world.contract()?;
    for _ in 0..3 {
        world.rotate(Uuid::new_v4());
        world.apply(&world.studio).await?;
        let announcement = world.begin(&world.shop).await?;
        world.apply(&world.studio).await?;
        assert_eq!((world.lost.take(), world.taken().is_subset(&world.issued())), (vec![], true), "the deployment before it was killed after the start");
        assert_matches!(world.start(&announcement, "api", &contract).await, Ok(()));
    }
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.lost.take(), world.issued()), (vec![], world.taken()));
    Ok(())
}

#[tokio::test]
async fn a_program_that_never_started_after_its_announcement_lets_go() -> Result<(), Failure> {
    let world = World::serving().await?;
    world.want("worker", Some(world.contract()?));
    drop(world.begin(&world.shop).await?);
    world.offer(Access::Read, false);
    world.apply(&world.studio).await?;
    assert_eq!(world.issued(), world.taken(), "both programs may hold the login");
    for program in ["api", "worker"] {
        world.want(program, None);
    }
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]));
    Ok(())
}

#[tokio::test]
async fn an_environment_that_lends_keeps_what_it_borrows() -> Result<(), Failure> {
    let world = World::serving().await?;
    let nothing = Lending { scope: Scope::everything(), offers: Vec::new(), homes: BTreeMap::new() };
    let (save, perform) = (async |_: &Ledger<Databases>| Ok::<_, Failure>(()), async |tasks: Vec<Task<Databases>>| world.perform(tasks));
    world.shop.reconcile(Ledger::default(), &nothing, save, perform).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.lost.take(), world.issued()), (vec![], world.taken()));
    Ok(())
}

#[tokio::test]
async fn a_path_stays_open_while_a_program_uses_it() -> Result<(), Failure> {
    let world = World::serving().await?;
    let hosts = world.leases(|_, lease| lease.hosts.keys().cloned().collect());
    assert_eq!((hosts, world.sources()), (vec!["gateway".to_owned(), "web".to_owned()], vec![("shop".to_owned(), HOST.to_owned())]), "every host can stand on the way, and programs run on one");
    let retired = Participant { hosts: BTreeMap::new(), ..world.shop.clone() };
    retired.publish(&world.current()).await?;
    world.apply(&world.studio).await?;
    let hosts = world.leases(|_, lease| lease.hosts.keys().cloned().collect());
    assert_eq!((hosts, world.sources()), (vec!["web".to_owned()], vec![("shop".to_owned(), HOST.to_owned())]), "after both left the declaration");
    Ok(())
}

#[tokio::test]
async fn the_demand_of_a_consumer_never_stops_its_producer() -> Result<(), Failure> {
    let (world, everything) = (World::serving().await?, Saturating(u32::MAX));
    let uses = ["api", "worker"].map(|program| Ok(((program.to_owned(), world.contract()?), Use { demand: everything, ..used(Some("web"), Holding::Awaited) })));
    let uses = uses.into_iter().collect::<Result<_, Failure>>()?;
    world.shop.begin(&Borrowing { scope: Scope::everything(), uses }).await?;
    world.apply(&world.studio).await?;
    assert_eq!(world.logins.borrow().values().cloned().collect::<Vec<_>>(), [("one".to_owned(), everything)]);
    Ok(())
}

#[property_test]
fn a_running_program_keeps_its_login_through_any_story(#[strategy = steps()] steps: Vec<Step>) {
    let (lost, issued, taken) = block_on_paused(async {
        let world = World::serving().await?;
        for step in steps {
            world.take(step).await?;
        }
        world.offer(Access::Read, true);
        for _ in 0..3 {
            world.apply(&world.studio).await?;
            world.deploy(&world.shop).await?;
        }
        world.apply(&world.studio).await?;
        Ok::<_, Failure>((world.lost.take(), world.issued(), world.taken()))
    })??;
    prop_assert_eq!(lost, Vec::<String>::new());
    prop_assert_eq!(issued, taken, "logins on the servers and those of running programs");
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

#[property_test]
fn deployments_beside_each_other_keep_what_the_others_published(schedule: Schedule) {
    let (objects, programs, foreign) = block_on_paused(async {
        let world = World::serving().await?;
        world.rotate(Uuid::new_v4());
        let (contract, ledger, foreign) = (world.contract()?, world.ledger.borrow().clone(), RefCell::new(Vec::new()));
        let database = Lending { scope: Scope::write([DATABASE]), ..world.lent.borrow().clone() };
        let offers = vec![Offer { object: "reports".to_owned(), terms: Access::Read, consumers: BTreeSet::from(["shop".to_owned()]) }];
        let reports = Lending { scope: Scope::write(["reports"]), offers, homes: BTreeMap::new() };
        let api = Borrowing { scope: Scope::write(["api"]), ..world.starting() };
        world.want("worker", Some(contract));
        let worker = Borrowing { scope: Scope::write(["worker"]), ..world.starting() };

        let lend = async |ledger: Ledger<Databases>, lent: &Lending<Databases>| {
            let perform = async |tasks: Vec<Task<Databases>>| {
                foreign.borrow_mut().extend(tasks.iter().filter(|task| !lent.scope.writes(&task.object)).map(|task| task.object.clone()));
                world.perform(tasks)
            };
            world.studio.reconcile(ledger, lent, async |_: &Ledger<Databases>| Ok::<_, Failure>(()), perform).await.map(drop)
        };
        let borrow = async |borrowed: &Borrowing<Databases>| world.shop.begin(borrowed).await.map(drop).map_err(Failure::from);
        let deployments = [lend(ledger.clone(), &database).boxed_local(), lend(ledger.clone(), &reports).boxed_local(), borrow(&api).boxed_local(), borrow(&worker).boxed_local()];
        schedule.run(deployments).await.into_iter().collect::<Result<(), Failure>>()?;

        let objects = world.read(&world.shop).await.contracts().map(|(_, contract, _)| contract.object.clone()).collect::<BTreeSet<_>>();
        world.apply(&world.studio).await?;
        let programs = world.leases(|_, lease| lease.uses.keys().cloned().collect()).into_iter().collect::<BTreeSet<_>>();
        Ok::<_, Failure>((objects, programs, foreign.take()))
    })??;
    prop_assert_eq!(foreign, Vec::<String>::new(), "tasks of an object another deployment changes");
    prop_assert_eq!((objects, programs), ([DATABASE, "reports"].map(ToOwned::to_owned).into(), ["api", "worker"].map(ToOwned::to_owned).into()));
}

// --- [REVOCATION]

#[tokio::test]
async fn revoked_access_stops_the_next_start_until_it_is_granted_anew() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, announcement) = (world.contract()?, world.begin(&world.shop).await?);
    assert_matches!(world.ledger.borrow().clone().revoke(&DATABASE.to_owned(), &"shpo".to_owned()), None, "nobody has that name");
    world.revoke()?;
    world.apply(&world.studio).await?;
    assert_eq!((world.issued().len(), world.sources()), (0, vec![]), "login and path");
    assert_matches!(announcement.supply(&"api".to_owned(), [&contract]).await, Err(Refusal { absence: Absence::Revoked, .. }), "a deployment under way");
    for _ in 0..2 {
        assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Revoked), "while the definition still offers it");
        world.apply(&world.studio).await?;
    }
    world.offer(Access::Write, true);
    world.apply(&world.studio).await?;
    assert_matches!(world.import("api", &world.contract()?).await, Err(Absence::Revoked), "with other terms");
    assert_eq!(world.issued().len(), 0);
    world.offer(Access::Read, false);
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Ungranted));
    world.offer(Access::Read, true);
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&world.shop).await?.get("api"), None, "granted anew");
    assert_eq!(world.taken(), world.issued());
    Ok(())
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
    *world.ledger.borrow_mut() = restored;
    world.apply(&world.studio).await?;
    assert_matches!(world.import("api", &former).await, Err(Absence::Ungranted), "the revision it had before the terms changed");
    assert_eq!(world.issued(), BTreeSet::new(), "logins, before a program asks for the present revision");
    world.want("api", Some(current));
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Unissued));
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None);
    assert_eq!((world.taken(), world.taken().intersection(&ended).count()), (world.issued(), 0), "a login that ended works again");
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

// --- [CONTRACTS]

#[tokio::test]
async fn a_renamed_object_and_a_renamed_program_keep_their_login() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, issued) = (world.contract()?, world.issued());
    let (studio, shop) = (renamed(&world.studio, DATABASE, "orders"), renamed(&world.shop, "api", "web-api"));
    let grants = world.ledger.take().grants.into_values().map(|grant| ("orders".to_owned(), grant)).collect();
    *world.ledger.borrow_mut() = Ledger { grants };
    let homes = world.lent.borrow().homes.values().cloned().map(|home| ("orders".to_owned(), home)).collect();
    *world.lent.borrow_mut() = Lending { scope: Scope::write(["orders"]), offers: Vec::new(), homes };
    world.apply(&studio).await?;

    let holding = |holding| Borrowing { scope: Scope::write(["web-api"]), uses: BTreeMap::from([(("web-api".to_owned(), contract.clone()), used(Some("web"), holding))]) };
    let announcement = shop.begin(&holding(Holding::Awaited)).await?;
    assert_matches!(announcement.supply(&"web-api".to_owned(), [&contract]).await, Ok(_), "it used the withdrawn contract before, under its former name");
    assert_eq!(announcement.import(&"web-api".to_owned(), &contract)?.contract.object, "orders");
    shop.publish(&holding(Holding::Taken(issued.clone()))).await?;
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
    let (reading, database) = (world.read(&world.shop).await, DATABASE.to_owned());
    let terms = reading.offers(&world.studio.environment, &database)?.map(|(_, terms)| *terms).collect::<BTreeSet<_>>();
    assert_eq!(terms, BTreeSet::from([Access::Read, Access::Write]));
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
    world.want("api", Some(current.clone()));
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Unissued));
    world.apply(&world.studio).await?;
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None);
    world.apply(&world.studio).await?;
    assert_eq!(world.issued().len(), 2, "one login per revision");

    world.want("api", Some(former.clone()));
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None, "the rollback");
    world.revoke()?;
    world.apply(&world.studio).await?;
    for contract in [&former, &current] {
        assert_matches!(world.import("api", contract).await, Err(Absence::Revoked), "{contract}");
    }
    Ok(())
}

// --- [LOGINS]

#[tokio::test]
async fn a_moved_server_has_the_next_login_before_the_former_one_ends() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, former) = (world.contract()?, world.import("api", &world.contract()?).await?);
    world.place("two");
    for _ in 0..2 {
        world.apply(&world.studio).await?;
        let servers = world.logins.borrow().values().map(|(server, _)| server.clone()).collect::<BTreeSet<_>>();
        assert_eq!(servers, BTreeSet::from(["one".to_owned(), "two".to_owned()]), "while the program holds the former login");
    }
    assert_ne!(world.import("api", &contract).await?, former, "a reason to release");
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.lost.take(), world.issued()), (vec![], world.taken()));
    assert_eq!(world.logins.borrow().values().cloned().collect::<Vec<_>>(), [("two".to_owned(), Saturating(2))]);
    Ok(())
}

#[tokio::test]
async fn a_login_has_the_hosts_of_programs_that_hold_it_or_are_starting() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, former) = (world.contract()?, world.import("api", &world.contract()?).await?.generation);
    world.place("two");
    world.apply(&world.studio).await?;
    let next = world.import("api", &contract).await?.generation;
    assert_eq!((world.holders(former), world.holders(next)), (vec![HOST.to_owned()], vec![]), "nobody took the next login yet");
    let worker = Use { on: BTreeSet::from(["gateway".to_owned()]), ..used(None, Holding::Awaited) };
    world.shop.publish(&Borrowing { scope: Scope::write(["worker"]), uses: BTreeMap::from([(("worker".to_owned(), contract), worker)]) }).await?;
    world.apply(&world.studio).await?;
    let (gateway, web) = ("10.0.0.1".to_owned(), HOST.to_owned());
    assert_eq!((world.holders(former), world.holders(next)), (vec![gateway.clone(), web], vec![gateway]), "a program without a login can start with either");
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.holders(former), world.holders(next)), (vec![], vec![HOST.to_owned()]), "after its programs took the next login");
    Ok(())
}

#[tokio::test]
async fn another_member_reaches_the_consumer_without_a_release() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, receipt) = (world.contract()?, world.import("api", &world.contract()?).await?);
    let announcement = world.begin(&world.shop).await?;
    world.studio.resupply(|_, _| Some(Database::on("one", &["a", "b"]))).await?;
    let connections = announcement.supply(&"api".to_owned(), [&contract]).await.map_err(|refusal| refusal.absence)?;
    let supplied = connections.into_values().map(|connection| (connection.supply.members.len(), connection.receipt)).collect::<Vec<_>>();
    assert_eq!(supplied, [(2, receipt.clone())], "also in a deployment under way");
    world.studio.resupply(|_, _| Some(Database::on("elsewhere", &["a"]))).await?;
    let moved = world.import("api", &contract).await?;
    assert_eq!(moved.generation, receipt.generation);
    assert_ne!(moved.supply, receipt.supply, "another address");
    Ok(())
}

#[tokio::test]
async fn a_rotation_asked_for_twice_issues_one_login() -> Result<(), Failure> {
    let (world, rotation) = (World::serving().await?, Uuid::new_v4());
    for _ in 0..2 {
        world.rotate(rotation);
        world.apply(&world.studio).await?;
        assert_eq!((world.issued().len(), world.holds_former()), (2, true), "the next login beside the present one");
    }
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None, "with the next login");
    world.rotate(rotation);
    world.apply(&world.studio).await?;
    assert_eq!((world.issued(), world.holds_former()), (world.taken(), false));
    Ok(())
}

#[tokio::test]
async fn the_next_login_waits_until_somebody_observed_its_server() -> Result<(), Failure> {
    let (world, observe) = (World::serving().await?, |world: &World, supply: Option<Database>| world.lent.borrow_mut().homes.values_mut().for_each(|home| home.supply.clone_from(&supply)));
    let (contract, former) = (world.contract()?, world.import("api", &world.contract()?).await?);
    observe(&world, None);
    world.rotate(Uuid::new_v4());
    for _ in 0..2 {
        world.apply(&world.studio).await?;
        assert_eq!((world.issued().len(), world.import("api", &contract).await?), (2, former.clone()), "the former login at its former address");
        assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None);
        assert!(world.holds_former(), "the consumer never saw the next one");
    }
    observe(&world, world.studio.read([]).await.supplies(&DATABASE.to_owned()).next().map(|(_, supply)| supply.clone()));
    world.apply(&world.studio).await?;
    let next = world.import("api", &contract).await?;
    assert_eq!((&next.supply, world.issued()), (&former.supply, [former.generation, next.generation].into()), "the next login at the observed address");
    world.deploy(&world.shop).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.lost.take(), world.issued(), world.holds_former()), (vec![], [next.generation].into(), false));
    Ok(())
}

#[tokio::test]
async fn a_login_whose_server_refused_it_comes_back_with_the_next_pass() -> Result<(), Failure> {
    let (world, refused) = (World::new().await?, RefCell::new(BTreeSet::new()));
    world.deploy(&world.shop).await?;
    let refuse = async |tasks: Vec<Task<Databases>>| {
        refused.borrow_mut().extend(tasks.iter().map(|task| task.generation));
        tasks.into_iter().map(|_| Err(Failure::Absence(Absence::Unissued))).collect::<Vec<_>>()
    };
    assert_matches!(&*world.reconcile(&world.studio, refuse).await?, [Failure::Absence(Absence::Unissued)]);
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Unissued));
    world.apply(&world.studio).await?;
    assert_eq!((world.issued().len(), world.issued()), (1, refused.take()));
    assert_matches!(world.deploy(&world.shop).await?.first_key_value(), None);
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
    Participant { readers, ..world.shop.clone() }.share().await?;
    let former = world.issued();
    world.apply(&world.studio).await?;
    assert_eq!(world.issued(), former, "a new reader changes no login");
    assert_eq!(BTreeSet::from([world.read(&shared).await.import(&api, &contract)?.receipt.generation]), former);

    let left = Participant { readers: Some(bob.readers().clone()), ..shared };
    left.share().await?;
    world.apply(&world.studio).await?;
    assert_eq!(world.issued().len(), 2, "whoever left still knows the former login");
    world.deploy(&left).await?;
    world.apply(&world.studio).await?;
    assert_eq!((world.issued(), world.issued().is_disjoint(&former)), (world.taken(), true));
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

// --- [OUTAGES]

#[rstest]
#[case::the_consumer("exchange/shop", true)]
#[case::everybody("", false)]
#[tokio::test]
async fn no_answer_changes_nothing_at_the_producer(#[case] silent: &str, #[case] is_applied: bool) -> Result<(), Failure> {
    let world = World::serving().await?;
    let (issued, sources) = (world.issued(), world.sources());
    *world.store.silent.lock() = Some(Path::from(silent));
    world.place("two");
    assert_eq!(world.apply(&world.studio).await.is_ok(), is_applied);
    assert_eq!((world.issued(), world.sources()), (issued.clone(), sources), "logins and paths");
    world.revoke()?;
    assert_eq!(world.apply(&world.studio).await.is_ok(), is_applied);
    assert_eq!(world.issued().len(), 0, "a revocation waits for nobody");
    Ok(())
}

#[tokio::test]
async fn a_producer_that_does_not_answer_keeps_its_consumer_running() -> Result<(), Failure> {
    let world = World::serving().await?;
    let (contract, announcement) = (world.contract()?, world.begin(&world.shop).await?);
    let studio = Path::from("exchange/studio");
    *world.store.silent.lock() = Some(studio.clone());
    assert_matches!(announcement.supply(&"api".to_owned(), [&contract]).await, Ok(_), "a login the producer confirmed before");
    assert_matches!(announcement.supply(&"worker".to_owned(), [&contract]).await, Err(Refusal { absence: Absence::Unannounced, .. }), "a program nobody announced");
    assert_matches!(world.deploy(&world.shop).await?.get("api"), Some(Absence::Unread(_)), "a new deployment");
    *world.store.silent.lock() = None;
    world.apply(&world.studio).await?;
    assert_eq!((world.lost.take(), world.issued()), (vec![], world.taken()));
    world.store.memory.remove(&studio).await.map_err(StateFailure::from)?;
    assert_matches!(announcement.supply(&"api".to_owned(), [&contract]).await, Err(Refusal { absence: Absence::Ungranted, .. }), "a producer that publishes nothing any more");
    Ok(())
}
