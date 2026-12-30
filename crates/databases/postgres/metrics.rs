use core::cmp::Reverse;

use itertools::{Itertools, chain, iproduct};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint};
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use strum::VariantNames;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use crate::pgbouncer::PoolerSample;
use crate::replication::RecoveryPoint;
use crate::statistics::{BackendStatus, DatabaseCounters, DatabaseSample, DatabaseSizes, Oldest, Seconds, ServerSample, SessionState, SlotState, WaitEventType, WalReceiverStatus, WalSenderState};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn points(
    time: Timestamp,
    reset: Option<Timestamp>,
    attributes: impl IntoIterator<Item = KeyValue>,
    readings: impl IntoIterator<Item = (&'static str, &'static str, Instrument, Option<Value>)>,
) -> impl Iterator<Item = (Series, NumberDataPoint)> {
    let attributes = attributes.into_iter().collect_vec();
    readings.into_iter().filter_map(move |(name, unit, instrument, value)| {
        let series = Series { time, start: reset.filter(|_| instrument == Counter), name, unit, instrument };
        Some(series.point(value?, attributes.iter().cloned()))
    })
}

fn count(value: impl Into<Option<u64>>) -> Option<Value> { value.into().map(number) }

fn seconds(duration: impl Into<Option<Seconds>>) -> Option<Value> { duration.into().map(|Seconds(duration)| Value::AsDouble(duration)) }

// --- [SERVER]

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let (standby, archiver, lock_wait) = (self.standby.as_ref(), self.archiver.as_ref(), self.oldest_lock_wait.as_ref());
        let age = |at: Timestamp| Some(Value::AsDouble(self.time.duration_since(at).as_secs_f64()));
        let states = |name, unit| Series { time: self.time, start: None, name, unit, instrument: UpDownCounter };
        let server = points(self.time, None, [], [
            ("postgresql.connection.max", "{connection}", Gauge, count(self.max_connections)),
            ("postgresql.connection.reserved", "{connection}", Gauge, count(self.reserved_connections)),
            ("postgresql.role.connection_limit_reached", "{role}", UpDownCounter, count(self.exhausted_roles.len() as u64)),
            ("postgresql.lock.max_wait_duration", "s", Gauge, seconds(lock_wait.map_or_default(|wait| wait.duration))),
            ("postgresql.lock.blocker.count", "{backend}", UpDownCounter, count(lock_wait.map_or_default(|wait| wait.blockers))),
            ("postgresql.prepared_transaction.count", "{transaction}", UpDownCounter, count(self.prepared_transactions.len() as u64)),
            ("postgresql.prepared_transaction.max_duration", "s", Gauge, seconds(self.prepared_transactions.first().map_or_default(|oldest| oldest.duration))),
            ("postgresql.setting.pending_restart", "{setting}", UpDownCounter, count(self.pending_restart.len() as u64)),
            ("postgresql.wal.replay_backlog", "By", Gauge, count(standby.and_then(|standby| standby.replay_backlog_bytes))),
            ("postgresql.wal.replay_delay", "s", Gauge, seconds(standby.and_then(|standby| standby.replay_delay))),
            ("postgresql.wal.replay_paused", "1", Gauge, count(standby.map(|standby| standby.is_paused.into()))),
            ("postgresql.archiver.last_failure.age", "s", Gauge, archiver.and_then(|archiver| archiver.last_failure).and_then(age)),
        ]);
        let receiver = standby
            .into_iter()
            .flat_map(|standby| states("postgresql.wal_receiver.count", "{process}").states("postgresql.wal_receiver.state", WalReceiverStatus::VARIANTS, standby.receiver.map(<&str>::from)));
        let slot_states =
            states("postgresql.replication.slot.count", "{slot}").states("postgresql.replication.slot.state", SlotState::VARIANTS, self.replication_slots.iter().map(|slot| <&str>::from(&slot.state)));
        let slots = self.replication_slots.iter().flat_map(|slot| {
            let inactive = slot.inactive_duration.or_else(|| (slot.state == SlotState::Active).then(Seconds::default));
            points(self.time, None, [KeyValue::new("postgresql.replication.slot.name", slot.name.clone())], [
                ("postgresql.replication.slot.retained_wal", "By", Gauge, count(slot.retained_wal_bytes)),
                ("postgresql.replication.slot.safe_wal", "By", Gauge, count(slot.safe_wal_bytes)),
                ("postgresql.replication.slot.inactive_duration", "s", Gauge, seconds(inactive)),
            ])
        });
        let wal = points(self.time, self.wal.reset, [], [
            ("postgresql.wal.records", "{record}", Counter, count(self.wal.records)),
            ("postgresql.wal.io", "By", Counter, count(self.wal.bytes)),
            ("postgresql.wal.full_page_images", "{image}", Counter, count(self.wal.full_page_images)),
            ("postgresql.wal.buffers_full", "{event}", Counter, count(self.wal.buffers_full)),
        ]);
        let segments = archiver.into_iter().flat_map(|archiver| {
            points(self.time, archiver.reset, [], [
                ("postgresql.archiver.archived", "{segment}", Counter, count(archiver.archived)),
                ("postgresql.archiver.failed", "{attempt}", Counter, count(archiver.failed)),
            ])
        });
        let checkpoints = [("scheduled", self.checkpoints.scheduled), ("requested", self.checkpoints.requested)].into_iter().flat_map(|(cause, checkpoints)| {
            let reading = ("postgresql.bgwriter.checkpoint.count", "{checkpoint}", Counter, count(checkpoints));
            points(self.time, self.checkpoints.reset, [KeyValue::new("type", cause)], [reading])
        });
        let locks = self.locks.iter().flat_map(|(lock_type, activity)| {
            points(self.time, activity.reset, [KeyValue::new("lock_type", lock_type.clone())], [
                ("postgresql.lock.waits", "{wait}", Counter, count(activity.waits)),
                ("postgresql.lock.wait_time", "s", Counter, seconds(activity.wait_duration)),
                ("postgresql.lock.fastpath_exceeded", "{lock}", Counter, count(activity.fastpath_exceeded)),
            ])
        });
        let databases = self.databases.iter().flat_map(|(name, database)| {
            let ages = points(self.time, None, [KeyValue::new(DB_NAMESPACE, name.clone())], [
                ("postgresql.database.transaction_age", "{transaction}", Gauge, count(database.transaction_age)),
                ("postgresql.database.multixact_age", "{multixact}", Gauge, count(database.multixact_age)),
            ]);
            database.counters.points(self.time, name).chain(ages)
        });
        let oldest = self.oldest.iter().flat_map(|Oldest { transaction, statement }| {
            let blocking = lock_wait.and_then(|wait| wait.blocker.as_ref()?.transaction_duration);
            points(self.time, None, [], [
                ("postgresql.transaction.max_duration", "s", Gauge, seconds(transaction.as_ref().and_then(|session| session.transaction_duration).unwrap_or_default())),
                ("postgresql.statement.max_duration", "s", Gauge, seconds(statement.as_ref().and_then(|session| session.statement_duration).unwrap_or_default())),
                ("postgresql.lock.blocker.max_transaction_duration", "s", Gauge, seconds(blocking.unwrap_or_default())),
            ])
        });
        metrics(chain!(server, receiver, slot_states, slots, wal, segments, checkpoints, locks, databases, oldest, self.processes())).into_iter()
    }

    fn processes(&self) -> Vec<(Series, NumberDataPoint)> {
        let states = |name| Series { time: self.time, start: None, name, unit: "{process}", instrument: UpDownCounter };
        let backends = |name, key: &'static str, possible: &[&'static str], state: fn(&BackendStatus) -> &'static str| {
            let absent = iproduct!(self.databases.keys(), self.known(possible)).map(|(database, state)| ((database, *state), 0));
            let current = self.backends.iter().map(|row| ((&row.database, row.status.as_ref().map_or("unknown", state)), row.count));
            let counts = absent.chain(current).into_grouping_map().sum().into_iter().sorted();
            counts.map(move |((database, state), total)| states(name).point(number(total), [KeyValue::new(DB_NAMESPACE, database.clone()), KeyValue::new(key, state)]))
        };
        let waits = [WaitEventType::VARIANTS, &["none"]].concat();
        let senders = self.wal_senders.iter().map(|sender| sender.status.as_ref().map_or(WalSenderState::Unknown, |status| status.state).into());
        let consumers = self
            .wal_senders
            .iter()
            .filter_map(|sender| Some((sender.application.as_ref(), sender.status.as_ref()?)))
            .sorted_by_key(|&(application, status)| (&status.client, application, Reverse(status.replay_lag_bytes)))
            .dedup_by(|(behind, status), (application, other)| (&status.client, behind) == (&other.client, application));
        let replication = consumers.flat_map(|(application, status)| {
            let caught_up = (status.replay_lag_bytes == Some(0)).then(Seconds::default);
            let application = application.map(|application| KeyValue::new("postgresql.application_name", application.clone()));
            let consumer = chain!([KeyValue::new("replication_client", status.client.clone())], application).collect_vec();
            let behind = points(self.time, None, consumer.clone(), [("postgresql.replication.data_delay", "By", Gauge, count(status.replay_lag_bytes))]);
            let delays = [("write", status.write_lag), ("flush", status.flush_lag), ("replay", status.replay_lag)];
            behind.chain(delays.into_iter().flat_map(move |(operation, delay)| {
                points(self.time, None, chain!(consumer.clone(), [KeyValue::new("operation", operation)]), [("postgresql.wal.delay", "s", Gauge, seconds(delay.or(caught_up)))])
            }))
        });
        let vacuums = iproduct!(["normal", "aggressive", "failsafe"], ["manual", "autovacuum", "autovacuum_wraparound"]).map(|(mode, cause)| format!("VACUUM {mode} by {cause}")).collect_vec();
        let commands = chain!(["ANALYZE", "BASE_BACKUP", "CLUSTER", "CREATE INDEX", "REPACK", "VACUUM FULL"], vacuums.iter().map(String::as_str)).collect_vec();
        let maintenance = Series { unit: "{operation}", ..states("postgresql.maintenance.count") };
        chain!(
            backends("postgresql.backends", "postgresql.backend.state", SessionState::VARIANTS, |status| status.state.into()),
            backends("postgresql.backend.waits", "postgresql.backend.wait_event.type", &waits, |status| status.wait_event_type.map_or("none", Into::into)),
            replication,
            states("postgresql.wal_sender.count").states("postgresql.wal_sender.state", self.known(WalSenderState::VARIANTS), senders),
            maintenance.states("postgresql.maintenance.command", self.known(&commands), self.maintenance.iter().map(String::as_str)),
        )
        .collect()
    }

    fn known<'states, T>(&self, states: &'states [T]) -> &'states [T] { self.oldest.as_ref().map_or(&[], |_| states) }
}

// --- [DATABASES]

impl DatabaseCounters {
    fn points(&self, time: Timestamp, database: &str) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        points(time, self.reset, [KeyValue::new(DB_NAMESPACE, database.to_owned())], [
            ("postgresql.commits", "{commit}", Counter, count(self.commits)),
            ("postgresql.rollbacks", "{rollback}", Counter, count(self.rollbacks)),
            ("postgresql.blks_read", "{block}", Counter, count(self.blocks_read)),
            ("postgresql.blks_hit", "{block}", Counter, count(self.blocks_hit)),
            ("postgresql.deadlocks", "{deadlock}", Counter, count(self.deadlocks)),
            ("postgresql.temp.io", "By", Counter, count(self.temp_bytes)),
        ])
    }
}

impl DatabaseSizes {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let sizes =
            self.databases.iter().flat_map(|(database, bytes)| points(self.time, None, [KeyValue::new(DB_NAMESPACE, database.clone())], [("postgresql.db_size", "By", UpDownCounter, count(*bytes))]));
        metrics(sizes).into_iter()
    }
}

impl RecoveryPoint {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let age = self.archived_through.map(|through| Value::AsDouble(self.time.duration_since(through).as_secs_f64()));
        metrics(points(self.time, None, [], [("postgresql.archiver.recovery_point.age", "s", Gauge, age)])).into_iter()
    }
}

impl DatabaseSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let current = points(self.time, None, [KeyValue::new(DB_NAMESPACE, self.database.clone())], [
            ("postgresql.db_size", "By", UpDownCounter, count(self.bytes)),
            ("postgresql.database.connections", "{connection}", UpDownCounter, count(self.connections)),
        ]);
        metrics(self.counters.points(self.time, &self.database).chain(current)).into_iter()
    }
}

// --- [POOLER]

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let series = |name, unit, instrument| Series { time: self.time, start: None, name, unit, instrument };
        let points = self.pools.iter().flat_map(|pool| {
            let labels = [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", pool.access.name(&pool.database), pool.user)), KeyValue::new(DB_NAMESPACE, pool.database.clone())];
            let connections = series(DB_CLIENT_CONNECTION_COUNT, "{connection}", UpDownCounter);
            let current = [
                (connections, number(pool.active_servers + pool.starting_servers), Some("used")),
                (connections, number(pool.idle_servers), Some("idle")),
                (series(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter), number(pool.waiting_clients), None),
                (series("pgbouncer.client.active", "{client}", UpDownCounter), number(pool.active_clients), None),
                (series("pgbouncer.client.max_wait_duration", "s", Gauge), Value::AsDouble(pool.oldest_wait.as_secs_f64()), None),
            ];
            let limit = pool.limit.map(|limit| (series("db.client.connection.limit", "{connection}", UpDownCounter), number(limit), None));
            current.into_iter().chain(limit).map(move |(whole, value, state)| whole.point(value, labels.iter().cloned().chain(state.map(|state| KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)))))
        });
        let paused = series("pgbouncer.database.paused", "{database}", UpDownCounter).point(number(self.paused.len() as u64), []);
        metrics(points.chain([paused])).into_iter()
    }
}
