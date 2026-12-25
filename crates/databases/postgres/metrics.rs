use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use crate::pgbouncer::PoolerSample;
use crate::statistics::{ServerSample, WalSender};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVER]

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let series = |name, unit, instrument| Series { time: self.time, start: None, name, unit, instrument };
        let since = |reset, name, unit| Series { start: reset, ..series(name, unit, Counter) };
        let reading = |name, unit, instrument, value: Option<Value>| Some(series(name, unit, instrument).point(value?, []));
        let current = |name, unit, value: Option<u64>| reading(name, unit, UpDownCounter, value.map(number));
        let total = |name, unit, reset, value| Some(since(reset, name, unit).point(number(value), []));
        let seconds = |name, elapsed: Option<f64>| reading(name, "s", Gauge, elapsed.map(Value::AsDouble));
        let bytes = |name, value: Option<u64>| reading(name, "By", Gauge, value.map(number));
        let age = |name, at: Option<Timestamp>| seconds(name, at.map(|at| self.time.duration_since(at).as_secs_f64()));
        let readings = [
            reading("postgresql.connection.max", "{connections}", Gauge, Some(number(self.max_connections))),
            seconds("postgresql.transaction.max_duration", self.oldest_transaction),
            seconds("postgresql.statement.max_duration", self.oldest_statement),
            current("postgresql.prepared_transaction.count", "{transaction}", Some(self.prepared.count)),
            seconds("postgresql.prepared_transaction.max_duration", self.prepared.oldest),
            seconds("postgresql.lock.max_wait_duration", self.oldest_lock_wait.map(|wait| wait.waited)),
            current("postgresql.lock.blocker.count", "{backend}", self.oldest_lock_wait.map(|wait| wait.blocking_backends + u64::from(wait.prepared_blocker))),
            seconds("postgresql.lock.blocker.max_transaction_duration", self.oldest_lock_wait.and_then(|wait| wait.oldest_blocker_transaction)),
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
            current("postgresql.setting.pending_restart", "{setting}", Some(self.pending_restart)),
        ];
        let backends = self.backends.iter().map(|held| {
            let attributes = [
                KeyValue::new(DB_NAMESPACE, held.database.clone()),
                KeyValue::new("postgresql.backend.type", held.kind.clone()),
                KeyValue::new("postgresql.backend.state", held.state.clone()),
                KeyValue::new("postgresql.backend.wait_event.type", held.wait_event_type.clone()),
            ];
            let role = held.role.clone().map(|role| KeyValue::new("postgresql.role.name", role));
            series("postgresql.backends", "{process}", UpDownCounter).point(number(held.count), attributes.into_iter().chain(role))
        });
        let locks = self.lock_waits.iter().flat_map(|(kind, held)| {
            [
                ("postgresql.lock.waits", "{wait}", number(held.waits)),
                ("postgresql.lock.wait_time", "s", Value::AsDouble(held.wait_seconds)),
                ("postgresql.lock.fastpath_exceeded", "{lock}", number(held.fastpath_exceeded)),
            ]
            .map(|(name, unit, value)| since(held.reset, name, unit).point(value, [KeyValue::new("lock_type", kind.clone())]))
        });
        let databases = self.databases.iter().flat_map(|(database, held)| {
            [
                (since(held.reset, "postgresql.commits", "{commit}"), held.commits),
                (since(held.reset, "postgresql.rollbacks", "{rollback}"), held.rollbacks),
                (since(held.reset, "postgresql.blks_read", "{blks_read}"), held.blocks_read),
                (since(held.reset, "postgresql.blks_hit", "{blks_hit}"), held.blocks_hit),
                (since(held.reset, "postgresql.deadlocks", "{deadlock}"), held.deadlocks),
                (since(held.reset, "postgresql.temp.io", "By"), held.temp_bytes),
                (series("postgresql.database.transaction_age", "{transaction}", Gauge), held.transaction_age),
                (series("postgresql.database.multixact_age", "{multixact}", Gauge), held.multixact_age),
                (series("postgresql.db_size", "By", UpDownCounter), held.size_bytes),
            ]
            .map(|(whole, value)| whole.point(number(value), [KeyValue::new(DB_NAMESPACE, database.clone())]))
        });
        let client = |sender: &WalSender| KeyValue::new("replication_client", sender.client.clone());
        let delays = self.senders.iter().filter_map(|sender| Some(series("postgresql.replication.data_delay", "By", Gauge).point(number(sender.replay_lag_bytes?), [client(sender)])));
        let lags = self.senders.iter().flat_map(|sender| {
            [("write", sender.write_lag), ("flush", sender.flush_lag), ("replay", sender.replay_lag)]
                .map(|(operation, elapsed)| Some(series("postgresql.wal.delay", "s", Gauge).point(Value::AsDouble(elapsed?), [KeyValue::new("operation", operation), client(sender)])))
        });
        let known = |states: &'static [&'static str]| self.has_monitor_privileges.then_some(states).unwrap_or_default();
        let senders = series("postgresql.wal_sender.count", "{process}", UpDownCounter).states(
            "postgresql.wal_sender.state",
            known(&["startup", "backup", "catchup", "streaming", "stopping"]),
            self.senders.iter().map(|sender| sender.state.as_deref().unwrap_or("unknown")),
        );
        let receiver = series("postgresql.wal_receiver.count", "{process}", UpDownCounter).states(
            "postgresql.wal_receiver.state",
            known(&["starting", "connecting", "streaming", "waiting", "restarting", "stopping", "stopped"]),
            self.wal_receiver.as_deref(),
        );
        let slots = [("inactive", self.inactive_slots), ("invalid", self.invalid_slots)]
            .map(|(state, count)| series("postgresql.replication.slot.count", "{slot}", UpDownCounter).point(number(count), [KeyValue::new("postgresql.replication.slot.state", state)]));
        let maintenance = self
            .maintenance
            .iter()
            .map(|(command, running)| series("postgresql.maintenance.count", "{operation}", UpDownCounter).point(number(*running), [KeyValue::new("postgresql.maintenance.command", command.clone())]));
        let server = readings.into_iter().flatten().chain(backends).chain(locks).chain(databases).chain(maintenance);
        metrics(server.chain(delays).chain(lags.flatten()).chain(senders).chain(receiver).chain(slots)).into_iter()
    }
}

// --- [POOLER]

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let series = |name, unit, instrument| Series { time: self.time, start: None, name, unit, instrument };
        let points = self.entries.iter().flat_map(|pool| {
            let ([active, waiting], [serving, idle, unchecked, login]) = (pool.clients, pool.servers);
            let labels = [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", pool.database, pool.user)), KeyValue::new(DB_NAMESPACE, pool.database.clone())];
            let connections = series(DB_CLIENT_CONNECTION_COUNT, "{connection}", UpDownCounter);
            [
                (connections, number(serving + login), Some("used")),
                (connections, number(idle + unchecked), Some("idle")),
                (series(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter), number(waiting), None),
                (series("pgbouncer.client.active", "{client}", UpDownCounter), number(active), None),
                (series("pgbouncer.client.max_wait_duration", "s", Gauge), Value::AsDouble(pool.oldest_wait.as_secs_f64()), None),
            ]
            .map(|(whole, value, state)| whole.point(value, labels.iter().cloned().chain(state.map(|state| KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)))))
        });
        metrics(points).into_iter()
    }
}
