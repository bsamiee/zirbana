use core::fmt::Display;

use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::SeverityNumber;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana_monitoring::alerts::Evaluation;
use zirbana_telemetry::Signal;
use zirbana_telemetry::signals::{log_record, resource_logs, text};
use zirbana_telemetry::storage::{BatchFilter, Query};

use super::Monitor;
use super::roles::Turn;
use crate::DeploymentError;
use crate::observation::{FRESH_PERIODS, before};

// --- [VALUES] --------------------------------------------------------------------------

const EVENT: &str = "monitor.evaluation";
const RECORD: &str = "monitor.evaluation.record";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Concluded<Conclusion> {
    definition: String,
    through: Timestamp,
    evaluation: Conclusion,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Monitor<'_> {
    pub(super) async fn conclude<Evidence: Serialize>(&self, category: impl Display, evaluation: &Evaluation<Evidence>, through: Timestamp) -> Result<(), DeploymentError> {
        let definition = self.definition(category);
        if self.alerting.turns.contains_key(&Turn::Judging) {
            return Ok(self.alerts.observe(&definition, evaluation, through, &self.receivers).await?);
        }
        let words = format!("evaluated {definition}");
        let record = serde_json::to_string(&Concluded { definition, through, evaluation })?;
        let log = log_record(through, SeverityNumber::Info, EVENT, words, [KeyValue::new(RECORD, record)]);
        self.publish(&resource_logs(self.reporting().attributes(), vec![log]).into(), through).await
    }

    pub(super) async fn heed(&self, latest: Option<i64>) -> Result<i64, DeploymentError> {
        let now = Timestamp::now();
        let recent = before(now, self.settings.period, FRESH_PERIODS);
        let concluded = BatchFilter { signal: Some(Signal::Logs), event: Some(EVENT.to_owned()), ..BatchFilter::default() };
        let query = Query { origin: self.reporting(), since: latest.is_none().then_some(recent), after: latest, ..Query::from(concluded) };
        let page = self.observations.read(&query, now).await?;
        let records = page.log_records().filter_map(|(_, log)| text(&log.attributes, RECORD));
        let read = records.map(|record| zirbana::decoding::read::<Concluded<Evaluation<Value>>>(record.as_bytes()));
        let read = read.filter_map(|read| read.inspect_err(|error| tracing::warn!(%error, "the evaluation of another machine is unreadable")).ok());
        let newest = read.into_grouping_map_by(|concluded| concluded.definition.clone()).max_by_key(|_, concluded| concluded.through);
        let applying =
            stream::iter(newest).map(Ok).try_for_each(async |(definition, Concluded { through, evaluation, .. })| self.alerts.observe(&definition, &evaluation, through, &self.receivers).await);
        applying.await?;
        Ok(page.after)
    }
}
