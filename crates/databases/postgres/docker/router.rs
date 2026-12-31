use core::{net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::{OptionFuture, join, join_all};
use itertools::{Either, Itertools};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, PgConnection, types::Json};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use crate::connection::{Access, Connection, Tls};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, LOCK_TIMEOUT};
use crate::pgbouncer::{Live, Pooler, Route, Routes, Traffic};
use crate::replication::{Activity, Address, BootTime, MemberName, Reading, Routing, SWITCHOVER, Timeline, expose};
use crate::server::{Server, poll};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(1);

const WATCHFUL_TURN: Duration = Duration::from_millis(200);

const ANSWER: Duration = Duration::from_secs(2);

const SERVING: &str = "pgbouncer router";

const DRAINED: &str = "pgbouncer router, drained";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Router {
    pub timeline: Timeline,
    pub members: BTreeMap<MemberName, MemberAddress>,
    pub databases: BTreeMap<String, Option<Duration>>,
    pub user: String,
    #[serde(serialize_with = "expose")]
    pub password: SecretString,
    pub tls: Tls,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberAddress {
    pub address: Address,
    pub distance: u32 = 0,
}

#[derive(Debug)]
pub struct RouterReport<'turn> {
    pub routing: &'turn Routing,
    pub routes: &'turn Routes,
    pub silent: &'turn BTreeMap<MemberName, Arc<PostgresError>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Undrained {
    pub routers: BTreeSet<IpAddr>,
    pub transactions: usize,
}

struct Pace {
    session: &'static str = SERVING,
    turn: Duration = WATCHFUL_TURN,
}

struct Polling {
    answers: watch::Sender<BTreeMap<MemberName, Result<Reading, Arc<PostgresError>>>>,
    pace: watch::Sender<Pace>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

impl Router {
    pub fn routes(&self, routing: &Routing, held: &Routes, now: BootTime) -> Routes {
        let (writer, traffic) = match routing.writers().as_slice() {
            [(name, Activity::Writing)] => (self.members.get(*name), Traffic::Open),
            [(name, Activity::Leaving)] => (self.members.get(*name), Traffic::Draining),
            _ => (None, Traffic::Paused),
        };
        let lead = |MemberAddress { address, .. }: &MemberAddress, traffic| Route { host: address.host.clone(), port: address.port, traffic };
        let names = self.databases.iter().filter_map(|(database, max_staleness)| {
            let [last, last_read] = [Access::Session, Access::Reading].map(|access| held.names.get(&access.name(database)));
            let former = || last.map(|route| Route { traffic, ..route.clone() }).or_else(|| Some(lead(self.members.values().next()?, traffic)));
            let writer = writer.map(|member| lead(member, traffic)).or_else(former)?;
            let distance = |name: &MemberName| {
                let member = self.members.get(name);
                let is_current = member.zip(last_read).is_some_and(|(MemberAddress { address, .. }, route)| (&address.host, address.port) == (&route.host, route.port));
                (member.map_or(u32::MAX, |member| member.distance), !is_current)
            };
            let reader = max_staleness.and_then(|age| routing.reader(age, now, distance)).and_then(|name| self.members.get(name));
            let reading = reader.map_or_else(|| writer.clone(), |member| lead(member, Traffic::Open));
            Some([(Access::Session, writer.clone()), (Access::Transaction, writer), (Access::Reading, reading)].map(|(access, route)| (access.name(database), route)))
        });
        Routes { timeline: Some(routing.timeline()), names: names.flatten().collect() }
    }

    pub async fn run(&self, pooler: &Pooler<'_>, mut report: impl FnMut(Result<RouterReport<'_>, &PostgresError>)) -> Result<!, PostgresError> {
        let logins = self.members.iter().map(|(name, MemberAddress { address: Address { host, resolved, port }, .. })| {
            let login = Connection { host, address: *resolved, port: *port, tls: &self.tls, user: &self.user, password: &self.password, .. };
            Ok::<_, PostgresError>((name, login.maintenance_options(LOCK_TIMEOUT)?.application_name(SERVING).disable_statement_logging()))
        });
        let logins = logins.collect::<Result<Vec<_>, _>>()?;
        (!logins.is_empty()).ok_or_else(|| PostgresError::refused("router", "names no member to ask"))?;
        let polling = Polling { answers: watch::Sender::new(BTreeMap::new()), pace: watch::Sender::new(Pace { turn: TURN, .. }) };
        let asking = join_all(logins.iter().map(|(name, login)| polling.ask(name, login)));
        let (ended, _) = join(self.attend(pooler, &polling, &mut report), asking).await;
        ended
    }

    async fn attend(&self, pooler: &Pooler<'_>, polling: &Polling, report: &mut impl FnMut(Result<RouterReport<'_>, &PostgresError>)) -> ! {
        let mut timeline = self.timeline;
        loop {
            let leading = pooler.with_console(async |console| self.lead(pooler, console, polling, &mut timeline, report).await);
            let Err(lost) = leading.await;
            report(Err(&lost));
            sleep(TURN).await;
        }
    }

    async fn lead(
        &self,
        pooler: &Pooler<'_>,
        console: &mut PgConnection,
        polling: &Polling,
        timeline: &mut Timeline,
        report: &mut impl FnMut(Result<RouterReport<'_>, &PostgresError>),
    ) -> Result<!, PostgresError> {
        let mut written = pooler.settled_routes().await?;
        timeline.id = written.timeline.filter(|followed| followed.system == timeline.system).map_or(timeline.id, |followed| followed.id.max(timeline.id));
        let mut routing = Routing::new(*timeline, self.databases.values().flatten().max().copied().unwrap_or_default());
        let mut answers = polling.answers.subscribe();
        answers.mark_changed();
        loop {
            let answering = async {
                answers.changed().await?;
                answers.wait_for(|answers| self.is_heard(answers)).await.map(|answers| answers.clone())
            };
            let answered = answering.await.map_err(|ended| PostgresError::refused("router", ended))?;
            let (readings, silent): (BTreeMap<_, _>, BTreeMap<_, _>) = answered.into_iter().partition_map(|(name, answer)| match answer {
                Ok(reading) => Either::Left((name, reading)),
                Err(failure) => Either::Right((name, failure)),
            });
            routing = routing.observe(readings);
            *timeline = routing.timeline();
            let live = Live::read(console).await?;
            let routes = self.routes(&routing, &live.routes, BootTime::now());
            pooler.lead(console, &live, &written, &routes).await?;
            let next = match routing.writers().as_slice() {
                [(_, Activity::Writing)] => Pace { turn: TURN, .. },
                [(_, Activity::Leaving)] if routes.is_drained(&live) => Pace { session: DRAINED, .. },
                _ => Pace { .. },
            };
            polling.pace.send_modify(|pace| *pace = next);
            report(Ok(RouterReport { routing: &routing, routes: &routes, silent: &silent }));
            written = routes;
        }
    }

    fn is_heard(&self, answers: &BTreeMap<MemberName, Result<Reading, Arc<PostgresError>>>) -> bool {
        const LONGEST: Duration = TURN.saturating_add(ANSWER).saturating_add(ANSWER);
        let now = BootTime::now();
        answers.len() == self.members.len() && answers.values().flatten().all(|reading| now.since(reading.asked) <= LONGEST)
    }
}

// --- [MEMBERS]

impl Polling {
    async fn ask(&self, name: &MemberName, login: &PgConnectOptions) -> ! {
        const REST: &str = "SELECT set_config('application_name', $1, false), pg_sleep($2)";
        let silent = |_| Err(PostgresError::refused(format_args!("member `{name}`"), format_args!("does not answer within {ANSWER:?}")));
        let read = async |mut session: PgConnection| Ok::<_, PostgresError>((Reading::observe(&mut session).await?, session));
        let (mut held, mut turn) = (None::<PgConnection>, Duration::ZERO);
        loop {
            let session_name = self.pace.borrow().session;
            let answering = async {
                let kept = match held.take() {
                    Some(mut session) => {
                        let rested = sqlx::query(REST).bind(session_name).bind(turn.as_secs_f64()).execute(&mut session).await;
                        OptionFuture::from(rested.ok().map(|_| read(session))).await.and_then(Result::ok)
                    }
                    None => {
                        sleep(turn).await;
                        None
                    }
                };
                match kept {
                    Some(kept) => Ok(kept),
                    None => read(login.connect().await?).await,
                }
            };
            let answer;
            (held, answer) = match timeout(turn + ANSWER, answering).await.unwrap_or_else(silent) {
                Ok((reading, session)) => (Some(session), Ok(reading)),
                Err(failure) => (None, Err(Arc::new(failure))),
            };
            turn = match &answer {
                Ok(Reading { activity: Activity::Leaving, .. }) => WATCHFUL_TURN,
                Ok(Reading { activity: Activity::Writing | Activity::Following, .. }) | Err(_) => self.pace.borrow().turn,
            };
            self.answers.send_modify(|answers| drop(answers.insert(name.clone(), answer)));
        }
    }
}

// --- [SERVER]

impl Server<'_> {
    pub async fn with_poolers_drained<T, E: From<PostgresError>>(&self, within: Duration, run: impl AsyncFnOnce(Undrained) -> Result<T, E>) -> Result<T, E> {
        const SESSIONS: &str = "
            SELECT jsonb_build_object('routers', coalesce(jsonb_agg(DISTINCT host(client_addr)) FILTER (WHERE is_router AND client_addr IS NOT NULL), '[]'),
                'transactions', count(*) FILTER (WHERE NOT is_router)), coalesce(bool_or(is_router AND asked > statement_timestamp() - make_interval(secs => $3)), false)
            FROM (
                SELECT client_addr, application_name = $1 AS is_router, coalesce(query_start, backend_start) AS asked FROM pg_catalog.pg_stat_activity
                WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() AND application_name <> $2 AND (application_name = $1 OR xact_start IS NOT NULL)
            ) sessions";
        let switching = self.with_cluster(ADMINISTRATOR, async |connection| {
            sqlx::query("SELECT pg_catalog.pg_advisory_lock($1)").bind(SWITCHOVER).execute(&mut *connection).await?;
            let draining = poll(within, async || {
                let reading = sqlx::query_as::<_, (Json<Undrained>, bool)>(SESSIONS).bind(SERVING).bind(DRAINED).bind((TURN + ANSWER).as_secs_f64());
                let (Json(undrained), is_asked) = reading.fetch_one(&mut *connection).await?;
                Ok(if is_asked { Err(undrained) } else { Ok(undrained) })
            });
            let undrained = draining.await?.or_else(|undrained| undrained.ok_or_else(|| PostgresError::refused("server", format_args!("does not name its sessions within {within:?}"))))?;
            Ok(run(undrained).await)
        });
        switching.await?
    }
}
