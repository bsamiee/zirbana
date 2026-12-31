use core::fmt::Display;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::{StreamExt, TryStreamExt, future::join};
use itertools::chain;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, LOG_IOSTREAM, LOG_RECORD_UID, PROCESS_PID};
use tokio::time::sleep;
use zirbana::daemon::HostDuty;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{LogEntry, LogItem, LogQuery, LogSource, LogStart, ServiceManager, Severity};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::signals::{OutputStream, log_record, output_record};
use zirbana_telemetry::storage::{Forwarding, JournalEntry};

use super::Collector;
use crate::DeploymentError;
use crate::host::ownership::journal_labels;
use crate::machines::daemons::{UnitName, manager};
use crate::observation::{Recorder, Source, container_name, unit, workload};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Collector<'_> {
    pub(super) async fn follow_journals(&self) {
        const CONTAINER: [&str; 5] = ["CONTAINER_ID_FULL", "CONTAINER_NAME", "CONTAINER_PARTIAL_ID", "CONTAINER_PARTIAL_ORDINAL", "CONTAINER_PARTIAL_LAST"];
        let daemons = &self.collecting.sources.daemons;
        let (manager, monitor) = (manager(Machine::LOCAL, &daemons.home), UnitName::from(HostDuty::Monitor).id(&self.project, Scope::System));
        let labels = journal_labels(&self.project).map(|label| label.replace(|character: char| !character.is_ascii_alphanumeric(), "_").to_ascii_uppercase());
        let containers = LogSource::Matches(NEVec::new(("CONTAINER_TAG".to_owned(), format!("{}.{}", self.project.namespace, self.project))));
        let services = LogSource::Services { ids: NEVec::from((monitor, daemons.services.iter().cloned().collect())), login: daemons.login.clone() };
        let fields = CONTAINER.into_iter().map(str::to_owned).chain(labels.iter().cloned()).collect();
        let contained = self.follow(&manager, Source::Containers, containers, fields, |entry, at| Some(self.container_record(&labels, entry, at)));
        let served = self.follow(&manager, Source::Services, services, BTreeSet::new(), |entry, at| self.service_record(entry, at));
        Box::pin(join(contained, served)).await;
    }

    async fn follow(&self, manager: &ServiceManager, source: Source, entries: LogSource, fields: BTreeSet<String>, read: impl Fn(&LogEntry, Timestamp) -> Option<(ServiceIdentity, LogRecord)>) {
        let Self { collecting, recorder: Recorder { store, destinations }, stop, .. } = self;
        let lost = |position: Option<String>, error: &dyn Display| JournalEntry { position, record: Some((self.identity.clone(), source.failure(Timestamp::now(), error))) };
        let entry = |item: LogItem| match item {
            LogItem::Gap => lost(None, &"the journal no longer contains the saved position"),
            LogItem::Unreadable { cursor, error } => lost(cursor, &Report::new(error)),
            LogItem::Entry(entry) => JournalEntry { record: read(&entry, entry.sent_at.or(entry.at).unwrap_or_else(Timestamp::now)), position: entry.cursor },
        };
        let following = async || {
            let oldest = Timestamp::now().saturating_sub(Duration::from(collecting.keep.logs.age)).unwrap_or(Timestamp::UNIX_EPOCH).max(Timestamp::UNIX_EPOCH);
            let start = store.position(source.into()).await?.map_or(LogStart::Since(oldest), LogStart::After);
            let query = LogQuery { source: entries.clone(), fields: fields.clone(), start, follow: true };
            let items = manager.logs(&query).await?.take_until(stop.cancelled()).map_ok(&entry).err_into::<DeploymentError>();
            store.follow_journal(source.into(), items, destinations).await?;
            stop.is_cancelled().ok_or_else(|| DeploymentError::from(io::Error::new(ErrorKind::UnexpectedEof, format!("the {source} journal stopped streaming"))))
        };
        while let Err(error) = following().await {
            if let Err(unrecorded) = store.record_journal(source.into(), &[lost(None, &error)], Timestamp::now(), destinations).await {
                tracing::warn!(error = %Report::new(unrecorded), cause = %error, "Could not retain journal failure");
            }
            let Some(()) = stop.run_until_cancelled(sleep(Forwarding::INTERVAL)).await else { break };
        }
    }

    // --- [RECORDS]

    fn container_record(&self, labels: &[String; 3], entry: &LogEntry, at: Timestamp) -> (ServiceIdentity, LogRecord) {
        let field = |name: &str| entry.fields.get(name).map(String::as_str);
        let [name, component, release] = labels.each_ref().map(|label| field(label));
        let component = component.and_then(|component| component.parse().ok());
        let stream = match entry.severity {
            Some(Severity::Error) => OutputStream::Stderr,
            Some(_) | None => OutputStream::Stdout,
        };
        let record = output_record(at, stream, &entry.message);
        let attributes = [
            (CONTAINER_ID, field("CONTAINER_ID_FULL")),
            (LOG_RECORD_UID, entry.cursor.as_deref()),
            ("container.log.partial.id", field("CONTAINER_PARTIAL_ID")),
            ("container.log.partial.ordinal", field("CONTAINER_PARTIAL_ORDINAL")),
            ("container.log.partial.last", field("CONTAINER_PARTIAL_LAST")),
        ];
        let attributes = attributes.into_iter().filter_map(|(key, value)| Some(KeyValue::new(key, value?.to_owned())));
        let record = LogRecord { attributes: record.attributes.into_iter().chain(Attributes::from(attributes).0).collect(), ..record };
        (workload(&self.identity, component.as_ref(), container_name(component.as_ref(), name, field("CONTAINER_NAME")), release), record)
    }

    fn service_record(&self, entry: &LogEntry, at: Timestamp) -> Option<(ServiceIdentity, LogRecord)> {
        let identity = unit(&self.identity, &self.project, &entry.service.as_ref()?.name);
        let severity = entry.severity.map_or_default(|severity| match severity {
            Severity::Emergency | Severity::Alert | Severity::Critical => SeverityNumber::Fatal,
            Severity::Error => SeverityNumber::Error,
            Severity::Warning => SeverityNumber::Warn,
            Severity::Notice | Severity::Info => SeverityNumber::Info,
            Severity::Debug => SeverityNumber::Debug,
        });
        let attributes = chain!(entry.cursor.clone().map(|cursor| KeyValue::new(LOG_RECORD_UID, cursor)), entry.pid.map(|pid| KeyValue::new(PROCESS_PID, NonZero::<i64>::from(pid).get())));
        let journal = log_record(at, severity, Source::Services.into(), String::new(), attributes);
        let printed = output_record(at, OutputStream::Stdout, &entry.message);
        let (severity_number, severity_text) = match printed.severity_number() {
            SeverityNumber::Unspecified => (journal.severity_number, journal.severity_text),
            _ => (printed.severity_number, printed.severity_text),
        };
        let attributes = printed.attributes.into_iter().filter(|attribute| attribute.key != LOG_IOSTREAM).chain(journal.attributes).collect();
        Some((identity, LogRecord { severity_number, severity_text, event_name: journal.event_name, attributes, ..printed }))
    }
}
