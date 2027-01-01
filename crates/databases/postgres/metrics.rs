use itertools::chain;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use zirbana_telemetry::metrics::Instrument::{Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{metrics, with_attributes};

use crate::pgbouncer::PoolerSample;
use crate::replication::RecoveryPoint;
use crate::statistics::{DatabaseSample, ServerSample};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> Vec<Metric> { metrics(self.time, None, self.readings.iter().cloned().map(Some)) }
}

impl DatabaseSample {
    pub fn metrics(&self) -> Vec<Metric> { metrics(self.time, None, self.readings.iter().cloned().map(Some)) }
}

impl RecoveryPoint {
    pub fn metrics(&self) -> Vec<Metric> {
        let age = self.archived_through.map(|through| self.time.duration_since(through).as_secs_f64());
        metrics(self.time, None, [Gauge.double("postgresql.archiver.recovery_point.age", "s", age)])
    }
}

impl PoolerSample {
    pub fn metrics(&self) -> Vec<Metric> {
        let pools = self.pools.iter().flat_map(|pool| {
            let connections = [("used", pool.active_servers + pool.starting_servers), ("idle", pool.idle_servers)]
                .into_iter()
                .flat_map(|(state, connections)| with_attributes([(DB_CLIENT_CONNECTION_STATE, state)], [UpDownCounter.integer(DB_CLIENT_CONNECTION_COUNT, "{connection}", connections)]));
            let whole = [
                UpDownCounter.integer(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", pool.waiting_clients),
                UpDownCounter.integer("pgbouncer.client.active", "{client}", pool.active_clients),
                Gauge.double("pgbouncer.client.max_wait_duration", "s", pool.oldest_wait.as_secs_f64()),
                UpDownCounter.integer("db.client.connection.limit", "{connection}", pool.limit),
            ];
            let attributes = [(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", pool.access.name(&pool.database), pool.user)), (DB_NAMESPACE, pool.database.clone())];
            with_attributes(attributes, chain!(whole, connections))
        });
        let paused = [UpDownCounter.integer("pgbouncer.database.paused", "{database}", self.paused.len() as u64)];
        metrics(self.time, None, chain!(pools, paused))
    }
}
