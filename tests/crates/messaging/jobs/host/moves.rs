use core::cell::Cell;
use core::error::Error;
use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::Arc;

use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_oneof};
use proptest::sample::select;
use proptest::test_runner::{TestCaseError, TestRunner};
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, PgConnection};
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_faults::{Failpoint, Fault, Pause, Unreached, wire};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::homes::{Databases, Reading, Transfer};
use zirbana_jobs::postgres::moves::{Blocker, End, Losses, Move, MoveError, Obstacle};
use zirbana_jobs::postgres::schema::{Contents, History, Installation, QueueDefinition, QueueLocation, QueueStorage, Receiver, Schema, Stage, StoredQueue, StreamStorage};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, Outcome, PositiveDuration, WorkerConfig};
use zirbana_jobs_tests::postgres::{Jobs, local, relayed_to, remote, stored, trusted};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{replicated_server, unique, until};

use super::{EVENTS, ORDERS, code, events};
use crate::seconds;

// --- [VALUES] --------------------------------------------------------------------------

const HOMES: [&str; 3] = ["counter", "office", "store"];
const SENDERS: [&str; 2] = ["mail", "shop"];
const FORMER: &str = "mail";
const HOME: &str = "home";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[derive(Debug, Clone)]
enum Command {
    Send { from: &'static str },
    Relay { from: &'static str, is_lost: bool },
    Handle { at: &'static str },
    Run(Program),
    Beside { late: Program, pause: usize, others: Vec<Self> },
    Copy { at: &'static str },
    SetBack { at: &'static str },
}

impl Command {
    fn simple() -> impl Strategy<Value = Self> {
        let homes = select(Vec::from(HOMES));
        prop_oneof![
            2 => select(vec!["counter", "office", "mail", "shop"]).prop_map(|from| Self::Send { from }),
            1 => (select([HOMES.as_slice(), SENDERS.as_slice()].concat()), any::<bool>()).prop_map(|(from, is_lost)| Self::Relay { from, is_lost }),
            2 => homes.prop_map(|at| Self::Handle { at }),
            8 => Program::drawn().prop_map(Self::Run),
        ]
    }

    fn drawn() -> impl Strategy<Value = Self> {
        let [reserving_or_freezing, releasing_or_opening] = [5_usize..12, 56..75];
        let pause = prop_oneof![3 => reserving_or_freezing, 1 => releasing_or_opening];
        prop_oneof![
            4 => Self::simple(),
            10 => (Program::drawn(), pause, vec(Self::simple(), 1..=3)).prop_map(|(late, pause, others)| Self::Beside { late, pause, others }),
            1 => select(Vec::from(HOMES)).prop_map(|at| Self::Copy { at }),
            1 => select(Vec::from(HOMES)).prop_map(|at| Self::SetBack { at }),
        ]
    }
}

#[derive(Debug, Clone, Copy)]
struct Program {
    gives_up: bool,
    tells_sender: bool,
    next_home: usize,
    answers: Option<usize>,
}

impl Program {
    fn drawn() -> impl Strategy<Value = Self> {
        let [before_the_copy, after_the_copy] = [6_usize..16, 56..76];
        let answers = prop_oneof![1 => Just(None), 1 => before_the_copy.prop_map(Some), 1 => after_the_copy.prop_map(Some)];
        (any::<bool>(), any::<bool>(), 0_usize..2, answers).prop_map(|(gives_up, tells_sender, next_home, answers)| Self { gives_up, tells_sender, next_home, answers })
    }

    fn cut(self, from: usize) -> Arc<Failpoint> { self.answers.map_or_else(Failpoint::off, |answers| Fault::CrashAfter.at(from + answers)) }
}

// --- [DATABASES]

struct Party {
    origin: Uuid,
    jobs: Jobs,
}

#[derive(Clone, Copy)]
struct Ends {
    from: &'static str,
    to: &'static str,
    is_open: bool,
}

struct World {
    parties: BTreeMap<&'static str, Party>,
    copies: BTreeMap<&'static str, Party>,
    replies: BTreeMap<(&'static str, &'static str), String>,
    queue: QueueDefinition<QueueStorage>,
    home: &'static str,
    sent: usize,
    handled: Vec<String>,
    is_set_back: bool,
}

impl World {
    async fn begin(mut parties: BTreeMap<&'static str, Party>, stream: Option<StreamStorage>) -> Result<Self, Box<dyn Error>> {
        for name in HOMES.into_iter().chain(SENDERS) {
            if let Entry::Vacant(party) = parties.entry(name) {
                let jobs = Jobs::of(&[]).await?;
                party.insert(Party { origin: jobs.schema().identity(jobs.pool()).await?, jobs });
            }
        }
        let [home, ..] = HOMES;
        let queue = stored(&unique("orders"), stream);
        let world = Self { parties, copies: BTreeMap::new(), replies: BTreeMap::new(), queue, home, sent: 0, handled: Vec::new(), is_set_back: false };
        assert!(world.define().await?, "a new queue is defined in each database");
        Ok(world)
    }

    async fn play(&mut self, commands: Vec<Command>) -> Result<(), Box<dyn Error>> {
        for command in iter::once(Command::Send { from: "shop" }).chain(commands) {
            self.apply(command).await?;
        }
        self.finish().await
    }

    fn jobs(&self, name: &str) -> Result<&Jobs, Box<dyn Error>> { Ok(self.parties.get(name).map(|party| &party.jobs).ok_or("a database of the case")?) }

    async fn find(&self, name: &str) -> Result<Option<StoredQueue>, Box<dyn Error>> {
        let jobs = self.jobs(name)?;
        Ok(jobs.queue(&self.queue.name).find(jobs.pool()).await?)
    }

    async fn read(&self) -> Result<BTreeMap<&'static str, Installation>, Box<dyn Error>> {
        let mut read = BTreeMap::new();
        for (&name, party) in &self.parties {
            let found = self.find(name).await?;
            let is_left = found.as_ref().is_some_and(|queue| queue.stage == Stage::Serving && queue.holds(Contents::Undelivered));
            assert!(!is_left, "messages wait in the outbox of {name}, which serves its queue: {found:?}");
            let queues = found.map(|queue| (self.queue.name.clone(), queue)).into_iter().collect();
            read.insert(name, Installation { origin: party.origin, queues, .. });
        }
        Ok(read)
    }

    fn declared(&self) -> BTreeMap<&'static str, QueueDefinition> {
        let QueueDefinition { name, location, .. } = &self.queue;
        let [.., undeclared] = HOMES;
        let declaring = self.parties.keys().copied().filter(|party| *party != undeclared || *party == self.home);
        let sending = QueueLocation::Remote { destination: None, receiver: None, is_stream: location.stream.is_some() };
        declaring.map(|party| (party, QueueDefinition { location: if party == self.home { QueueLocation::Local(*location) } else { sending.clone() }, ..local(name) })).collect()
    }

    async fn transfer(&self) -> Result<ControlFlow<bool, Ends>, Box<dyn Error>> {
        let (read, declared) = (self.read().await?, self.declared());
        Ok(match databases(&read, &declared).transfer(&self.queue.name, self.queue.location.stream.is_some(), &self.home) {
            Transfer::Move { from, to, obstacle: None, .. } => ControlFlow::Continue(Ends { from, to, is_open: queues(&read).any(|(_, queue)| queue.is_moving()) }),
            Transfer::Settled | Transfer::New => ControlFlow::Break(true),
            Transfer::Move { .. } | Transfer::Withheld { .. } | Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. } => ControlFlow::Break(false),
        })
    }

    async fn is_awaited(&self, from: &str) -> Result<bool, Box<dyn Error>> {
        const HELD: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE state = 'idle in transaction' AND datname = current_database())
            OR EXISTS (SELECT FROM pg_locks JOIN pg_database d ON d.oid = database WHERE locktype = 'advisory' AND datname = current_database())";
        Ok(self.jobs(from)?.value::<bool>(HELD).await? || self.jobs("shop")?.value::<bool>(HELD).await?)
    }

    fn upstream(&self) -> Result<String, Box<dyn Error>> { Ok(format!("127.0.0.1:{}", self.jobs(self.home)?.login().get_port())) }

    async fn ends(&mut self, next_home: usize) -> Result<Option<Ends>, Box<dyn Error>> {
        if let ControlFlow::Continue(ends) = self.transfer().await? {
            return Ok(Some(ends));
        }
        self.home = HOMES.into_iter().filter(|home| *home != self.home).nth(next_home).unwrap_or(self.home);
        Ok(self.transfer().await?.continue_value())
    }

    fn start(&self, Ends { from, to, is_open }: Ends, Program { gives_up, tells_sender, .. }: Program, port: u16) -> Result<impl Future<Output = Result<(), MoveError>> + use<>, Box<dyn Error>> {
        let [source, target, sender] = [self.jobs(from)?, self.jobs(to)?, self.jobs("shop")?].map(|jobs| jobs.login().port(port));
        let queue = self.queue.clone();
        Ok(async move {
            let trial = Trial { ends: [(from, source), (to, target)] };
            let moved = trial.moving(&queue, async |moving| {
                if gives_up && is_open {
                    return moving.give_up().await.map(drop);
                }
                let mut arrival = moving.run(Duration::ZERO).await?;
                if tells_sender {
                    arrival.redirect(&Schema::default(), &mut connected(&sender).await?).await?;
                }
                Ok(arrival.open().await?)
            });
            moved.await
        })
    }

    async fn run(&self, ends: Ends, program: Program) -> Result<(), Box<dyn Error>> {
        let cut = program.cut(0);
        let (port, _proxy) = wire::postgres(self.upstream()?, &cut).await?;
        Ok(concluded(cut.run(self.start(ends, program, port)?).await)?)
    }

    async fn beside(&mut self, late: Program, pause: usize, others: Vec<Command>) -> Result<(), Box<dyn Error>> {
        let Some(ends) = self.ends(late.next_home).await? else { return Ok(()) };
        let (read, cut, pause) = (self.read().await?, late.cut(pause), Pause::before(pause));
        let (behind, _pausing) = wire::postgres(self.upstream()?, &pause.point).await?;
        let (port, _cutting) = wire::postgres(format!("127.0.0.1:{behind}"), &cut).await?;
        let mut running = pin!(cut.run(self.start(ends, late, port)?));
        match pause.during(&mut running).await {
            Ok(paused) => {
                let others = if self.is_awaited(ends.from).await? { Vec::new() } else { others };
                for command in others {
                    self.apply(command).await?;
                }
                paused.resume();
                concluded(running.await)?;
            }
            Err(Unreached { output, .. }) => concluded(output)?,
        }
        for (name, former) in queues(&read).filter(|(_, queue)| queue.is_moving()) {
            let (jobs, current) = (self.jobs(name)?, self.find(name).await?);
            if current.as_ref().is_none_or(|current| (current.stage, current.route) != (former.stage, former.route)) {
                assert!(!jobs.queue(&self.queue.name).forget(jobs.pool(), former.route).await?, "an operator who read {former:?} ended {current:?} in {name}");
            }
        }
        Ok(())
    }

    async fn destination(&self, from: &str) -> Result<Option<&'static str>, Box<dyn Error>> {
        let sending = self.find(from).await?.filter(|queue| matches!(queue.stage, Stage::Sending(_)));
        Ok(sending.and_then(|queue| self.parties.keys().copied().find(|name| queue.definition.destination() == Some(*name))))
    }

    async fn deliver(&self, from: &str) -> Result<(), Box<dyn Error>> {
        let mut reply = None;
        for _ in 0..40 {
            let Some(to) = self.destination(from).await? else { return Ok(()) };
            let next = self.jobs(from)?.exchange(self.jobs(to)?, to, reply).await?;
            if next.is_none() {
                return Ok(());
            }
            reply = next;
        }
        Err(format!("the relay of {from} never rests").into())
    }

    async fn apply(&mut self, command: Command) -> Result<(), Box<dyn Error>> {
        match command {
            Command::Send { from } => {
                let jobs = self.jobs(from)?;
                match jobs.queue(&self.queue.name).typed().send(jobs.pool(), &NewJob::new(&(self.sent + 1))?).await {
                    Err(refusal) if refusal.code() == Some(ErrorCode::UnknownQueue) => {}
                    sent => {
                        sent?;
                        self.sent += 1;
                    }
                }
            }
            Command::Relay { from, is_lost } => {
                let Some(to) = self.destination(from).await? else { return Ok(()) };
                let former = self.replies.remove(&(from, to));
                let reply = self.jobs(from)?.exchange(self.jobs(to)?, to, former).await?;
                self.replies.extend(reply.filter(|_| !is_lost).map(|reply| ((from, to), reply)));
            }
            Command::Handle { at } =>
                if self.find(at).await?.is_some_and(|queue| queue.stage == Stage::Serving) {
                    let handled = self.jobs(at)?.handled(&self.queue.name).await?;
                    self.handled.extend(handled);
                },
            Command::Run(program) =>
                if let Some(ends) = self.ends(program.next_home).await? {
                    self.run(ends, program).await?;
                },
            Command::Beside { late, pause, others } => Box::pin(self.beside(late, pause, others)).await?,
            Command::Copy { at } => {
                let Party { origin, jobs } = self.parties.get(at).ok_or("a database of the case")?;
                let copy = Party { origin: *origin, jobs: jobs.copy().await? };
                self.copies.insert(at, copy);
            }
            Command::SetBack { at } =>
                if let Some(copy) = self.copies.remove(at) {
                    self.parties.insert(at, copy);
                    self.replies.retain(|(from, to), _| *from != at && *to != at);
                    self.is_set_back = true;
                },
        }
        Ok(())
    }

    async fn define(&self) -> Result<bool, Box<dyn Error>> {
        let (read, declared) = (self.read().await?, self.declared());
        let databases = databases(&read, &declared);
        for (name, Party { jobs, .. }) in &self.parties {
            for queue in databases.definitions(name) {
                match jobs.schema().define(jobs.pool(), &queue).await {
                    Err(refusal) if refusal.code() == Some(ErrorCode::WrongQueueKind) => return Ok(false),
                    defined => defined?,
                }
            }
        }
        Ok(true)
    }

    async fn settle(&self) -> Result<bool, Box<dyn Error>> {
        const WHOLE: Program = Program { gives_up: false, tells_sender: true, next_home: 0, answers: None };
        for _ in 0..12 {
            match self.transfer().await? {
                ControlFlow::Continue(ends) => self.run(ends, WHOLE).await?,
                ControlFlow::Break(is_placed) => return Ok(is_placed && self.define().await?),
            }
        }
        Ok(false)
    }

    async fn finish(&mut self) -> Result<(), Box<dyn Error>> {
        if !self.settle().await? {
            assert!(self.is_set_back, "the queue finds no way to {}: {:?}", self.home, self.read().await?);
            return Ok(());
        }
        for name in iter::repeat_n(self.parties.keys().copied(), 3).flatten() {
            self.deliver(name).await?;
        }
        let (read, declared) = (self.read().await?, self.declared());
        let is_leftover = |name: &str, queue: &StoredQueue| self.is_set_back && !declared.contains_key(name) && !queue.holds(Contents::Records);
        let homes = queues(&read).filter(|(name, queue)| (queue.is_stored() || queue.is_moving()) && !is_leftover(name, queue)).map(|(name, _)| name).collect::<Vec<_>>();
        let waiting = queues(&read).filter(|(_, queue)| queue.holds(Contents::Undelivered)).map(|(name, _)| name).collect::<Vec<_>>();
        assert_eq!((homes, waiting), (vec![self.home], Vec::new()), "who holds the queue, and where messages wait");
        let mut found = self.jobs(self.home)?.payloads(&self.queue.name).await?;
        assert_eq!(found.iter().collect::<BTreeSet<_>>().len(), found.len(), "a message is stored twice among {found:?}");
        if !self.is_set_back {
            let mut sent = (1..=self.sent).map(|number| number.to_string()).collect::<Vec<_>>();
            found.append(&mut self.handled);
            found.sort();
            sent.sort();
            assert_eq!(found, sent, "messages that were handled or wait for it, and those that were sent");
        }
        Ok(())
    }
}

struct Trial {
    ends: [(&'static str, PgConnectOptions); 2],
}

impl Trial {
    fn between(source: &Jobs, target: &Jobs) -> Self { Self { ends: [(FORMER, source.login()), (HOME, target.login())] } }

    async fn moving<T>(&self, definition: &QueueDefinition<QueueStorage>, run: impl AsyncFnOnce(&mut Move<'_>) -> Result<T, MoveError>) -> Result<T, MoveError> {
        let ([(from, source), (to, target)], schema) = (&self.ends, Schema::default());
        let (mut source, mut target) = (connected(source).await?, connected(target).await?);
        let (source, target) = (End { name: from, connection: &mut source, schema: &schema }, End { name: to, connection: &mut target, schema: &schema });
        run(&mut Move { source, target, definition }).await
    }

    async fn opened(&self, queue: &str, stream: Option<StreamStorage>, within: Duration) -> Result<(), MoveError> {
        self.moving(&stored(queue, stream), async |moving| Ok(moving.run(within).await?.open().await?)).await
    }

    async fn given_up(&self) -> Result<bool, MoveError> { self.moving(&stored(ORDERS, None), async |moving| moving.give_up().await).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn databases<'read>(read: &'read BTreeMap<&'static str, Installation>, declared: &'read BTreeMap<&'static str, QueueDefinition>) -> Databases<'read, &'static str> {
    let readings = read.iter().map(|(name, installation)| (name, Reading { installed: Ok(Some(installation)), .. }));
    Databases::new(readings, declared.iter().map(|(name, queue)| (name, [queue])))
}

fn queues<'read>(read: &'read BTreeMap<&'static str, Installation>) -> impl Iterator<Item = (&'static str, &'read StoredQueue)> {
    read.iter().flat_map(|(name, installation)| installation.queues.values().map(move |queue| (*name, queue)))
}

fn concluded(moved: Option<Result<(), MoveError>>) -> Result<(), MoveError> {
    match moved {
        None | Some(Ok(()) | Err(MoveError::Refused { .. })) => Ok(()),
        Some(Err(MoveError::Store(refusal))) if refusal.code() == Some(ErrorCode::WrongQueueKind) => Ok(()),
        Some(Err(failure)) => Err(failure),
    }
}

async fn connected(login: &PgConnectOptions) -> Result<PgConnection, JobsError> { Ok(login.connect().await?) }

async fn rows(jobs: &Jobs, queue: &str) -> Result<BTreeSet<String>, sqlx::Error> {
    const ROWS: &str = "
        SELECT 'job ' || (to_jsonb(j) - 'visible_at' - 'deadline')::text FROM jobs.job j WHERE j.queue = $1
        UNION ALL SELECT 'step ' || (to_jsonb(s) - 'deadline')::text FROM jobs.workflow_step s JOIN jobs.job j ON j.id = s.job WHERE j.queue = $1
        UNION ALL SELECT 'key ' || (to_jsonb(c) - 'expires_at')::text FROM jobs.key_claim c WHERE c.queue = $1
        UNION ALL SELECT 'signal ' || (to_jsonb(s) - 'sent_at' - 'expires_at')::text FROM jobs.signal s WHERE s.queue = $1
        UNION ALL SELECT 'schedule ' || to_jsonb(s)::text FROM jobs.schedule s WHERE s.queue = $1
        UNION ALL SELECT 'receipt ' || to_jsonb(r)::text FROM jobs.inbox r WHERE r.queue = $1
        UNION ALL SELECT 'record ' || to_jsonb(r)::text FROM jobs.stream_record r WHERE r.stream = $1
        UNION ALL SELECT 'group ' || to_jsonb(g)::text FROM jobs.consumer_group g WHERE g.stream = $1";
    Ok(sqlx::query_scalar(ROWS).bind(queue).fetch_all(jobs.pool()).await?.into_iter().collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTORIES]

#[rstest]
#[case::a_queue(None)]
#[case::a_stream(Some(StreamStorage::default()))]
fn a_queue_reaches_its_home_with_each_message_once_whatever_happens_to_its_moves(#[case] stream: Option<StreamStorage>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let _context = runtime.enter();
    let shared = Cell::new(BTreeMap::new());
    let playing = async |commands| {
        let mut world = World::begin(shared.take(), stream).await?;
        let played = world.play(commands).await;
        shared.set(world.parties);
        played
    };
    let config = ProptestConfig { max_shrink_iters: 128, max_shrink_time: 20_000, ..ProptestConfig::with_cases(128) };
    let played = TestRunner::new(config).run(&vec(Command::drawn(), 1..40), |commands| runtime.block_on(playing(commands)).map_err(|failure| TestCaseError::fail(failure.to_string())));
    Ok(played?)
}

#[rstest]
#[case::whose_job_has_run(None, &[])]
#[case::whose_record_is_stored(Some(StreamStorage::default()), &["own"])]
#[tokio::test]
async fn an_archive_of_a_home_from_before_its_queue_arrived_sends_no_message_again(#[case] stream: Option<StreamStorage>, #[case] stored_once: &[&str]) -> Result<(), Box<dyn Error>> {
    let define = |queue: &str| QueueDefinition { location: QueueLocation::Local(stored(queue, stream).location), ..local(queue) };
    let sending = |receiver: Option<Receiver>| QueueDefinition { location: QueueLocation::Remote { destination: Some(HOME.to_owned()), receiver, is_stream: stream.is_some() }, ..local(ORDERS) };
    let (first, second, third) = (Jobs::of(&[define(ORDERS)]).await?, Jobs::of(&[sending(None)]).await?, Jobs::of(&[]).await?);
    first.send(ORDERS, "moves").await?;
    second.send(ORDERS, "own").await?;
    let archive = second.copy().await?;
    Trial::between(&first, &second).opened(ORDERS, stream, Duration::ZERO).await?;
    assert_eq!(second.payloads(ORDERS).await?.len(), 2, "its own message arrives with the queue");
    if stream.is_none() {
        second.handled(ORDERS).await?;
        second.send(ORDERS, "later").await?;
    }
    Trial::between(&second, &third).opened(ORDERS, stream, Duration::ZERO).await?;
    let former = third.queue(ORDERS).find(third.pool()).await?.ok_or("the present home")?.former;
    let receiver = Receiver { origin: third.schema().identity(third.pool()).await?, former: former.into_keys().collect() };
    archive.schema().define(archive.pool(), &sending(Some(receiver))).await?;
    archive.relay([(HOME, &third)]).await?;
    let own = third.payloads(ORDERS).await?.into_iter().filter(|payload| payload == "own").collect::<Vec<_>>();
    assert_eq!(own, stored_once, "what the present home has of the message that its former home sent itself");
    Ok(())
}

// --- [CONTENTS]

#[tokio::test]
async fn everything_a_queue_holds_goes_along_and_its_times_run_on_by_the_clock_of_the_new_home() -> Result<(), Box<dyn Error>> {
    const DELAYED: &str = "SELECT visible_at - jobs.now() BETWEEN interval '55 minutes' AND interval '1 hour' AND deadline - jobs.now() BETWEEN interval '115 minutes' AND interval '2 hours'
        FROM jobs.job WHERE message #>> '{}' = 'delayed'";
    let (source, target, sender) = (Jobs::of(&[local(ORDERS), events()]).await?, Jobs::of(&[]).await?, Jobs::of(&[remote(ORDERS)]).await?);
    source.execute("UPDATE jobs.installation SET clock_offset = interval '1 hour'").await?;
    sender.send(ORDERS, "accepted").await?;
    sender.relay([(FORMER, &source)]).await?;
    source.handled(ORDERS).await?;
    let (worker, queue) = (source.worker(ORDERS, WorkerConfig::default()), source.queue(ORDERS).typed());
    for (job, outcome) in [(NewJob::new(&"settled")?.with_retained_key("K".to_owned(), PositiveDuration::week()), Outcome::Completed), (NewJob::new(&"declined")?, Outcome::Failed { reason: None })] {
        queue.send(source.pool(), &job).await?;
        work(&worker).await?.complete(outcome).await?;
    }
    source.send(ORDERS, "suspended").await?;
    let mut suspended = work(&worker).await?;
    suspended.step("charge", async |_| Ok::<_, JobsError>(7)).await?;
    assert!(suspended.wait("approved", PositiveDuration::week()).await.is_err(), "an approval nobody sent");
    worker.close().await?;
    queue.send(source.pool(), &NewJob::new(&"delayed")?.with_delay(seconds(3_600)).with_deadline(seconds(7_200))).await?;
    source.queue(ORDERS).signal(source.pool(), "shipped", &1).await?;
    source.execute("INSERT INTO jobs.schedule (queue, name, last_scheduled_at) VALUES ('orders', 'nightly', now())").await?;
    source.send_all(EVENTS, 0..7).await?;
    let reader = source.reader(EVENTS, "audit");
    for _ in 0..4 {
        work(&reader).await?.complete(Outcome::Completed).await?;
    }
    reader.close().await?;

    for (queue, stream) in [(ORDERS, None), (EVENTS, Some(StreamStorage::default()))] {
        let former = rows(&source, queue).await?;
        Trial::between(&source, &target).opened(queue, stream, Duration::ZERO).await?;
        let (arrived, left) = (rows(&target, queue).await?, rows(&source, queue).await?);
        assert_eq!((former.difference(&arrived).collect::<Vec<_>>(), left), (Vec::new(), BTreeSet::new()), "rows of {queue} that did not arrive, and rows that stayed");
    }
    assert!(target.value::<bool>(DELAYED).await?, "a delay and a deadline run on by the clock of their database");
    assert_eq!(work(&target.reader(EVENTS, "audit")).await?.envelope().decode::<u32>()?, 4, "where the group goes on");
    Ok(())
}

// --- [OBSTACLES]

#[tokio::test]
async fn a_move_goes_on_when_its_target_turns_to_another_receiver_after_it_was_read() -> Result<(), Box<dyn Error>> {
    const RESERVING: usize = 6;
    let (source, target) = (Jobs::of(&[local(ORDERS)]).await?, Jobs::of(&[relayed_to("office", ORDERS)]).await?);
    source.send(ORDERS, "paid").await?;
    let pause = Pause::before(RESERVING);
    let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", source.login().get_port()), &pause.point).await?;
    let trial = Trial { ends: Trial::between(&source, &target).ends.map(|(name, login)| (name, login.port(port))) };
    let mut moving = pin!(trial.opened(ORDERS, None, Duration::ZERO));
    let paused = pause.during(&mut moving).await?;
    target.schema().define(target.pool(), &relayed_to(FORMER, ORDERS)).await?;
    paused.resume();
    moving.await?;
    assert_eq!(target.payloads(ORDERS).await?, ["paid"]);
    Ok(())
}

#[tokio::test]
async fn a_move_waits_for_running_deliveries_and_takes_an_abandoned_one_along_once_its_lease_ends() -> Result<(), Box<dyn Error>> {
    let (source, target) = (Jobs::of(&[local(ORDERS)]).await?, Jobs::of(&[]).await?);
    let trial = Trial::between(&source, &target);
    source.send_all(ORDERS, 0..3).await?;
    let config = WorkerConfig::default();
    let lease = async || source.lease(ORDERS, None, &config).await;
    let [settling, stalling] = [lease().await?.ok_or("the first job")?, lease().await?.ok_or("the second job")?];
    let waiting = async || match trial.opened(ORDERS, None, Duration::ZERO).await {
        Err(MoveError::Blocked { blocker: Blocker::Leases(leases), .. }) => Ok(leases.into_iter().map(|lease| lease.job).collect::<BTreeSet<_>>()),
        moved => moved.map(|()| BTreeSet::new()),
    };
    assert_eq!(waiting().await?, BTreeSet::from([settling.id, stalling.id]), "jobs a move waits for");
    let renewing = "SELECT jobs.update_deliveries(json_build_array(json_build_object('id', $1::uuid, 'delivery', $2::uuid, 'change', 'renew')), '1 minute') = 'applied'";
    let is_renewed = sqlx::query_scalar::<_, bool>(renewing).bind(stalling.id).bind(stalling.delivery);
    assert!(is_renewed.fetch_one(source.pool()).await?, "a running delivery keeps its lease while the queue closes");
    assert!(source.schema().complete(source.pool(), &settling).await?);
    assert_eq!((lease().await?, waiting().await?), (None, BTreeSet::from([stalling.id])), "new leases, and jobs the move still waits for");
    assert!(trial.given_up().await?, "a closing queue is given up");
    assert!(lease().await?.is_some_and(|lease| lease.id != stalling.id), "it opens again");

    source.execute("UPDATE jobs.job SET visible_at = jobs.now() + interval '2 seconds' WHERE delivery IS NOT NULL").await?;
    trial.opened(ORDERS, None, Duration::from_mins(1)).await?;
    assert_eq!(code(source.schema().complete(source.pool(), &stalling).await), Some(ErrorCode::LeaseExpired), "a worker that comes back after the move");
    let ended = sqlx::query_as::<_, (bool, i32)>("SELECT finished_at IS NOT NULL, attempt FROM jobs.job ORDER BY finished_at IS NULL").fetch_all(target.pool()).await?;
    assert_eq!(ended, [(true, 1), (false, 1), (false, 1)], "whether the jobs have ended at the new home, and their attempts");
    Ok(())
}

#[tokio::test]
async fn a_move_goes_on_once_the_standbys_that_its_login_can_see_have_what_a_failover_must_not_lose() -> Result<(), Box<dyn Error>> {
    const LOGINS: &str = "CREATE ROLE plain LOGIN IN ROLE postgres; CREATE ROLE granting LOGIN IN ROLE postgres;
        GRANT pg_read_all_stats TO granting WITH ADMIN TRUE, INHERIT FALSE, SET FALSE";
    let [main, standby] = replicated_server()?;
    let (admin, follower) = (trusted(main, "postgres"), trusted(standby, "postgres"));
    let (source, target) = (Jobs::at(main, "source", &[local(ORDERS)]).await?, Jobs::at(main, "target", &[]).await?);
    source.send(ORDERS, "paid").await?;
    sqlx::raw_sql(LOGINS).execute(&admin).await?;
    let entering = |role: &str| Trial { ends: Trial::between(&source, &target).ends.map(|(name, login)| (name, login.username(role))) };
    let follows = async |trial: &Trial| trial.moving(&stored(ORDERS, None), async |moving| Ok(moving.source.schema.follows_standbys(&mut *moving.source.connection).await?)).await;
    let held = async || Ok::<_, sqlx::Error>([source.payloads(ORDERS).await?, target.payloads(ORDERS).await?]);
    let (plain, granting) = (entering("plain"), entering("granting"));
    assert_eq!([follows(&plain).await?, follows(&granting).await?], [false, true], "whether a login sees the standby, or can grant itself that");
    assert_eq!(plain.opened(ORDERS, None, Duration::ZERO).await.map_err(|error| error.kind()), Err(ErrorKind::PermissionDenied), "a move by the login that does not");
    assert!(plain.given_up().await?, "the queue goes back to its former home");

    let receiver = sqlx::query_scalar::<_, i32>("SELECT pid FROM pg_stat_wal_receiver").fetch_one(&follower).await?;
    let signal = async |signal: &str| sqlx::raw_sql(AssertSqlSafe(format!("COPY (SELECT 1) TO PROGRAM 'cat; kill -{signal} {receiver}'"))).execute(&admin).await.map(drop);
    signal("STOP").await?;
    let blocked = granting.opened(ORDERS, None, Duration::ZERO).await;
    assert_matches!(blocked, Err(MoveError::Blocked { blocker: Blocker::Standbys(names), .. }) if names == ["standby"], "while the standby receives nothing");
    assert_eq!(held().await?, [vec!["paid".to_owned()], Vec::new()]);
    signal("CONT").await?;
    granting.opened(ORDERS, None, Duration::from_mins(1)).await?;
    assert_eq!(held().await?, [Vec::new(), vec!["paid".to_owned()]], "once it receives again");
    Ok(())
}

#[tokio::test]
async fn a_shorter_retention_says_what_it_deletes_and_a_queue_stays_where_its_schedules_run() -> Result<(), Box<dyn Error>> {
    let (source, target) = (Jobs::of(&[local(ORDERS)]).await?, Jobs::of(&[]).await?);
    let worker = source.worker(ORDERS, WorkerConfig::default());
    source.send(ORDERS, "paid").await?;
    work(&worker).await?.complete(Outcome::Completed).await?;
    worker.close().await?;
    source.age(Duration::from_hours(48)).await?;
    for (retention, finished) in [(seconds(24 * 3_600), 1), (PositiveDuration::week(), 0)] {
        let queue = QueueDefinition { location: QueueStorage { retention, stream: None }, ..stored(ORDERS, None) };
        assert_eq!(source.schema().preview_move(source.pool(), &queue).await?.losses, Losses { finished, ..Losses::default() }, "kept for {retention:?}");
    }

    source.execute("INSERT INTO jobs.schedule (queue, name, last_scheduled_at) VALUES ('orders', 'nightly', now())").await?;
    let mut forking = target.pool().begin().await?;
    target.schema().fork(&mut forking, History::Keep).await?;
    forking.commit().await?;
    let moving = async || Trial::between(&source, &target).opened(ORDERS, None, Duration::ZERO).await;
    assert_matches!(moving().await, Err(MoveError::Refused { obstacle: Obstacle::SchedulesOff, .. }), "to a copy, which runs no schedules");
    assert!(target.schema().run_schedules(target.pool(), true).await?);
    Ok(moving().await?)
}

// --- [LOSSES]

#[tokio::test]
async fn either_database_ends_a_move_alone_once_the_other_one_is_lost() -> Result<(), Box<dyn Error>> {
    let (source, target) = (Jobs::of(&[local(ORDERS)]).await?, Jobs::of(&[]).await?);
    let (trial, config) = (Trial::between(&source, &target), WorkerConfig::default());
    source.send(ORDERS, "paid").await?;
    target.schema().define(target.pool(), &relayed_to(FORMER, ORDERS)).await?;
    target.send(ORDERS, "from the target").await?;
    let lease = source.lease(ORDERS, None, &config).await?.ok_or("a job")?;
    assert_matches!(trial.opened(ORDERS, None, Duration::ZERO).await, Err(MoveError::Blocked { .. }));
    let progress = target.schema().relay_progress(&mut *target.pool().acquire().await?).await?.ok_or("a job schema")?;
    let receivers = progress.outgoing.values().filter_map(|sent| sent.receiver).collect::<Vec<_>>();
    assert_eq!(receivers, [source.schema().identity(source.pool()).await?], "to whom a reserved target sent what it still holds");
    let forget = async |jobs: &Jobs| {
        let queue = jobs.queue(ORDERS);
        let route = queue.find(jobs.pool()).await?.ok_or("a queue")?.route;
        Ok::<_, Box<dyn Error>>([queue.forget(jobs.pool(), route).await?, queue.forget(jobs.pool(), route).await?])
    };
    assert_eq!([forget(&source).await?, forget(&target).await?], [[true, false]; 2], "two operators at the source, and two at the target");
    let [former, reserved] = [source.queue(ORDERS).find(source.pool()).await?, target.queue(ORDERS).find(target.pool()).await?];
    assert_eq!(former.map(|queue| queue.stage), Some(Stage::Serving), "the source of a move whose target is lost");
    assert_eq!(reserved.as_ref().and_then(|queue| queue.definition.destination()), Some(FORMER), "whom the target sends to again");

    source.schema().complete(source.pool(), &lease).await?;
    trial.moving(&stored(ORDERS, None), async |moving| moving.run(Duration::ZERO).await.map(drop)).await?;
    let is_leased = async || Ok::<_, sqlx::Error>(target.lease(ORDERS, None, &config).await?.is_some());
    assert_eq!((is_leased().await?, forget(&target).await?, is_leased().await?), (false, [true, false], true), "leases at the target before and after its source is given up");
    Ok(())
}

// --- [SENDERS]

#[rstest]
#[case::told_by_the_move(true, false)]
#[case::told_by_the_former_home(false, false)]
#[case::by_a_name_that_leads_on_to_the_present_home(false, true)]
#[tokio::test]
async fn a_relay_follows_the_queue_while_its_program_goes_on_sending(#[case] is_told: bool, #[case] leads_on: bool) -> Result<(), Box<dyn Error>> {
    let (source, target, sender) = (Jobs::of(&[local(ORDERS)]).await?, Jobs::of(&[]).await?, Jobs::of(&[remote(ORDERS)]).await?);
    let origin = target.schema().identity(target.pool()).await?;
    let relaying = OutboxRelay::spawn(sender.login().into(), [(HOME.to_owned(), target.login().into())]);
    let lead = |jobs: &Jobs| relaying.connect(FORMER.to_owned(), jobs.login().into());
    let sent = Cell::new(0_usize);
    let sending = async {
        loop {
            if let Err(failure) = sender.send(ORDERS, sent.get()).await {
                break failure;
            }
            sent.update(|count| count + 1);
        }
    };
    let following = async {
        lead(&source);
        until(source.pool(), "EXISTS (SELECT FROM jobs.job)").await?;
        if leads_on {
            relaying.disconnect(FORMER);
        }
        let (trial, queue) = (Trial::between(&source, &target), stored(ORDERS, None));
        let moved = trial.moving(&queue, async |moving| {
            let mut arrival = moving.run(Duration::ZERO).await?;
            if is_told {
                arrival.redirect(&Schema::default(), &mut connected(&sender.login()).await?).await?;
            }
            Ok(arrival.open().await?)
        });
        moved.await?;
        if leads_on {
            lead(&target);
        }
        until(sender.pool(), format!("(SELECT peer = '{origin}' FROM jobs.queue)")).await
    };
    tokio::select! {
        failure = sending => return Err(failure),
        followed = following => followed?,
    }
    until(sender.pool(), "NOT EXISTS (SELECT FROM jobs.outbox WHERE settled_at IS NULL)").await?;
    relaying.failures().wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    let mut arrived = target.payloads(ORDERS).await?.iter().map(|number| number.parse::<usize>()).collect::<Result<Vec<_>, _>>()?;
    arrived.sort_unstable();
    assert!(arrived.len() >= sent.get(), "{} of {} messages arrived", arrived.len(), sent.get());
    assert_eq!(arrived, (0..arrived.len()).collect::<Vec<_>>(), "each message at the new home, once");
    Ok(())
}

#[tokio::test]
async fn a_sender_to_another_database_keeps_its_destination() -> Result<(), Box<dyn Error>> {
    const ARCHIVE: &str = "archive";
    let (source, target, stranger) = (Jobs::of(&[local(ORDERS)]).await?, Jobs::of(&[]).await?, Jobs::of(&[relayed_to(ARCHIVE, ORDERS)]).await?);
    source.send(ORDERS, "paid").await?;
    let (trial, queue) = (Trial::between(&source, &target), stored(ORDERS, None));
    let refused = trial.moving(&queue, async |moving| Ok(moving.run(Duration::ZERO).await?.redirect(&Schema::default(), &mut connected(&stranger.login()).await?).await?));
    assert_matches!(refused.await, Err(MoveError::Store(refusal)) if refusal.code() == Some(ErrorCode::WrongQueueKind));
    assert_eq!(stranger.queue(ORDERS).find(stranger.pool()).await?.as_ref().and_then(|queue| queue.definition.destination()), Some(ARCHIVE));
    Ok(())
}
