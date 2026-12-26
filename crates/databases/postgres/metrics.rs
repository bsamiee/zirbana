use core::cmp::Reverse;

use itertools::{Itertools, chain, iproduct};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use crate::pgbouncer::PoolerSample;
use crate::statistics::{Backends, DatabaseSample, DatabaseSizes, ServerSample, SlotState};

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
        let age = |name, at: Option<Timestamp>| seconds(name, at.map(|at| self.time.duration_since(at).as_secs_f64()));
        let is_visible = self.has_monitor_privileges;
        let longest = |name, elapsed: Option<f64>| seconds(name, elapsed.or_else(|| is_visible.then_some(0.0)));
        let (wait, standby, archives) = (self.oldest_lock_wait.as_ref(), self.standby.as_ref(), self.archives.as_ref());
        let readings = [
            reading("postgresql.connection.max", "{connections}", Gauge, Some(number(self.max_connections))),
            reading("postgresql.connection.reserved", "{connections}", Gauge, Some(number(self.reserved_connections))),
            current("postgresql.role.connection_limit_reached", "{role}", is_visible.then_some(self.exhausted_roles.len() as u64)),
            longest("postgresql.transaction.max_duration", self.oldest_transaction.as_ref().and_then(|session| session.transaction)),
            longest("postgresql.statement.max_duration", self.oldest_statement.as_ref().and_then(|session| session.statement)),
            current("postgresql.prepared_transaction.count", "{transaction}", Some(self.prepared.len() as u64)),
            seconds("postgresql.prepared_transaction.max_duration", Some(self.prepared.first().map_or(0.0, |oldest| oldest.transaction))),
            longest("postgresql.lock.max_wait_duration", wait.map(|wait| wait.waited)),
            current("postgresql.lock.blocker.count", "{backend}", is_visible.then(|| wait.map_or(0, |wait| wait.blockers))),
            longest("postgresql.lock.blocker.max_transaction_duration", wait.and_then(|wait| wait.blocker.as_ref()?.transaction)),
            reading("postgresql.wal.replay_backlog", "By", Gauge, standby.and_then(|standby| standby.replay_backlog_bytes).map(number)),
            seconds("postgresql.wal.replay_delay", standby.and_then(|standby| standby.replay_delay)),
            total("postgresql.wal.records", "{record}", self.wal.reset, self.wal.records),
            total("postgresql.wal.io", "By", self.wal.reset, self.wal.bytes),
            total("postgresql.wal.full_page_images", "{image}", self.wal.reset, self.wal.full_page_images),
            total("postgresql.wal.buffers_full", "{event}", self.wal.reset, self.wal.buffers_full),
            archives.and_then(|archives| total("postgresql.archiver.archived", "{segment}", archives.reset, archives.archived)),
            archives.and_then(|archives| total("postgresql.archiver.failed", "{attempt}", archives.reset, archives.failed)),
            age("postgresql.archiver.last_archive.age", archives.and_then(|archives| archives.last_archive)),
            age("postgresql.archiver.last_failure.age", archives.and_then(|archives| archives.last_failure)),
            current("postgresql.setting.pending_restart", "{setting}", Some(self.pending_restart.len() as u64)),
        ];
        let known = |states: &'static [&'static str]| if is_visible { states } else { &[] };
        let occupied = chain!(self.databases.keys(), self.backends.iter().map(|held| &held.database)).unique();
        let backends = occupied.flat_map(|database| {
            let rows = self.backends.iter().filter(|row| row.database == *database).collect_vec();
            let counted = |name, key, listed: &'static [&'static str], read: fn(&Backends) -> &str| {
                let values = chain!(known(listed).iter().copied(), rows.iter().map(|row| read(row))).unique();
                let point = |value: &str| {
                    let count = rows.iter().filter(|row| read(row) == value).map(|row| row.count).sum();
                    series(name, "{process}", UpDownCounter).point(number(count), [KeyValue::new(DB_NAMESPACE, database.clone()), KeyValue::new(key, value.to_owned())])
                };
                values.map(point).collect_vec()
            };
            let conditions = &["starting", "active", "idle", "idle in transaction", "idle in transaction (aborted)", "fastpath function call", "disabled"];
            let waits = &["none", "Activity", "Buffer", "Client", "Extension", "IO", "IPC", "Lock", "LWLock", "Timeout"];
            chain!(
                counted("postgresql.backends", "postgresql.backend.state", conditions, |row| &row.state),
                counted("postgresql.backend.waits", "postgresql.backend.wait_event.type", waits, |row| &row.wait_event_type),
            )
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
            let totals = database_totals(self.time, held.reset, database, [held.commits, held.rollbacks, held.blocks_read, held.blocks_hit, held.deadlocks, held.temp_bytes]);
            let ages = [
                (series("postgresql.database.transaction_age", "{transaction}", Gauge), held.transaction_age),
                (series("postgresql.database.multixact_age", "{multixact}", Gauge), held.multixact_age),
            ]
            .map(|(whole, value)| whole.point(number(value), [KeyValue::new(DB_NAMESPACE, database.clone())]));
            totals.chain(ages)
        });
        let consumers = self
            .senders
            .iter()
            .sorted_by_key(|sender| (&sender.client, &sender.application, Reverse(sender.replay_lag_bytes)))
            .dedup_by(|behind, other| (&behind.client, &behind.application) == (&other.client, &other.application));
        let replication = consumers.flat_map(|sender| {
            let caught_up = (sender.replay_lag_bytes == Some(0)).then_some(0.0);
            let lag = |operation, elapsed: Option<f64>| (series("postgresql.wal.delay", "s", Gauge), elapsed.or(caught_up).map(Value::AsDouble), Some(KeyValue::new("operation", operation)));
            let delay = (series("postgresql.replication.data_delay", "By", Gauge), sender.replay_lag_bytes.map(number), None);
            [delay, lag("write", sender.write_lag), lag("flush", sender.flush_lag), lag("replay", sender.replay_lag)].map(|(whole, value, operation)| {
                let application = sender.application.clone().map(|application| KeyValue::new("postgresql.application_name", application));
                Some(whole.point(value?, chain!([KeyValue::new("replication_client", sender.client.clone())], application, operation)))
            })
        });
        let slots = self.slots.iter().flat_map(|slot| {
            [
                (series("postgresql.replication.slot.retained_wal", "By", Gauge), slot.retained_wal_bytes.map(number)),
                (series("postgresql.replication.slot.safe_wal", "By", Gauge), slot.safe_wal_bytes.map(number)),
                (series("postgresql.replication.slot.inactive_duration", "s", Gauge), slot.inactive.or((slot.state == SlotState::Active).then_some(0.0)).map(Value::AsDouble)),
            ]
            .map(|(whole, value)| Some(whole.point(value?, [KeyValue::new("postgresql.replication.slot.name", slot.name.clone())])))
        });
        let slot_states = [SlotState::Active, SlotState::Synced, SlotState::Inactive, SlotState::Invalid].map(|state| {
            let count = self.slots.iter().filter(|slot| slot.state == state).count() as u64;
            series("postgresql.replication.slot.count", "{slot}", UpDownCounter).point(number(count), [KeyValue::new("postgresql.replication.slot.state", state.to_string())])
        });
        let senders = series("postgresql.wal_sender.count", "{process}", UpDownCounter).states(
            "postgresql.wal_sender.state",
            known(&["startup", "backup", "catchup", "streaming", "stopping"]),
            self.senders.iter().map(|sender| sender.state.as_deref().unwrap_or("unknown")),
        );
        let receiver = standby.into_iter().flat_map(|standby| {
            let states = known(&["starting", "connecting", "streaming", "waiting", "restarting", "stopping", "stopped"]);
            series("postgresql.wal_receiver.count", "{process}", UpDownCounter).states("postgresql.wal_receiver.state", states, standby.receiver.as_deref())
        });
        let checkpoints = [("scheduled", self.checkpoints.scheduled), ("requested", self.checkpoints.requested)]
            .map(|(cause, count)| since(self.checkpoints.reset, "postgresql.bgwriter.checkpoint.count", "{checkpoint}").point(number(count), [KeyValue::new("type", cause)]));
        let vacuums = iproduct!(["normal", "aggressive", "failsafe"], ["manual", "autovacuum", "autovacuum_wraparound"]).map(|(mode, cause)| format!("VACUUM {mode} by {cause}")).collect_vec();
        let commands = chain!(["ANALYZE", "BASE_BACKUP", "CLUSTER", "CREATE INDEX", "REPACK", "VACUUM FULL"], vacuums.iter().map(String::as_str)).filter(|_| is_visible).collect_vec();
        let maintenance = series("postgresql.maintenance.count", "{operation}", UpDownCounter).states("postgresql.maintenance.command", &commands, self.maintenance.iter().map(String::as_str));
        let optional = chain!(readings, replication, slots).flatten();
        metrics(chain!(optional, backends, locks, databases, slot_states, senders, receiver, checkpoints, maintenance)).into_iter()
    }
}

impl DatabaseSizes {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let sizes = Series { time: self.time, start: None, name: "postgresql.db_size", unit: "By", instrument: UpDownCounter };
        metrics(self.databases.iter().map(|(database, bytes)| sizes.point(number(*bytes), [KeyValue::new(DB_NAMESPACE, database.clone())]))).into_iter()
    }
}

impl DatabaseSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let attributes = [KeyValue::new(DB_NAMESPACE, self.database.clone())];
        let series = |name, unit| Series { time: self.time, start: None, name, unit, instrument: UpDownCounter };
        let current =
            [series("postgresql.db_size", "By").point(number(self.bytes), attributes.clone()), series("postgresql.database.connections", "{connection}").point(number(self.connections), attributes)];
        let totals = database_totals(self.time, self.reset, &self.database, [self.commits, self.rollbacks, self.blocks_read, self.blocks_hit, self.deadlocks, self.temp_bytes]);
        metrics(totals.chain(current)).into_iter()
    }
}

fn database_totals(time: Timestamp, start: Option<Timestamp>, database: &str, values: [u64; 6]) -> impl Iterator<Item = (Series, opentelemetry_proto::tonic::metrics::v1::NumberDataPoint)> + '_ {
    [
        ("postgresql.commits", "{commit}"),
        ("postgresql.rollbacks", "{rollback}"),
        ("postgresql.blks_read", "{blks_read}"),
        ("postgresql.blks_hit", "{blks_hit}"),
        ("postgresql.deadlocks", "{deadlock}"),
        ("postgresql.temp.io", "By"),
    ]
    .into_iter()
    .zip(values)
    .map(move |((name, unit), value)| Series { time, start, name, unit, instrument: Counter }.point(number(value), [KeyValue::new(DB_NAMESPACE, database.to_owned())]))
}

// --- [POOLER]

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let series = |name, unit, instrument| Series { time: self.time, start: None, name, unit, instrument };
        let points = self.pools.iter().flat_map(|pool| {
            let labels = [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", pool.database, pool.user)), KeyValue::new(DB_NAMESPACE, pool.database.clone())];
            let connections = series(DB_CLIENT_CONNECTION_COUNT, "{connection}", UpDownCounter);
            [
                (connections, number(pool.active_servers + pool.starting_servers), Some("used")),
                (connections, number(pool.idle_servers), Some("idle")),
                (series(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter), number(pool.waiting_clients), None),
                (series("pgbouncer.client.active", "{client}", UpDownCounter), number(pool.active_clients), None),
                (series("pgbouncer.client.max_wait_duration", "s", Gauge), Value::AsDouble(pool.oldest_wait.as_secs_f64()), None),
            ]
            .map(|(whole, value, state)| whole.point(value, labels.iter().cloned().chain(state.map(|state| KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)))))
        });
        metrics(points).into_iter()
    }
}
