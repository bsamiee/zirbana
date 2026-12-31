#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;
use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{io, sync::Arc};

use axum::body::Bytes;
use axum::{Router, http::HeaderMap};
use jiff::{SignedDuration, Timestamp};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Deserializer;
use tempfile::TempDir;
use tokio::task::JoinSet;
use zirbana_faults::wire::served;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Coverage, Delivery, Evaluation, Notification, Occurrence, Receiver, Recipient, Severity};
use zirbana_monitoring::probes::ProbeIdentity;
use zirbana_monitoring::storage::StoreError;
use zirbana_monitoring::thresholds::{MetricRule, Reading, ThresholdState};
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;
mod contact;
mod deliveries;
mod objectives;
mod peers;
mod probes;
mod receivers;
mod schedules;
mod storage;
mod thresholds;

// --- [TYPES] ---------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

// --- [FIXTURES] ------------------------------------------------------------------------

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "shop", environment: "production", name: "cart", location: "external" };
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const SHOP: &str = "shop";

fn at(second: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second) }

fn decided(fires: impl Fn(bool) -> bool) -> AlertState {
    match [false, true].map(fires) {
        [true, true] => AlertState::Firing,
        [false, false] => AlertState::Clear,
        [true, false] | [false, true] => AlertState::Undetermined,
    }
}

// --- [ALERTS]

fn subject(name: &str) -> BTreeMap<String, String> { [("location", "external"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned())).into() }

fn alert(rule: &str, name: &str, state: AlertState) -> Alert<()> { Alert { rule: rule.to_owned(), subject: subject(name), state, severity: Severity::Warning, since: None, evidence: () } }

fn identity(definition: &str, rule: &str, name: &str) -> AlertIdentity { AlertIdentity { definition: definition.to_owned(), rule: rule.to_owned(), subject: subject(name) } }

fn evaluation<Evidence>(rule: &str, alerts: impl IntoIterator<Item = Alert<Evidence>>) -> Evaluation<Evidence> {
    Evaluation { rules: [rule.to_owned()].into(), alerts: alerts.into_iter().collect(), coverage: Coverage::default() }
}

fn availability(state: AlertState) -> Evaluation<()> { evaluation("availability", [alert("availability", "cart", state)]) }

fn metric(rule: &str, metric: &str) -> Result<MetricRule, Failure> {
    Ok(MetricRule { rule: rule.parse()?, metric: metric.to_owned(), origin: ServiceIdentity::default(), reading: Reading::Value, .. })
}

async fn evaluated(store: &MonitoringStore, metric: &MetricRule, telemetry: &TelemetryStore, second: i64) -> Result<Evaluation<ThresholdState>, StoreError> {
    let (evaluation, failures) = store.evaluate_metrics(SHOP, core::slice::from_ref(metric), telemetry, at(second)).await?;
    failures.into_iter().next().map_or(Ok(evaluation), Err)
}

// --- [STORES]

fn folder() -> io::Result<TempDir> {
    cfg_select! {
        target_os = "linux" => TempDir::new_in("/dev/shm"),
        _ => TempDir::new(),
    }
}

fn open_store() -> io::Result<(TempDir, MonitoringStore)> {
    let folder = folder()?;
    let store = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    Ok((folder, store))
}

async fn occurrences(store: &MonitoringStore, active: bool) -> Result<Vec<Occurrence>, StoreError> { Ok(store.history(active, None, NonZero::<u32>::MAX, Timestamp::MIN).await?.alerts) }

async fn deliveries(store: &MonitoringStore) -> Result<Vec<Delivery>, StoreError> {
    let recipients = occurrences(store, false).await?.into_iter().flat_map(|occurrence| occurrence.recipients.into_values());
    Ok(recipients.flat_map(|Recipient { firing, recovery, .. }| iter::once(firing).chain(recovery)).collect())
}

// --- [RECEIVERS]

#[derive(Debug, Default)]
struct ReceiverState {
    answer: StatusCode,
    reason: String,
    keys: Vec<String>,
    notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Default)]
struct Inbox(Arc<Mutex<ReceiverState>>);

impl Inbox {
    fn state(&self) -> MutexGuard<'_, ReceiverState> { self.0.lock() }

    fn told(&self) -> Vec<(String, bool)> { self.state().notifications.iter().map(|sent| (sent.alert.subject.get("name").cloned().unwrap_or_default(), sent.firing)).collect() }

    async fn served(&self) -> Result<([Receiver; 2], JoinSet<io::Result<()>>), Failure> {
        let inbox = self.clone();
        let answer = async move |headers: HeaderMap, body: Bytes| {
            let mut state = inbox.state();
            state.keys.extend(headers.get("idempotency-key").and_then(|key| key.to_str().ok()).map(str::to_owned));
            state.notifications.extend(Notification::deserialize(&mut Deserializer::from_slice(&body)));
            (state.answer, state.reason.clone())
        };
        let (endpoint, serving) = served(Router::new().fallback(answer)).await?;
        let receiver = |name| Ok::<_, Failure>(Receiver::webhook(name, format!("{endpoint}/{name}").parse()?, HeaderMap::new(), REQUEST_TIMEOUT)?);
        Ok(([receiver("oncall")?, receiver("archive")?], serving))
    }
}
