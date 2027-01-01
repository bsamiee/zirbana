#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;
use core::future::{pending, ready};
use core::net::Ipv4Addr;
use core::{mem, num::NonZero, slice, time::Duration};
use std::collections::BTreeMap;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{io, sync::Arc};

use axum::body::{Body, Bytes};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use futures::stream::{self, StreamExt};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::{task::JoinSet, time::Instant};
use zirbana_faults::{Failpoint, wire::served};
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, DeliveryReport, Evaluation, Notification, Occurrence, Peers, Receiver, Severity, Silence};
use zirbana_monitoring::probes::ProbeIdentity;
use zirbana_monitoring::storage::StoreError;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;
mod contact;
mod deliveries;
mod objectives;
mod peers;
mod probes;
mod rules;
mod storage;

// --- [TYPES] ---------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

// --- [RECEIVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Webhook,
    Slack,
    PagerDuty,
    Mail,
}

impl Transport {
    fn receiver(self, name: &str, endpoint: &str, timeout: Duration) -> Result<Receiver, Failure> {
        let receiver = match self {
            Self::Webhook => Receiver::webhook(name, endpoint.parse()?, HeaderMap::new(), timeout),
            Self::Slack => Receiver::slack(name, endpoint.parse()?, timeout),
            Self::PagerDuty => Receiver::pagerduty(name, Some(endpoint.parse()?), "key".to_owned().into(), timeout),
            Self::Mail => Receiver::mail(name, &endpoint.to_owned().into(), "Shop <alerts@example.com>", "ann@example.com", timeout),
        };
        Ok(receiver?)
    }
}

#[derive(Debug, Clone, Copy, Default)]
enum Answer {
    #[default]
    Taken,
    Status(&'static str),
    Later,
    Never,
}

#[derive(Debug)]
struct Request {
    key: Option<String>,
    content: Value,
    arrived: Instant,
}

#[derive(Debug, Default)]
struct InboxState {
    answer: Answer,
    point: Option<Arc<Failpoint>>,
    requests: Vec<Request>,
}

#[derive(Debug, Clone, Default)]
struct Inbox(Arc<Mutex<InboxState>>);

impl Inbox {
    fn state(&self) -> MutexGuard<'_, InboxState> { self.0.lock() }
    fn requests(&self) -> Vec<Request> { mem::take(&mut self.state().requests) }
    fn notifications(&self) -> Vec<Notification> { self.requests().into_iter().filter_map(|request| Notification::deserialize(request.content).ok()).collect() }

    async fn serve(&self, transport: Transport) -> io::Result<(String, JoinSet<io::Result<()>>)> {
        let inbox = self.clone();
        if transport != Transport::Mail {
            return served(Router::new().fallback(move |headers: HeaderMap, message: Json<Value>| inbox.clone().answer(headers, message))).await;
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let endpoint = format!("smtp://{}", listener.local_addr()?);
        let relay = async move {
            let mut sessions = JoinSet::new();
            loop {
                sessions.spawn(inbox.clone().relay(listener.accept().await?.0));
            }
        };
        Ok((endpoint, JoinSet::from_iter([relay])))
    }

    fn receive(&self, key: Option<String>, content: Value) -> (Answer, Option<Arc<Failpoint>>) {
        let mut state = self.state();
        state.requests.push(Request { key, content, arrived: Instant::now() });
        (state.answer, state.point.clone())
    }

    async fn answer(self, headers: HeaderMap, Json(message): Json<Value>) -> Response {
        let incident = message.get("dedup_key").and_then(Value::as_str).map(str::to_owned);
        let key = headers.get("idempotency-key").and_then(|key| key.to_str().ok()).map(str::to_owned).or_else(|| incident.clone());
        let (answer, point) = self.receive(key, message);
        if let Some(point) = point
            && point.call(ready(Ok::<_, StatusCode>(())), StatusCode::default).await.is_err()
        {
            return pending().await;
        }
        match answer {
            Answer::Taken => incident.map_or_else(|| "ok".into_response(), |key| (StatusCode::ACCEPTED, Json(json!({ "status": "success", "dedup_key": key }))).into_response()),
            Answer::Status(line) => {
                let (status, reason) = line.split_once(' ').unwrap_or_default();
                let endless = stream::once(ready(Bytes::from_static(reason.as_bytes()))).chain(stream::repeat(Bytes::from_static(&[b' '; 1_024])));
                (StatusCode::from_bytes(status.as_bytes()).unwrap_or_default(), Body::from_stream(endless.map(Ok::<_, io::Error>))).into_response()
            }
            Answer::Later => (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "50")]).into_response(),
            Answer::Never => pending().await,
        }
    }

    async fn relay(self, stream: TcpStream) -> io::Result<()> {
        let mut session = BufReader::new(stream);
        let (mut reply, mut line) = ("220 relay", String::new());
        loop {
            session.write_all(format!("{reply}\r\n").as_bytes()).await?;
            line.clear();
            if session.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            reply = "250 ok";
            if line.starts_with("DATA") {
                session.write_all(b"354 go on\r\n").await?;
                let mut mail = String::new();
                while !mail.ends_with("\r\n.\r\n") && session.read_line(&mut mail).await? > 0 {}
                let key = mail.lines().find_map(|line| line.strip_prefix("Message-ID: ")).map(str::to_owned);
                reply = match self.receive(key, mail.into()).0 {
                    Answer::Taken => "250 queued",
                    Answer::Status(line) => line,
                    Answer::Later => "451 try later",
                    Answer::Never => pending().await,
                };
            }
        }
    }
}

// --- [MONITORS]

struct Site {
    folder: TempDir,
    telemetry: TelemetryStore,
    inbox: Inbox,
    endpoint: String,
    receiver: Receiver,
    _serving: JoinSet<io::Result<()>>,
}

impl Site {
    async fn open(transport: Transport) -> Result<Self, Failure> {
        let folder = cfg_select! {
            target_os = "linux" => TempDir::new_in("/dev/shm"),
            _ => TempDir::new(),
        }?;
        let (telemetry, inbox) = (TelemetryStore::new(&folder.path().join("telemetry.sqlite")), Inbox::default());
        let (endpoint, serving) = inbox.serve(transport).await?;
        let receiver = transport.receiver("oncall", &endpoint, REQUEST_TIMEOUT)?;
        Ok(Self { folder, telemetry, inbox, endpoint, receiver, _serving: serving })
    }

    fn monitor(&self, name: &str) -> Monitor<'_> { Monitor { site: self, store: MonitoringStore::new(&self.folder.path().join(name)) } }

    fn peers(&self) -> Peers<'_> {
        let origin = ServiceIdentity::new(PROBE.namespace, PROBE.environment, "monitor");
        Peers { telemetry: &self.telemetry, origin, definitions: &[SHOP], probes: &[], receivers: &[], wait: Duration::ZERO }
    }
}

#[derive(Debug)]
enum Event {
    Reading(AlertState),
    Acknowledgement,
    Silence(Silence),
    Delivery(Answer),
}

struct Monitor<'site> {
    site: &'site Site,
    store: MonitoringStore,
}

impl Monitor<'_> {
    async fn play(&self, events: &[(i64, Event)]) -> Result<(), Failure> {
        for (second, event) in events {
            let second = *second;
            match event {
                Event::Reading(state) => {
                    let evaluated = evaluation(WEB, second, "availability", [alert("availability", "cart", *state)]);
                    self.store.observe(&evaluated, slice::from_ref(&self.site.receiver)).await?;
                }
                Event::Acknowledgement =>
                    for open in self.occurrences(true).await? {
                        self.store.acknowledge_alert(open.id, at(second)).await?;
                    },
                Event::Silence(silence) => self.store.silence(silence).await?,
                Event::Delivery(answer) => {
                    self.site.inbox.state().answer = *answer;
                    self.deliver(second).await?;
                }
            }
        }
        Ok(())
    }

    async fn deliver(&self, second: i64) -> Result<DeliveryReport, StoreError> { self.store.deliver_to(SHOP, &self.site.receiver, at(second)).await }
    async fn occurrences(&self, active: bool) -> Result<Vec<Occurrence>, StoreError> { Ok(self.store.history(active, None, NonZero::<u32>::MAX, Timestamp::MIN).await?.alerts) }
}

// --- [VALUES] --------------------------------------------------------------------------

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "shop", environment: "production", name: "cart", location: "external" };
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const SHOP: &str = "shop";
const WEB: &str = "shop/web";

const FIRING: Event = Event::Reading(AlertState::Firing);
const ENDED: Event = Event::Reading(AlertState::Clear);
const TAKEN: Event = Event::Delivery(Answer::Taken);
const REFUSED: Event = Event::Delivery(Answer::Status("401 revoked"));
const UNCONFIRMED: Event = Event::Delivery(Answer::Status("503 overloaded"));

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decided(fires: impl Fn(bool) -> bool) -> AlertState {
    match [false, true].map(fires) {
        [true, true] => AlertState::Firing,
        [false, false] => AlertState::Clear,
        [true, false] | [false, true] => AlertState::Undetermined,
    }
}

fn at(second: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second) }

fn subject(name: &str) -> BTreeMap<String, String> { [("location", "external"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned())).into() }
fn alert(rule: &str, name: &str, state: AlertState) -> Alert<()> { Alert { rule: rule.to_owned(), subject: subject(name), state, severity: Severity::Warning, since: None, evidence: () } }
fn silence(created: i64, until: i64) -> Silence { Silence { definition: SHOP.to_owned(), rule: None, subject: BTreeMap::new(), until: at(until), created: at(created), reason: None } }

fn evaluation<Evidence>(definition: &str, second: i64, rule: &str, alerts: impl IntoIterator<Item = Alert<Evidence>>) -> Evaluation<Evidence> {
    Evaluation { definition: definition.to_owned(), through: at(second), rules: [rule.to_owned()].into(), alerts: alerts.into_iter().collect(), coverage: Coverage::default() }
}
