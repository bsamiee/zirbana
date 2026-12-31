use core::cell::RefCell;
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{error::Report, io};

use futures::future::{OptionFuture, join};
use futures::stream::{self, FuturesUnordered};
use futures::{Stream, StreamExt};
use itertools::Either;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, timeout_at};
use tokio_stream::StreamMap;

use crate::checks::CheckError;
use crate::supervision::Check;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "manager")]
mod services;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROBES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Liveness {
    pub question: Question,
    pub every: Duration,
    pub within: Duration,
    pub failures: NonZero<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Question {
    Check(Check),
    Response(NonZero<u16>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Probes {
    pub liveness: Liveness,
    pub readiness: Option<Check> = None,
    pub starts_within: Duration = Duration::from_mins(1),
}

impl Probes {
    pub fn started(&self, state: State, now: Instant) -> State {
        const LONGEST: Duration = Duration::from_mins(5);
        let within = self.starts_within;
        let patience = within.saturating_mul(2_u32.saturating_pow(state.restarts.saturating_sub(1))).min(within.max(LONGEST));
        State { stage: Stage::Starting { until: now + patience }, ..state }
    }

    pub fn restarted(&self, state: State, now: Instant) -> State { self.started(State { restarts: state.restarts.saturating_add(1), ..state }, now) }

    pub const fn is_hung(&self, state: State) -> bool { matches!(state.stage, Stage::Serving { failures } if failures >= self.liveness.failures.get()) }

    async fn ask<P: Programs>(&self, state: State, programs: &P, id: &str, process: &Process) -> Option<Result<(), CheckError<P::Error>>> {
        const PING: &[u8] = b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let until = Instant::now() + self.liveness.within;
        let question = match (state.stage, &self.readiness, &self.liveness.question) {
            (Stage::Starting { .. }, Some(check), _) | (_, _, Question::Check(check)) => Either::Left(check),
            (_, _, Question::Response(port)) => Either::Right(port),
        };
        let asking = async |address: IpAddr| -> Option<Result<(), CheckError<P::Error>>> {
            let connect = async |port: NonZero<u16>| {
                let address = SocketAddr::new(address, port.get());
                Ok::<_, io::Error>((address, TcpStream::connect(address).await?))
            };
            match question {
                Either::Left(check) => Some(check.ask(until, async |port| Ok(connect(port).await?), async |words| programs.execute(id, words).await).await),
                Either::Right(port) => match timeout_at(until, connect(*port)).await {
                    Ok(Err(_)) => None,
                    Err(silent) => Some(Err(silent.into())),
                    Ok(Ok((_, mut stream))) => {
                        let answering = async {
                            if stream.write_all(PING).await.is_ok() {
                                drop(stream.read_u8().await);
                            }
                        };
                        Some(timeout_at(until, answering).await.map_err(CheckError::from))
                    }
                },
            }
        };
        match (process.address, question) {
            (Some(address), _) => asking(address).await,
            (None, Either::Left(Check::Command(_))) => asking(Ipv4Addr::LOCALHOST.into()).await,
            (None, Either::Left(Check::Tcp(_) | Check::Http { .. } | Check::Grpc { .. }) | Either::Right(_)) => {
                let answers = join(asking(Ipv6Addr::LOCALHOST.into()), asking(Ipv4Addr::LOCALHOST.into())).await;
                <[_; 2]>::from(answers).into_iter().flatten().min_by_key(|answer| (answer.is_err(), matches!(answer, Err(CheckError::Reach(_)))))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub stage: Stage,
    pub has_passed: bool,
    pub restarts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Starting { until: Instant },
    Serving { failures: u32 },
}

impl State {
    pub fn judged(self, passes: bool, now: Instant) -> Self {
        match (self.stage, passes) {
            (Stage::Starting { until }, false) if now < until => self,
            (Stage::Starting { .. }, _) => Self { stage: Stage::Serving { failures: 0 }, ..self },
            (Stage::Serving { .. }, true) => Self { stage: Stage::Serving { failures: 0 }, has_passed: true, restarts: 0 },
            (Stage::Serving { failures }, false) => Self { stage: Stage::Serving { failures: failures.saturating_add(self.has_passed.into()) }, ..self },
        }
    }

    pub fn is_returning(self, now: Instant) -> bool { self.restarts == 1 && matches!(self.stage, Stage::Starting { until } if now < until) }
}

// --- [PROGRAMS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Kind {
    Container,
    Service,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Start {
    At(Timestamp),
    Process(NonZero<u32>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub name: String,
    pub start: Start,
    pub address: Option<IpAddr> = None,
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Listed(BTreeSet<String>),
    Started(String),
    Stopped(String),
    Removed(String),
}

#[expect(async_fn_in_trait, reason = "A watchdog asks all of its programs on the thread that started it")]
pub trait Programs {
    const KIND: Kind;

    type Error: Error + From<io::Error> + 'static;

    fn changes(&self) -> impl Stream<Item = Change>;

    async fn probes(&self, id: &str) -> Result<Option<Probes>, Self::Error>;

    async fn observe(&self, id: &str) -> Result<Option<Process>, Self::Error>;

    async fn execute(&self, id: &str, words: &NEVec<String>) -> Result<(), Self::Error>;

    async fn restart(&self, id: &str) -> Result<(), Self::Error>;
}

// --- [RECORDS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Records(BTreeMap<Kind, BTreeMap<String, Record>>);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Record {
    pub name: String,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    pub restarts: u32,
    pub passed: Liveness,
    pub last: Option<Restarted>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Restarted {
    pub at: Timestamp,
    pub start: Start,
    pub reason: String,
}

impl Records {
    pub fn of(&self, kind: Kind) -> &BTreeMap<String, Record> { self.0.get(&kind).unwrap_or(const { &BTreeMap::new() }) }

    pub fn iter(&self) -> impl Iterator<Item = &Record> { self.0.values().flat_map(BTreeMap::values) }

    fn change(&mut self, kind: Kind) -> &mut BTreeMap<String, Record> { self.0.entry(kind).or_default() }
}

// --- [WATCHDOG]

#[derive(Debug, Clone)]
struct Watched {
    process: Option<Process>,
    state: State,
}

#[derive(Debug)]
pub struct Watchdog {
    records: watch::Sender<Records>,
    watched: RefCell<BTreeMap<(Kind, String), Watched>>,
}

impl From<Records> for Watchdog {
    fn from(records: Records) -> Self { Self { records: watch::Sender::new(records), watched: RefCell::default() } }
}

impl Watchdog {
    pub const PAUSE: Duration = Duration::from_secs(5);

    pub fn records(&self) -> watch::Receiver<Records> { self.records.subscribe() }

    pub async fn supervise<P: Programs>(&self, programs: &P) {
        let watch = |id: &str| {
            let id = id.to_owned();
            stream::once(async move { self.watch(programs, &id).await }).boxed_local()
        };
        let (mut changes, mut watches, mut restarting) = (pin!(programs.changes()), StreamMap::new(), FuturesUnordered::new());
        loop {
            tokio::select! {
                Some(change) = changes.next() => match change {
                    Change::Listed(ids) => {
                        self.retain::<P>(|id| ids.contains(id));
                        watches = ids.iter().map(|id| (id.clone(), watch(id))).collect();
                    }
                    Change::Started(id) => drop(watches.insert(id.clone(), watch(&id))),
                    Change::Stopped(id) => drop(watches.remove(&id)),
                    Change::Removed(id) => {
                        self.retain::<P>(|known| *known != id);
                        drop(watches.remove(&id));
                    }
                },
                Some((id, reason)) = watches.next() => restarting.extend(reason.map(|reason| self.restart(programs, id, reason))),
                Some(id) = restarting.next() => drop(watches.insert(id.clone(), watch(&id))),
            }
        }
    }

    fn retain<P: Programs>(&self, is_present: impl Fn(&String) -> bool) {
        self.watched.borrow_mut().retain(|(kind, id), _| *kind != P::KIND || is_present(id));
        self.records.send_if_modified(|records| records.change(P::KIND).extract_if(.., |id, _| !is_present(id)).count() > 0);
    }

    // --- [LIVENESS]

    async fn watch<P: Programs>(&self, programs: &P, id: &str) -> Option<String> {
        loop {
            let watching = async { OptionFuture::from(programs.probes(id).await?.map(async |probes| self.until_hung(programs, id, &probes).await)).await.transpose() };
            match watching.await {
                Ok(hung) => break hung,
                Err(error) => tracing::warn!(kind = %P::KIND, program = id, error = %Report::new(error), "could not watch a program"),
            }
            sleep(Self::PAUSE).await;
        }
    }

    async fn until_hung<P: Programs>(&self, programs: &P, id: &str, probes: &Probes) -> Result<String, P::Error> {
        let Liveness { every, failures, .. } = probes.liveness;
        let mut ticks = interval_at(Instant::now() + every, every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let Watched { mut process, mut state } = self.follow(programs, id, probes).await?;
        loop {
            ticks.tick().await;
            let asking = process.as_ref().map(|process| probes.ask(state, programs, id, process));
            let answer = OptionFuture::from(asking).await.flatten();
            if !matches!(answer, Some(Ok(()))) {
                let current = self.follow(programs, id, probes).await?;
                if current.process != process {
                    Watched { process, state } = current;
                    continue;
                }
            }
            let (Some(process), Some(answer)) = (&process, answer) else { continue };
            let (now, former) = (Instant::now(), state);
            state = former.judged(answer.is_ok(), now);
            if state.has_passed && !former.has_passed {
                self.pass::<P>(id, process, &probes.liveness);
            }
            let is_alone = self.watched.borrow().iter().all(|((kind, other), watched)| *kind == P::KIND && other == id || !watched.state.is_returning(now));
            let hung = answer.err().filter(|_| is_alone && probes.is_hung(state));
            state = if hung.is_some() { probes.restarted(state, now) } else { state };
            self.watched.borrow_mut().entry((P::KIND, id.to_owned())).and_modify(|watched| watched.state = state);
            if let Some(failure) = hung {
                break Ok(format!("{failures} liveness probes in a row failed, the last one as {}", Report::new(failure)));
            }
        }
    }

    async fn follow<P: Programs>(&self, programs: &P, id: &str, probes: &Probes) -> Result<Watched, P::Error> {
        let process = programs.observe(id).await?;
        let mut programs = self.watched.borrow_mut();
        let watched = programs.entry((P::KIND, id.to_owned())).or_insert_with(|| {
            let has_passed = self.records.borrow().of(P::KIND).get(id).is_some_and(|record| record.passed == probes.liveness);
            Watched { process: None, state: State { stage: Stage::Serving { failures: 0 }, has_passed, restarts: 0 } }
        });
        if watched.process != process {
            *watched = Watched { process, state: probes.started(watched.state, Instant::now()) };
        }
        Ok(watched.clone())
    }

    fn pass<P: Programs>(&self, id: &str, Process { name, labels, .. }: &Process, probe: &Liveness) {
        self.records.send_modify(|records| {
            let record = Record { name: name.clone(), labels: labels.clone(), restarts: 0, passed: probe.clone(), last: None };
            records.change(P::KIND).entry(id.to_owned()).or_insert(record).passed = probe.clone();
        });
    }

    // --- [RESTARTS]

    async fn restart<P: Programs>(&self, programs: &P, id: String, reason: String) -> String {
        let restarting = async {
            programs.restart(&id).await?;
            programs.observe(&id).await
        };
        match restarting.await {
            Ok(Some(Process { name, start, .. })) => {
                tracing::warn!(kind = %P::KIND, program = name, %reason, "restarted a program that hangs");
                self.records.send_modify(|records| {
                    records.change(P::KIND).entry(id.clone()).and_modify(|record| {
                        record.restarts = record.restarts.saturating_add(1);
                        record.last = Some(Restarted { at: Timestamp::now(), start, reason });
                    });
                });
            }
            Ok(None) => tracing::warn!(kind = %P::KIND, program = id, %reason, "a program that hangs stays down, as somebody stopped it"),
            Err(error) => tracing::warn!(kind = %P::KIND, program = id, %reason, error = %Report::new(error), "could not restart a program that hangs"),
        }
        id
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "manager")]
pub use services::{Services, Supervised};
