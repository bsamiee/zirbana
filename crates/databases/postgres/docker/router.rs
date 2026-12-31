use core::{net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::{join, join_all};
use itertools::{Either, Itertools};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, PgConnection, types::Text};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use crate::connection::{Access, Connection, Tls};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, LOCK_TIMEOUT};
use crate::pgbouncer::{Pooler, Route, Routes, Timeline, Traffic, entries};
use crate::replication::{Activity, Address, BootTime, MemberName, Reading, Routing, SWITCHOVER, Writer, expose};
use crate::roles::login_statement;
use crate::server::{LOCAL_COMMIT, Server, execute, identifier, poll};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(1);

const WATCHFUL_TURN: Duration = Duration::from_millis(200);

const ANSWER: Duration = Duration::from_secs(2);

const SERVING: &str = "pgbouncer router";

const DRAINED: &str = "pgbouncer router, drained";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Router {
    pub system: u64,
    pub timeline: u32,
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undrained {
    pub routers: BTreeSet<IpAddr>,
    pub transactions: usize,
}

type Answers = BTreeMap<MemberName, Result<Reading, Arc<PostgresError>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Serving,
    Waiting,
    Drained,
}

impl Phase {
    const fn session(self) -> &'static str {
        match self {
            Self::Serving | Self::Waiting => SERVING,
            Self::Drained => DRAINED,
        }
    }

    const fn turn(self) -> Duration {
        match self {
            Self::Serving => TURN,
            Self::Waiting | Self::Drained => WATCHFUL_TURN,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

impl Router {
    pub fn routes(&self, routing: &Routing, held: &Routes, now: BootTime) -> Routes {
        let (writer, traffic, serves_standbys) = match routing.writer() {
            Writer::Serving(name) => (self.members.get(name), Traffic::Open, true),
            Writer::Leaving(name) => (self.members.get(name), Traffic::Draining, true),
            Writer::Absent => (None, Traffic::Paused, true),
            Writer::Several(_) => (None, Traffic::Paused, false),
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
            let reader = max_staleness.filter(|_| serves_standbys).and_then(|age| routing.reader(age, now, distance)).and_then(|name| self.members.get(name));
            let reading = reader.map_or_else(|| writer.clone(), |member| lead(member, Traffic::Open));
            Some([(Access::Session, writer.clone()), (Access::Transaction, writer), (Access::Reading, reading)].map(|(access, route)| (access.name(database), route)))
        });
        Routes { timeline: Some(Timeline { system: self.system, id: routing.timeline() }), names: names.flatten().collect() }
    }

    pub async fn run(&self, pooler: &Pooler<'_>, mut report: impl FnMut(Result<RouterReport<'_>, &PostgresError>)) -> Result<!, PostgresError> {
        let logins = self.members.iter().map(|(name, MemberAddress { address: Address { host, resolved, port }, .. })| {
            let login = Connection { host, address: *resolved, port: *port, tls: &self.tls, user: &self.user, password: &self.password, .. };
            Ok::<_, PostgresError>((name, login.maintenance_options(LOCK_TIMEOUT)?.application_name(SERVING).disable_statement_logging()))
        });
        let logins = logins.collect::<Result<Vec<_>, _>>()?;
        (!logins.is_empty()).ok_or_else(|| PostgresError::refused("router", "names no member to ask"))?;
        let (answers, phase) = (watch::Sender::new(Answers::new()), watch::Sender::new(Phase::Serving));
        let asking = join_all(logins.iter().map(|(name, login)| ask(name, login, &answers, &phase)));
        let (ended, _) = join(self.attend(pooler, &answers, &phase, &mut report), asking).await;
        ended
    }

    async fn attend(&self, pooler: &Pooler<'_>, answers: &watch::Sender<Answers>, phase: &watch::Sender<Phase>, report: &mut impl FnMut(Result<RouterReport<'_>, &PostgresError>)) -> ! {
        let mut timeline = self.timeline;
        loop {
            let leading = pooler.with_console(async |console| self.lead((pooler, console), answers.subscribe(), phase, &mut timeline, report).await);
            let Err(lost) = leading.await;
            report(Err(&lost));
            sleep(TURN).await;
        }
    }

    async fn lead(
        &self,
        (pooler, console): (&Pooler<'_>, &mut PgConnection),
        mut answers: watch::Receiver<Answers>,
        phase: &watch::Sender<Phase>,
        timeline: &mut u32,
        report: &mut impl FnMut(Result<RouterReport<'_>, &PostgresError>),
    ) -> Result<!, PostgresError> {
        let mut followed = pooler.routes().await?.timeline;
        *timeline = followed.filter(|followed| followed.system == self.system).map_or(*timeline, |followed| followed.id.max(*timeline));
        let mut routing = Routing::new(self.system, *timeline, self.databases.values().flatten().max().copied().unwrap_or_default());
        answers.mark_changed();
        loop {
            let answering = async {
                answers.changed().await?;
                answers.wait_for(|answers| self.is_heard(answers, BootTime::now())).await.map(|answers| answers.clone())
            };
            let answered = answering.await.map_err(|ended| PostgresError::refused("router", ended))?;
            let (readings, silent): (BTreeMap<_, _>, BTreeMap<_, _>) = answered.into_iter().partition_map(|(name, answer)| match answer {
                Ok(reading) => Either::Left((name, reading)),
                Err(failure) => Either::Right((name, failure)),
            });
            routing = routing.observe(readings);
            *timeline = routing.timeline();
            let live = entries(console).await?;
            let held = live.iter().map(|(name, entry)| (name.clone(), entry.route.clone())).collect();
            let routes = self.routes(&routing, &Routes { timeline: followed, names: held }, BootTime::now());
            pooler.lead(console, (followed, &live), &routes).await?;
            followed = routes.timeline;
            let next = match routing.writer() {
                Writer::Serving(_) => Phase::Serving,
                Writer::Leaving(_) if routes.is_drained(&live) => Phase::Drained,
                Writer::Leaving(_) | Writer::Absent | Writer::Several(_) => Phase::Waiting,
            };
            phase.send_modify(|phase| *phase = next);
            report(Ok(RouterReport { routing: &routing, routes: &routes, silent: &silent }));
        }
    }

    fn is_heard(&self, answers: &Answers, now: BootTime) -> bool {
        const LONGEST: Duration = TURN.saturating_add(ANSWER).saturating_add(ANSWER);
        answers.len() == self.members.len() && answers.values().flatten().all(|reading| now.since(reading.asked) <= LONGEST)
    }
}

// --- [MEMBERS]

async fn ask(name: &MemberName, login: &PgConnectOptions, answers: &watch::Sender<Answers>, phase: &watch::Sender<Phase>) -> ! {
    const REST: &str = "SELECT set_config('application_name', $1, false), pg_sleep($2)";
    let silent = |_| Err(PostgresError::refused(format_args!("member `{name}`"), format_args!("does not answer within {ANSWER:?}")));
    let (mut held, mut turn) = (None::<PgConnection>, Duration::ZERO);
    loop {
        let session_name = phase.borrow().session();
        let answering = async {
            let kept = match held.take() {
                Some(mut session) => match sqlx::query(REST).bind(session_name).bind(turn.as_secs_f64()).execute(&mut session).await {
                    Ok(_) => Reading::observe(&mut session).await.ok().map(|reading| (session, reading)),
                    Err(_) => None,
                },
                None => {
                    sleep(turn).await;
                    None
                }
            };
            match kept {
                Some(kept) => Ok(kept),
                None => {
                    let mut session = login.connect().await?;
                    let reading = Reading::observe(&mut session).await?;
                    Ok::<_, PostgresError>((session, reading))
                }
            }
        };
        let answer;
        (held, answer) = match timeout(turn + ANSWER, answering).await.unwrap_or_else(silent) {
            Ok((session, reading)) => (Some(session), Ok(reading)),
            Err(failure) => (None, Err(Arc::new(failure))),
        };
        turn = match &answer {
            Ok(Reading { activity: Activity::Leaving, .. }) => WATCHFUL_TURN,
            Ok(Reading { activity: Activity::Writing | Activity::Following, .. }) | Err(_) => phase.borrow().turn(),
        };
        answers.send_modify(|answers| drop(answers.insert(name.clone(), answer)));
    }
}

// --- [SERVER]

pub(super) fn privileges(user: &str) -> String {
    let name = identifier(user);
    let grants = format!("GRANT pg_read_all_stats TO {name}; GRANT CONNECT ON DATABASE {ADMINISTRATOR} TO {name}");
    let quiet = format!("ALTER ROLE {name} SET log_min_duration_statement = -1; ALTER ROLE {name} SET pg_stat_statements.track = 'none'");
    format!("{grants}; {quiet}")
}

impl Server<'_> {
    pub async fn issue_router_login(&self, user: &str, password: &SecretString) -> Result<(), PostgresError> {
        self.with_cluster(ADMINISTRATOR, async |connection| {
            let verb = self.own_role(connection, user).await?.map_or("CREATE", |_| "ALTER");
            let login = login_statement(verb, user, password, self.owner);
            Ok(execute(connection, format!("{LOCAL_COMMIT}; {login}; {}", privileges(user))).await?)
        })
        .await
    }

    pub async fn with_poolers_drained<T, E: From<PostgresError>>(&self, within: Duration, run: impl AsyncFnOnce(Undrained) -> Result<T, E>) -> Result<T, E> {
        const SESSIONS: &str = "
            SELECT host(client_addr), application_name = $1, coalesce(query_start, backend_start) > statement_timestamp() - make_interval(secs => $3) FROM pg_catalog.pg_stat_activity
            WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() AND application_name <> $2 AND (application_name = $1 OR xact_start IS NOT NULL)";
        let switching = self.with_session(ADMINISTRATOR, async |connection| {
            sqlx::query("SELECT pg_catalog.pg_advisory_lock($1)").bind(SWITCHOVER).execute(&mut *connection).await?;
            let draining = poll(within, async || {
                let reading = sqlx::query_as::<_, (Option<Text<IpAddr>>, bool, bool)>(SESSIONS).bind(SERVING).bind(DRAINED).bind((TURN + ANSWER).as_secs_f64());
                let sessions = reading.fetch_all(&mut *connection).await?;
                let undrained = Undrained {
                    routers: sessions.iter().filter(|(_, is_router, _)| *is_router).filter_map(|(address, ..)| address.as_ref().map(|address| address.0)).collect(),
                    transactions: sessions.iter().filter(|(_, is_router, _)| !is_router).count(),
                };
                Ok(match sessions.iter().filter(|(_, is_router, is_asking)| *is_router && *is_asking).count() {
                    0 => Ok(undrained),
                    1.. => Err(undrained),
                })
            });
            let undrained = draining.await?.or_else(|undrained| undrained.ok_or_else(|| PostgresError::refused("server", format_args!("does not name its sessions within {within:?}"))))?;
            Ok(run(undrained).await)
        });
        switching.await?
    }
}
