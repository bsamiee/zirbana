use core::cmp::Reverse;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE, USER_NAME};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

use crate::pgbouncer::{Pool, PoolerSample};
use crate::statistics::{ArchiverActivity, DatabaseActivity, DatabaseSizes, LockActivity, ServerSample, Slot, SlotState, WalSender};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVER]

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let series = move |name, unit| Series { time: self.time, start: None, name, unit };
        let gauge = |name, unit, value: Option<Value>| series(name, unit).reading(value?, Gauge);
        let current = |name, unit, value: Option<u64>| series(name, unit).reading(number(value?), UpDownCounter);
        let total = |name, unit, reset, value| Series { start: reset, ..series(name, unit) }.reading(number(value), Counter);
        let seconds = |name, elapsed: Option<f64>| gauge(name, "s", elapsed.map(Value::AsDouble));
        let longest = |name, elapsed: Option<f64>| seconds(name, elapsed.or_else(|| self.has_monitor_privileges.then_some(0.0)));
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
        let standbys = self
            .senders
            .iter()
            .sorted_by_key(|sender| (&sender.client, &sender.application, Reverse(sender.replay_lag_bytes)))
            .dedup_by(|behind, other| (&behind.client, &behind.application) == (&other.client, &other.application))
            .collect::<Vec<_>>();
        let consumer = |sender: &WalSender| {
            let application = sender.application.clone().map(|application| KeyValue::new("postgresql.application_name", application));
            [KeyValue::new("replication_client", sender.client.clone())].into_iter().chain(application)
        };
        let delay = series("postgresql.replication.data_delay", "By");
        let delays = standbys.iter().filter_map(|sender| Some(delay.point(number(sender.replay_lag_bytes?), consumer(sender)))).collect();
        let lag = series("postgresql.wal.delay", "s");
        let lags = standbys.iter().flat_map(|sender| {
            let operations = [("write", sender.write_lag), ("flush", sender.flush_lag), ("replay", sender.replay_lag)];
            operations.into_iter().filter_map(move |(operation, elapsed)| Some(lag.point(Value::AsDouble(elapsed?), consumer(sender).chain([KeyValue::new("operation", operation)]))))
        });
        let slots = |name, unit, read: fn(&Slot) -> Option<Value>| {
            let held = series(name, unit);
            let points = self.slots.iter().filter_map(|slot| Some(held.point(read(slot)?, [KeyValue::new("postgresql.replication.slot.name", slot.name.clone())])));
            held.metric(points.collect(), Gauge)
        };
        let backends = series("postgresql.backends", "{process}");
        let processes = self.backends.iter().map(|held| {
            let attributes = [
                KeyValue::new(DB_NAMESPACE, held.database.clone()),
                KeyValue::new("postgresql.backend.type", held.kind.clone()),
                KeyValue::new("postgresql.backend.state", held.state.clone()),
                KeyValue::new("postgresql.backend.wait_event.type", held.wait_event_type.clone()),
            ];
            backends.point(number(held.count), attributes.into_iter().chain(held.role.clone().map(|role| KeyValue::new(USER_NAME, role))))
        });
        let slot_states =
            [SlotState::Active, SlotState::Synced, SlotState::Inactive, SlotState::Invalid].map(|state| (state.to_string(), self.slots.iter().filter(|slot| slot.state == state).count() as u64));
        let receiver = self.standby.iter().map(|standby| standby.receiver.as_ref().map_or_else(|| ("none".to_owned(), 0), |state| (state.clone(), 1)));
        let checkpoints = Series { start: self.checkpoints.reset, ..series("postgresql.bgwriter.checkpoint.count", "{checkpoints}") };
        let requests = [("scheduled", self.checkpoints.scheduled), ("requested", self.checkpoints.requested)].map(|(kind, count)| checkpoints.point(number(count), [KeyValue::new("type", kind)]));
        let archived = |name, unit, read: fn(&ArchiverActivity) -> u64| self.archives.as_ref().and_then(|archives| total(name, unit, archives.reset, read(archives)));
        let senders = self.senders.iter().counts_by(|sender| sender.state.clone().unwrap_or_else(|| "unknown".to_owned()));
        [
            gauge("postgresql.connection.max", "{connections}", Some(number(self.max_connections))),
            gauge("postgresql.connection.reserved", "{connections}", Some(number(self.reserved_connections))),
            current("postgresql.role.connection_limit_reached", "{role}", self.has_monitor_privileges.then_some(self.exhausted_roles.len() as u64)),
            backends.metric(processes.collect(), UpDownCounter),
            longest("postgresql.transaction.max_duration", self.oldest_transaction.as_ref().and_then(|session| session.transaction)),
            longest("postgresql.statement.max_duration", self.oldest_statement.as_ref().and_then(|session| session.statement)),
            current("postgresql.prepared_transaction.count", "{transaction}", Some(self.prepared.len() as u64)),
            seconds("postgresql.prepared_transaction.max_duration", Some(self.prepared.first().map_or(0.0, |oldest| oldest.transaction))),
            waits("postgresql.lock.waits", "{wait}", |held| number(held.waits)),
            waits("postgresql.lock.wait_time", "s", |held| Value::AsDouble(held.wait_seconds)),
            waits("postgresql.lock.fastpath_exceeded", "{lock}", |held| number(held.fastpath_exceeded)),
            longest("postgresql.lock.max_wait_duration", self.oldest_lock_wait.as_ref().map(|wait| wait.waited)),
            current(
                "postgresql.lock.blocker.count",
                "{backend}",
                self.has_monitor_privileges.then(|| self.oldest_lock_wait.as_ref().map_or(0, |wait| wait.blocking_backends + u64::from(wait.prepared_blocker))),
            ),
            seconds("postgresql.lock.blocker.max_transaction_duration", self.oldest_lock_wait.as_ref().and_then(|wait| wait.blocker.as_ref()?.transaction)),
            database("postgresql.commits", "{commit}", |held| held.commits, Counter),
            database("postgresql.rollbacks", "{rollback}", |held| held.rollbacks, Counter),
            database("postgresql.blks_read", "{blks_read}", |held| held.blocks_read, Counter),
            database("postgresql.blks_hit", "{blks_hit}", |held| held.blocks_hit, Counter),
            database("postgresql.deadlocks", "{deadlock}", |held| held.deadlocks, Counter),
            database("postgresql.temp.io", "By", |held| held.temp_bytes, Counter),
            database("postgresql.database.transaction_age", "{transaction}", |held| held.transaction_age, Gauge),
            database("postgresql.database.multixact_age", "{multixact}", |held| held.multixact_age, Gauge),
            self.checksums.as_ref().and_then(|checksums| series("postgresql.checksum.failures", "{failure}").reading(number(checksums.failures), Counter)),
            delay.metric(delays, Gauge),
            lag.metric(lags.collect(), Gauge),
            states("postgresql.wal_sender.count", "{process}", "postgresql.wal_sender.state", senders.into_iter().map(|(state, count)| (state, count as u64)).collect()),
            states("postgresql.wal_receiver.count", "{process}", "postgresql.wal_receiver.state", receiver.collect()),
            states("postgresql.replication.slot.count", "{slot}", "postgresql.replication.slot.state", slot_states.into()),
            slots("postgresql.replication.slot.retained_wal", "By", |slot| slot.retained_wal_bytes.map(number)),
            slots("postgresql.replication.slot.safe_wal", "By", |slot| slot.safe_wal_bytes.map(number)),
            slots("postgresql.replication.slot.inactive_duration", "s", |slot| slot.inactive.map(Value::AsDouble)),
            gauge("postgresql.wal.replay_backlog", "By", self.standby.as_ref().and_then(|standby| standby.replay_backlog_bytes).map(number)),
            seconds("postgresql.wal.replay_delay", self.standby.as_ref().and_then(|standby| standby.replay_delay)),
            checkpoints.metric(requests.into(), Counter),
            total("postgresql.wal.records", "{record}", self.wal.reset, self.wal.records),
            total("postgresql.wal.io", "By", self.wal.reset, self.wal.bytes),
            total("postgresql.wal.full_page_images", "{image}", self.wal.reset, self.wal.full_page_images),
            total("postgresql.wal.buffers_full", "{event}", self.wal.reset, self.wal.buffers_full),
            archived("postgresql.archiver.archived", "{segment}", |archives| archives.archived),
            archived("postgresql.archiver.failed", "{attempt}", |archives| archives.failed),
            age("postgresql.archiver.last_archive.age", self.archives.as_ref().and_then(|archives| archives.last_archive)),
            age("postgresql.archiver.last_failure.age", self.archives.as_ref().and_then(|archives| archives.last_failure)),
            states("postgresql.maintenance.count", "{operation}", "postgresql.maintenance.command", self.maintenance.clone().into_iter().collect()),
            current("postgresql.setting.pending_restart", "{setting}", Some(self.pending_restart.len() as u64)),
        ]
        .into_iter()
        .flatten()
    }
}

impl DatabaseSizes {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let sizes = Series { time: self.time, start: None, name: "postgresql.db_size", unit: "By" };
        sizes.metric(self.databases.iter().map(|(database, bytes)| sizes.point(number(*bytes), [KeyValue::new(DB_NAMESPACE, database.clone())])).collect(), UpDownCounter).into_iter()
    }
}

// --- [POOLER]

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let metric = |name, unit, instrument, read: fn(&Pool) -> Value| {
            let series = Series { time: self.time, start: None, name, unit };
            series.metric(self.pools.iter().map(|pool| series.point(read(pool), pool.labels())).collect(), instrument)
        };
        let connections = Series { time: self.time, start: None, name: DB_CLIENT_CONNECTION_COUNT, unit: "{connection}" };
        let states = self.pools.iter().flat_map(|pool| {
            [("used", pool.active_servers + pool.starting_servers), ("idle", pool.idle_servers)]
                .map(|(state, count)| connections.point(number(count), pool.labels().into_iter().chain([KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)])))
        });
        [
            connections.metric(states.collect(), UpDownCounter),
            metric(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter, |pool| number(pool.waiting_clients)),
            metric("pgbouncer.client.active", "{client}", UpDownCounter, |pool| number(pool.active_clients)),
            metric("pgbouncer.client.max_wait_duration", "s", Gauge, |pool| Value::AsDouble(pool.oldest_wait.as_secs_f64())),
        ]
        .into_iter()
        .flatten()
    }
}

impl Pool {
    fn labels(&self) -> [KeyValue; 2] { [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", self.database, self.user)), KeyValue::new(DB_NAMESPACE, self.database.clone())] }
}
