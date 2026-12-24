use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

use crate::pgbouncer::{Pool, PoolerSample};
use crate::statistics::{DatabaseActivity, LockActivity, ServerSample, WalSender};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVER]

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let series = move |name, unit| Series { time: self.time, start: None, name, unit };
        let gauge = |name, unit, value: Option<Value>| series(name, unit).reading(value?, Gauge);
        let current = |name, unit, value: Option<u64>| series(name, unit).reading(number(value?), UpDownCounter);
        let total = |name, unit, reset, value| Series { start: reset, ..series(name, unit) }.reading(number(value), Counter);
        let seconds = |name, elapsed: Option<f64>| gauge(name, "s", elapsed.map(Value::AsDouble));
        let bytes = |name, value: Option<u64>| gauge(name, "By", value.map(number));
        let age = |name, at: Option<Timestamp>| seconds(name, at.map(|at| self.time.duration_since(at).as_secs_f64()));
        let states = |name, unit, attribute: &'static str, counts: Vec<(String, u64)>| {
            let states = series(name, unit);
            states.metric(counts.into_iter().map(|(state, count)| states.point(number(count), [KeyValue::new(attribute, state)])).collect(), UpDownCounter)
        };
        let waits = |name, unit, read: fn(&LockActivity) -> Value| {
            let locks = series(name, unit);
            let points = self.lock_waits.iter().map(|(kind, held)| Series { start: held.reset, ..locks }.point(read(held), [KeyValue::new("lock_type", kind.clone())]));
            locks.metric(points.collect(), Counter)
        };
        let database = |name, unit, read: fn(&DatabaseActivity) -> u64, instrument| {
            let databases = series(name, unit);
            let points = self
                .databases
                .iter()
                .map(|(database, held)| Series { start: held.reset.filter(|_| instrument == Counter), ..databases }.point(number(read(held)), [KeyValue::new(DB_NAMESPACE, database.clone())]));
            databases.metric(points.collect(), instrument)
        };
        let client = |sender: &WalSender| KeyValue::new("replication_client", sender.client.clone());
        let delay = series("postgresql.replication.data_delay", "By");
        let delays = self.senders.iter().filter_map(|sender| Some(delay.point(number(sender.replay_lag_bytes?), [client(sender)]))).collect();
        let lag = series("postgresql.wal.delay", "s");
        let lags = self.senders.iter().flat_map(|sender| {
            let operations = [("write", sender.write_lag), ("flush", sender.flush_lag), ("replay", sender.replay_lag)];
            operations.into_iter().filter_map(move |(operation, elapsed)| Some(lag.point(Value::AsDouble(elapsed?), [KeyValue::new("operation", operation), client(sender)])))
        });
        let backends = series("postgresql.backends", "{process}");
        let processes = self.backends.iter().map(|held| {
            let attributes = [
                KeyValue::new(DB_NAMESPACE, held.database.clone()),
                KeyValue::new("postgresql.backend.type", held.kind.clone()),
                KeyValue::new("postgresql.backend.state", held.state.clone()),
                KeyValue::new("postgresql.backend.wait_event.type", held.wait_event_type.clone()),
            ];
            backends.point(number(held.count), attributes.into_iter().chain(held.role.clone().map(|role| KeyValue::new("postgresql.role.name", role))))
        });
        let slots = [("inactive", self.inactive_slots), ("invalid", self.invalid_slots)].map(|(state, count)| (state.to_owned(), count));
        let senders = self.senders.iter().counts_by(|sender| sender.state.clone().unwrap_or_else(|| "unknown".to_owned()));
        [
            gauge("postgresql.connection.max", "{connections}", Some(number(self.max_connections))),
            backends.metric(processes.collect(), UpDownCounter),
            seconds("postgresql.transaction.max_duration", self.oldest_transaction),
            seconds("postgresql.statement.max_duration", self.oldest_statement),
            current("postgresql.prepared_transaction.count", "{transaction}", Some(self.prepared.count)),
            seconds("postgresql.prepared_transaction.max_duration", self.prepared.oldest),
            waits("postgresql.lock.waits", "{wait}", |held| number(held.waits)),
            waits("postgresql.lock.wait_time", "s", |held| Value::AsDouble(held.wait_seconds)),
            waits("postgresql.lock.fastpath_exceeded", "{lock}", |held| number(held.fastpath_exceeded)),
            seconds("postgresql.lock.max_wait_duration", self.oldest_lock_wait.map(|wait| wait.waited)),
            current("postgresql.lock.blocker.count", "{backend}", self.oldest_lock_wait.map(|wait| wait.blocking_backends + u64::from(wait.prepared_blocker))),
            seconds("postgresql.lock.blocker.max_transaction_duration", self.oldest_lock_wait.and_then(|wait| wait.oldest_blocker_transaction)),
            database("postgresql.commits", "{commit}", |held| held.commits, Counter),
            database("postgresql.rollbacks", "{rollback}", |held| held.rollbacks, Counter),
            database("postgresql.blks_read", "{blks_read}", |held| held.blocks_read, Counter),
            database("postgresql.blks_hit", "{blks_hit}", |held| held.blocks_hit, Counter),
            database("postgresql.deadlocks", "{deadlock}", |held| held.deadlocks, Counter),
            database("postgresql.temp.io", "By", |held| held.temp_bytes, Counter),
            database("postgresql.database.transaction_age", "{transaction}", |held| held.transaction_age, Gauge),
            database("postgresql.database.multixact_age", "{multixact}", |held| held.multixact_age, Gauge),
            database("postgresql.db_size", "By", |held| held.size_bytes, UpDownCounter),
            delay.metric(delays, Gauge),
            lag.metric(lags.collect(), Gauge),
            states("postgresql.wal_sender.count", "{process}", "postgresql.wal_sender.state", senders.into_iter().map(|(state, count)| (state, count as u64)).collect()),
            states("postgresql.wal_receiver.count", "{process}", "postgresql.wal_receiver.state", self.wal_receiver.iter().map(|state| (state.clone(), 1)).collect()),
            states("postgresql.replication.slot.count", "{slot}", "postgresql.replication.slot.state", slots.into()),
            bytes("postgresql.replication.slot.retained_wal", self.retained_wal_bytes),
            bytes("postgresql.replication.slot.safe_wal", self.safe_wal_bytes),
            bytes("postgresql.wal.replay_backlog", self.replay_backlog_bytes),
            total("postgresql.wal.records", "{record}", self.wal.reset, self.wal.records),
            total("postgresql.wal.io", "By", self.wal.reset, self.wal.bytes),
            total("postgresql.wal.full_page_images", "{image}", self.wal.reset, self.wal.full_page_images),
            total("postgresql.wal.buffers_full", "{event}", self.wal.reset, self.wal.buffers_full),
            total("postgresql.archiver.archived", "{segment}", self.archives.reset, self.archives.archived),
            total("postgresql.archiver.failed", "{attempt}", self.archives.reset, self.archives.failed),
            age("postgresql.archiver.last_archive.age", self.archives.last_archive),
            age("postgresql.archiver.last_failure.age", self.archives.last_failure),
            states("postgresql.maintenance.count", "{operation}", "postgresql.maintenance.command", self.maintenance.clone().into_iter().collect()),
            current("postgresql.setting.pending_restart", "{setting}", Some(self.pending_restart)),
        ]
        .into_iter()
        .flatten()
    }
}

// --- [POOLER]

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let metric = |name, unit, instrument, read: fn(&Pool) -> Value| {
            let series = Series { time: self.time, start: None, name, unit };
            series.metric(self.entries.iter().map(|pool| series.point(read(pool), pool.labels())).collect(), instrument)
        };
        let connections = Series { time: self.time, start: None, name: DB_CLIENT_CONNECTION_COUNT, unit: "{connection}" };
        let states = self.entries.iter().flat_map(|pool| {
            let [active, idle, unchecked, login] = pool.servers;
            [("used", active + login), ("idle", idle + unchecked)]
                .map(|(state, count)| connections.point(number(count), pool.labels().into_iter().chain([KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)])))
        });
        [
            connections.metric(states.collect(), UpDownCounter),
            metric(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter, |pool| number(pool.clients[1])),
            metric("pgbouncer.client.active", "{client}", UpDownCounter, |pool| number(pool.clients[0])),
            metric("pgbouncer.client.max_wait_duration", "s", Gauge, |pool| Value::AsDouble(pool.oldest_wait.as_secs_f64())),
        ]
        .into_iter()
        .flatten()
    }
}

impl Pool {
    fn labels(&self) -> [KeyValue; 2] { [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", self.database, self.user)), KeyValue::new(DB_NAMESPACE, self.database.clone())] }
}
