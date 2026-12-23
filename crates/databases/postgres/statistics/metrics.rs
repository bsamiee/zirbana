use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{DatabaseActivity, LockActivity, RoleActivity, ServerSample, WalSender};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let waiting = self.oldest_lock_wait.filter(|_| self.has_monitor_privileges);
            let gauges = [
                ("postgresql.connection.max", "{connection}", Some(self.max_connections)),
                ("postgresql.clients", "{connection}", self.has_monitor_privileges.then_some(self.clients)),
                ("postgresql.active", "{connection}", self.has_monitor_privileges.then_some(self.active)),
                ("postgresql.blocked", "{connection}", self.has_monitor_privileges.then_some(self.blocked)),
                ("postgresql.idle_in_transaction", "{connection}", self.has_monitor_privileges.then_some(self.idle_in_transaction)),
                ("postgresql.oldest_transaction", "ms", self.oldest_transaction_ms.filter(|_| self.has_monitor_privileges)),
                ("postgresql.oldest_statement", "ms", self.oldest_statement_ms.filter(|_| self.has_monitor_privileges)),
                ("postgresql.prepared_transactions", "{transaction}", Some(self.prepared.count)),
                ("postgresql.oldest_prepared_transaction", "ms", self.prepared.oldest_ms),
                ("postgresql.oldest_lock_wait", "ms", waiting.map(|wait| wait.wait_ms)),
                ("postgresql.oldest_lock_wait.blocking_backends", "{backend}", waiting.map(|wait| wait.blocking_backends)),
                ("postgresql.oldest_lock_wait.prepared_blocker", "1", waiting.map(|wait| u64::from(wait.prepared_blocker))),
                ("postgresql.oldest_lock_wait.oldest_blocker_transaction", "ms", waiting.and_then(|wait| wait.oldest_blocker_transaction_ms)),
                ("postgresql.standby", "1", Some(u64::from(self.standby))),
                ("postgresql.replicas", "{replica}", Some(self.replicas)),
                ("postgresql.streaming_replicas", "{replica}", self.has_monitor_privileges.then_some(self.streaming_replicas)),
                ("postgresql.wal_receiver_streaming", "1", (self.standby && self.has_monitor_privileges).then(|| u64::from(self.wal_receiver.as_deref() == Some("streaming")))),
                ("postgresql.inactive_slots", "{slot}", Some(self.inactive_slots)),
                ("postgresql.invalid_slots", "{slot}", Some(self.invalid_slots)),
                ("postgresql.replay_backlog", "By", self.replay_backlog_bytes),
                ("postgresql.retained_wal", "By", self.retained_wal_bytes),
                ("postgresql.safe_wal", "By", self.safe_wal_bytes),
                ("postgresql.vacuums", "{operation}", Some(self.vacuums)),
                ("postgresql.repacks", "{operation}", Some(self.repacks)),
                ("postgresql.index_builds", "{operation}", Some(self.index_builds)),
                ("postgresql.base_backups", "{operation}", Some(self.backups)),
                ("postgresql.pending_restart", "{setting}", Some(self.pending_restart)),
            ]
            .into_iter()
            .filter_map(move |(name, unit, value)| series(name, unit).reading(number(value?), Instrument::Gauge));
            let waits = series("postgresql.active_waiting", "{connection}");
            let waits = self
                .has_monitor_privileges
                .then(|| waits.metric(self.wait_events.iter().map(|(class, count)| waits.point(number(*count), [KeyValue::new("postgresql.wait.class", class.clone())])).collect(), Instrument::Gauge))
                .flatten();
            let locks: [(_, _, fn(&LockActivity) -> Option<u64>); 3] = [
                ("postgresql.lock.completed_waits", "{wait}", |stats: &LockActivity| Some(stats.waits)),
                ("postgresql.lock.completed_wait_time", "us", |stats: &LockActivity| Some(stats.wait_microseconds)),
                ("postgresql.lock.fastpath_exceeded", "{lock}", |stats: &LockActivity| stats.fastpath_exceeded),
            ];
            let locks = locks.into_iter().filter_map(move |(name, unit, read)| {
                let metric = series(name, unit);
                metric.metric(
                    self.lock_waits.iter().filter_map(|(kind, stats)| Some(metric.since(stats.reset).point(number(read(stats)?), [KeyValue::new("postgresql.lock.type", kind.clone())]))).collect(),
                    Instrument::Counter,
                )
            });
            let databases: [(_, _, fn(&DatabaseActivity) -> u64, _); 7] = [
                ("postgresql.database.commits", "{transaction}", |data| data.commits, Instrument::Counter),
                ("postgresql.database.rollbacks", "{transaction}", |data| data.rollbacks, Instrument::Counter),
                ("postgresql.database.blocks_read", "{block}", |data| data.blocks_read, Instrument::Counter),
                ("postgresql.database.blocks_hit", "{block}", |data| data.blocks_hit, Instrument::Counter),
                ("postgresql.database.deadlocks", "{deadlock}", |data| data.deadlocks, Instrument::Counter),
                ("postgresql.database.temp_bytes", "By", |data| data.temp_bytes, Instrument::Counter),
                ("postgresql.database.transaction_age", "{transaction}", |data| data.transaction_age, Instrument::Gauge),
            ];
            let databases = databases.into_iter().filter_map(move |(name, unit, read, kind)| {
                let metric = series(name, unit);
                metric.metric(
                    self.databases
                        .iter()
                        .map(|(db, stats)| metric.since(stats.reset.filter(|_| kind == Instrument::Counter)).point(number(read(stats)), [KeyValue::new(DB_NAMESPACE, db.clone())]))
                        .collect(),
                    kind,
                )
            });
            let states: [(_, fn(&RoleActivity) -> u64); 3] = [("all", |role| role.clients), ("active", |role| role.active), ("idle_in_transaction", |role| role.idle_in_transaction)];
            let roles = series("postgresql.role.connections", "{connection}");
            let roles = self
                .has_monitor_privileges
                .then(|| {
                    roles.metric(
                        self.roles
                            .iter()
                            .flat_map(|role| {
                                states.into_iter().map(move |(state, read)| {
                                    roles.point(
                                        number(read(role)),
                                        [
                                            KeyValue::new(DB_NAMESPACE, role.database.clone()),
                                            KeyValue::new("postgresql.role", role.username.clone()),
                                            KeyValue::new("postgresql.connection.state", state),
                                        ],
                                    )
                                })
                            })
                            .collect(),
                        Instrument::Gauge,
                    )
                })
                .flatten();
            let replicas: [(_, _, fn(&WalSender) -> Option<u64>); 4] = [
                ("postgresql.replication.write_lag", "ms", |sender| sender.write_lag_ms),
                ("postgresql.replication.flush_lag", "ms", |sender| sender.flush_lag_ms),
                ("postgresql.replication.replay_lag", "ms", |sender| sender.replay_lag_ms),
                ("postgresql.replication.replay_backlog", "By", |sender| sender.replay_lag_bytes),
            ];
            let senders = if self.has_monitor_privileges { self.senders.as_slice() } else { &[] };
            let replicas = replicas.into_iter().filter_map(move |(name, unit, read)| {
                let metric = series(name, unit);
                metric.metric(
                    senders
                        .iter()
                        .filter_map(|sender| {
                            Some(metric.point(
                                number(read(sender)?),
                                [KeyValue::new("postgresql.replication.application", sender.application.clone()), KeyValue::new("postgresql.backend.pid", i64::from(sender.pid))],
                            ))
                        })
                        .collect(),
                    Instrument::Gauge,
                )
            });
            let wal = self.wal.iter().flat_map(move |wal| {
                [
                    ("postgresql.wal.records", "{record}", wal.records),
                    ("postgresql.wal.bytes", "By", wal.bytes),
                    ("postgresql.wal.full_page_images", "{image}", wal.full_page_images),
                    ("postgresql.wal.buffers_full", "{event}", wal.buffers_full),
                ]
                .into_iter()
                .filter_map(move |(name, unit, value)| series(name, unit).since(wal.reset).reading(number(value), Instrument::Counter))
            });
            let observed = self.time;
            let archive_age = move |at: Option<Timestamp>| at.filter(|stamp| *stamp <= observed).map(|stamp| observed.duration_since(stamp).unsigned_abs().as_secs());
            let archives = self.archives.iter().flat_map(move |archive| {
                [
                    ("postgresql.archiver.archived", "{segment}", Some(archive.archived), Instrument::Counter),
                    ("postgresql.archiver.failed", "{segment}", Some(archive.failed), Instrument::Counter),
                    ("postgresql.archiver.last_archive_age", "s", archive_age(archive.last_archive), Instrument::Gauge),
                    ("postgresql.archiver.last_failure_age", "s", archive_age(archive.last_failure), Instrument::Gauge),
                ]
                .into_iter()
                .filter_map(move |(name, unit, value, kind)| series(name, unit).since(archive.reset.filter(|_| kind == Instrument::Counter)).reading(number(value?), kind))
            });
            gauges.chain(waits).chain(locks).chain(databases).chain(roles).chain(replicas).chain(wal).chain(archives)
        })
    }
}
