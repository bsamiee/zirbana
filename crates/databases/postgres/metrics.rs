use itertools::{Itertools, chain, iproduct};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint};
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use strum::VariantNames;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Observation, Series, metrics, number};

use crate::pgbouncer::PoolerSample;
use crate::replication::RecoveryPoint;
use crate::statistics::{self, BackendStatus, DatabaseSample, Reading, ServerSample, SessionState, SlotState, WaitEventType, WalReceiverStatus, WalSenderState};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READINGS]

impl From<statistics::Instrument> for Instrument {
    fn from(instrument: statistics::Instrument) -> Self {
        match instrument {
            statistics::Instrument::Counter => Counter,
            statistics::Instrument::UpDownCounter => UpDownCounter,
            statistics::Instrument::Gauge => Gauge,
        }
    }
}

fn points(time: Timestamp, readings: &[Reading]) -> impl Iterator<Item = (Series, NumberDataPoint)> {
    readings.iter().flat_map(move |Reading { name, unit, instrument, value, attributes, start }| {
        let attributes = attributes.iter().map(|(key, value)| KeyValue::new(key.clone(), value.clone()));
        let value = value.as_u64().map(number).or_else(|| value.as_f64().map(Value::AsDouble));
        Observation { time, start: *start }.points(attributes, [(name.clone(), unit.clone(), (*instrument).into(), value)])
    })
}

// --- [SERVER]

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let current = Observation { time: self.time, start: None };
        let sessions = |name, key: &'static str, possible: &[&'static str], state: fn(&BackendStatus) -> &'static str| {
            let absent = iproduct!(self.databases.keys(), self.known(possible)).map(|(database, state)| ((database, *state), 0));
            let present = self.backends.iter().map(|row| ((&row.database, row.status.as_ref().map_or("unknown", state)), row.count));
            let counts = absent.chain(present).into_grouping_map().sum().into_iter().sorted();
            counts.flat_map(move |((database, state), total)| {
                current.points([KeyValue::new(DB_NAMESPACE, database.clone()), KeyValue::new(key, state)], [(name, "{process}", UpDownCounter, Some(number(total)))])
            })
        };
        let waits = [WaitEventType::VARIANTS, &["none"]].concat();
        let receiver = self
            .standby
            .iter()
            .flat_map(|standby| current.states("postgresql.wal_receiver.count", "{process}", "postgresql.wal_receiver.state", WalReceiverStatus::VARIANTS, standby.receiver.map(<&str>::from)));
        let slots = self.replication_slots.iter().map(|slot| <&str>::from(&slot.state));
        let senders = self.wal_senders.iter().map(|sender| sender.status.as_ref().map_or(WalSenderState::Unknown, |status| status.state).into());
        metrics(chain!(
            points(self.time, &self.readings),
            sessions("postgresql.backends", "postgresql.backend.state", SessionState::VARIANTS, |status| status.state.into()),
            sessions("postgresql.backend.waits", "postgresql.backend.wait_event.type", &waits, |status| status.wait_event_type.map_or("none", Into::into)),
            receiver,
            current.states("postgresql.replication.slot.count", "{slot}", "postgresql.replication.slot.state", SlotState::VARIANTS, slots),
            current.states("postgresql.wal_sender.count", "{process}", "postgresql.wal_sender.state", self.known(WalSenderState::VARIANTS), senders),
        ))
        .into_iter()
    }

    fn known<'states>(&self, states: &'states [&'static str]) -> &'states [&'static str] { self.oldest.as_ref().map_or(&[], |_| states) }
}

// --- [DATABASES]

impl DatabaseSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> { metrics(points(self.time, &self.readings)).into_iter() }
}

impl RecoveryPoint {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let age = self.archived_through.map(|through| Value::AsDouble(self.time.duration_since(through).as_secs_f64()));
        metrics(Observation { time: self.time, start: None }.points([], [("postgresql.archiver.recovery_point.age", "s", Gauge, age)])).into_iter()
    }
}

// --- [POOLER]

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let current = Observation { time: self.time, start: None };
        let pools = self.pools.iter().flat_map(|pool| {
            let labels = [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", pool.access.name(&pool.database), pool.user)), KeyValue::new(DB_NAMESPACE, pool.database.clone())];
            let whole = current.points(labels.clone(), [
                (DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter, Some(number(pool.waiting_clients))),
                ("pgbouncer.client.active", "{client}", UpDownCounter, Some(number(pool.active_clients))),
                ("pgbouncer.client.max_wait_duration", "s", Gauge, Some(Value::AsDouble(pool.oldest_wait.as_secs_f64()))),
                ("db.client.connection.limit", "{connection}", UpDownCounter, pool.limit.map(number)),
            ]);
            whole.chain([("used", pool.active_servers + pool.starting_servers), ("idle", pool.idle_servers)].into_iter().flat_map(move |(state, connections)| {
                let labels = chain!(labels.clone(), [KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)]);
                current.points(labels, [(DB_CLIENT_CONNECTION_COUNT, "{connection}", UpDownCounter, Some(number(connections)))])
            }))
        });
        let paused = current.points([], [("pgbouncer.database.paused", "{database}", UpDownCounter, Some(number(self.paused.len() as u64)))]);
        metrics(pools.chain(paused)).into_iter()
    }
}
