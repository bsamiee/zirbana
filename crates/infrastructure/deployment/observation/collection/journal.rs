use core::fmt::Display;
use core::num::NonZero;
use core::pin::pin;
use std::collections::BTreeSet;
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::{StreamExt, future::join};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, LOG_IOSTREAM, LOG_RECORD_UID, PROCESS_PID};
use tokio_util::sync::CancellationToken;
use zirbana::daemon::MONITOR;
use zirbana::quantities::Duration;
use zirbana_docker::{Label, Project};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{LogEntry, LogItem, LogQuery, LogSource, LogStart, ServiceId, ServiceManager, Severity};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::{OutputStream, log_record, output_record};
use zirbana_telemetry::storage::JournalEntry;

use crate::DeploymentError;
use crate::host::ownership::WorkloadLabel;
use crate::machines::daemons::{manager, service_prefix};
use crate::observation::metrics::Daemons;
use crate::observation::{Recorder, workload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum Journal {
    Containers,
    Services,
}

struct Collector<'run> {
    identity: &'run ServiceIdentity,
    recorder: Recorder<'run>,
    manager: ServiceManager,
    prefix: String,
    labels: [String; 3],
    age: Duration,
}

impl Collector<'_> {
    // --- [STREAMING]

    async fn collect(&self, journal: Journal, source: LogSource, stop: &CancellationToken) {
        while let Err(error) = self.follow(journal, &source, stop).await {
            let (now, error) = (Timestamp::now(), Report::new(error));
            let lost = JournalEntry { records: vec![self.failure(journal, now, &error)], ..JournalEntry::default() };
            if let Err(unrecorded) = self.record(journal, &[lost], now).await {
                tracing::warn!(error = %Report::new(unrecorded), cause = %error, "Could not retain journal failure");
            }
            let Some(()) = stop.run_until_cancelled(tokio::time::sleep(Limits::default().delivery_interval)).await else { break };
        }
    }

    async fn follow(&self, journal: Journal, source: &LogSource, stop: &CancellationToken) -> Result<(), DeploymentError> {
        let oldest = Timestamp::now().saturating_sub(core::time::Duration::from(self.age)).unwrap_or(Timestamp::UNIX_EPOCH).max(Timestamp::UNIX_EPOCH);
        let start = self.recorder.store.position(journal.into()).await?.map_or(LogStart::Since(oldest), LogStart::After);
        let query = LogQuery { source: source.clone(), fields: self.fields(journal), start, follow: true };
        let mut stream = pin!(self.manager.logs(&query).await?.take_until(stop.cancelled()).peekable());
        while stream.as_mut().peek().await.is_some() {
            let written_together = tokio::time::sleep(core::time::Duration::from_millis(100));
            let chunk = stream.as_mut().take(128).take_until(written_together).collect::<Vec<_>>().await;
            let (items, errors): (Vec<_>, Vec<_>) = chunk.into_iter().partition_result();
            let received = Timestamp::now();
            let entries = items.into_iter().map(|item| self.entry(journal, item, received)).collect::<Vec<_>>();
            self.record(journal, &entries, received).await?;
            errors.into_iter().next().map_or(Ok(()), Err)?;
        }
        let source: &'static str = journal.into();
        stop.is_cancelled().ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, format!("the {source} journal stopped streaming")).into())
    }

    async fn record(&self, journal: Journal, entries: &[JournalEntry], received: Timestamp) -> Result<(), DeploymentError> {
        let Recorder { store, destination } = self.recorder;
        Ok(store.record_journal(journal.into(), entries, received, destination.as_slice(), |error| self.failure(journal, received, error)).await?)
    }

    // --- [RECORDS]

    fn fields(&self, journal: Journal) -> BTreeSet<String> {
        const CONTAINER: [&str; 5] = ["CONTAINER_ID_FULL", "CONTAINER_NAME", "CONTAINER_PARTIAL_ID", "CONTAINER_PARTIAL_ORDINAL", "CONTAINER_PARTIAL_LAST"];
        match journal {
            Journal::Containers => CONTAINER.into_iter().map(str::to_owned).chain(self.labels.iter().cloned()).collect(),
            Journal::Services => BTreeSet::new(),
        }
    }

    fn entry(&self, journal: Journal, item: LogItem, received: Timestamp) -> JournalEntry {
        match item {
            LogItem::Gap => JournalEntry { position: None, records: vec![self.failure(journal, received, "the journal no longer contains the saved position")] },
            LogItem::Unreadable { cursor, error } => JournalEntry { position: cursor, records: vec![self.failure(journal, received, Report::new(error))] },
            LogItem::Entry(entry) => {
                let at = entry.sent_at.or(entry.at).unwrap_or(received);
                let record = match journal {
                    Journal::Containers => Some(self.container(&entry, at)),
                    Journal::Services => self.service(&entry, at),
                };
                JournalEntry { position: entry.cursor, records: record.into_iter().collect() }
            }
        }
    }

    fn container(&self, entry: &LogEntry, at: Timestamp) -> (ServiceIdentity, LogRecord) {
        let field = |name: &str| entry.fields.get(name).map(String::as_str);
        let [name, component, release] = self.labels.each_ref().map(|label| field(label));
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
        (workload(self.identity, component.as_ref(), name.or_else(|| field("CONTAINER_NAME")), release), record)
    }

    fn service(&self, entry: &LogEntry, at: Timestamp) -> Option<(ServiceIdentity, LogRecord)> {
        let instance = &entry.service.as_ref()?.name;
        let severity = entry.severity.map_or_default(|severity| match severity {
            Severity::Emergency | Severity::Alert | Severity::Critical => SeverityNumber::Fatal,
            Severity::Error => SeverityNumber::Error,
            Severity::Warning => SeverityNumber::Warn,
            Severity::Notice | Severity::Info => SeverityNumber::Info,
            Severity::Debug => SeverityNumber::Debug,
        });
        let attributes = chain!(entry.cursor.clone().map(|cursor| KeyValue::new(LOG_RECORD_UID, cursor)), entry.pid.map(|pid| KeyValue::new(PROCESS_PID, NonZero::<i64>::from(pid).get())));
        let identity = ServiceIdentity { name: Some(instance.strip_prefix(&self.prefix)?.to_owned()), instance: Some(instance.clone()), ..self.identity.clone() };
        let journal = log_record(at, severity, Journal::Services.into(), String::new(), attributes);
        let printed = output_record(at, OutputStream::Stdout, &entry.message);
        let (severity_number, severity_text) = match printed.severity_number() {
            SeverityNumber::Unspecified => (journal.severity_number, journal.severity_text),
            _ => (printed.severity_number, printed.severity_text),
        };
        let attributes = printed.attributes.into_iter().filter(|attribute| attribute.key != LOG_IOSTREAM).chain(journal.attributes).collect();
        Some((identity, LogRecord { severity_number, severity_text, event_name: journal.event_name, attributes, ..printed }))
    }

    fn failure(&self, journal: Journal, at: Timestamp, error: impl Display) -> (ServiceIdentity, LogRecord) {
        let source: &'static str = journal.into();
        (self.identity.clone(), log_record(at, SeverityNumber::Error, "collection.failed", error.to_string(), [KeyValue::new("collection.source", source)]))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn labels(project: &Project) -> [String; 3] {
    let namespace = &project.namespace;
    [namespace.key(Label::Name), namespace.key(WorkloadLabel::Component), namespace.key(WorkloadLabel::Release)]
}

pub(super) async fn collect(project: &Project, identity: &ServiceIdentity, daemons: &Daemons, recorder: Recorder<'_>, age: Duration, stop: &CancellationToken) {
    let prefix = service_prefix(project);
    let monitor = ServiceId::new(format!("{prefix}{MONITOR}"), Scope::System);
    let services = LogSource::Services { ids: NEVec::from((monitor, daemons.services.iter().cloned().collect())), login: daemons.login.clone() };
    let containers = LogSource::Matches(NEVec::new(("CONTAINER_TAG".to_owned(), format!("{}.{project}", project.namespace))));
    let labels = labels(project).map(|label| label.replace(|character: char| !character.is_ascii_alphanumeric(), "_").to_ascii_uppercase());
    let collector = Collector { identity, recorder, manager: manager(Machine::Local, &daemons.home), prefix, labels, age };
    Box::pin(join(collector.collect(Journal::Containers, containers, stop), collector.collect(Journal::Services, services, stop))).await;
}
