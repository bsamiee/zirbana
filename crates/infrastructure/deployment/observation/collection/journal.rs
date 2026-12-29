use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::{StreamExt, TryStreamExt, stream::TryReadyChunksError};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, PROCESS_PID};
use serde::Deserialize;
use serde_json::Value;
use serde_with::{BytesOrString, DisplayFromStr, OneOrMany, serde_as};
use tokio_util::sync::CancellationToken;
use zirbana::daemon::MONITOR;
use zirbana::decoding::read;
use zirbana::quantities::Duration;
use zirbana::reference::ProcessReference;
use zirbana_docker::{Label, Project};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_service_manager::{ServiceId, supervision::Scope};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::{log_record, resource_logs};
use zirbana_telemetry::storage::StoreError;
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use crate::DeploymentError;
use crate::machines::daemons::service_prefix;
use crate::observation::APPLICATION;
use crate::ownership::WorkloadLabel;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum Journal {
    Containers,
    Services,
}

#[serde_as]
#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "__CURSOR")]
    cursor: String,
    #[serde(rename = "__REALTIME_TIMESTAMP")]
    #[serde_as(as = "DisplayFromStr")]
    at: i64,
    #[serde(rename = "MESSAGE", default)]
    #[serde_as(as = "OneOrMany<BytesOrString>")]
    message: Vec<Vec<u8>>,
    #[serde(flatten)]
    fields: BTreeMap<String, Value>,
}

impl Entry {
    fn text(&self, field: &str) -> Option<&str> { self.fields.get(field)?.as_str() }

    fn severity(&self) -> SeverityNumber {
        match self.text("PRIORITY").and_then(|priority| priority.parse::<u8>().ok()) {
            Some(0..=2) => SeverityNumber::Fatal,
            Some(3) => SeverityNumber::Error,
            Some(4) => SeverityNumber::Warn,
            Some(5..=6) => SeverityNumber::Info,
            Some(7) => SeverityNumber::Debug,
            _ => SeverityNumber::Unspecified,
        }
    }

    fn record(&self, journal: Journal, identity: &ServiceIdentity, received: Timestamp, prefix: &str, [name, application, release]: &[String; 3]) -> Option<(ServiceIdentity, LogRecord)> {
        let at = self.text("SYSLOG_TIMESTAMP").and_then(|text| text.parse().ok()).or_else(|| Timestamp::from_microsecond(self.at).ok()).unwrap_or(received);
        let native = self.text("CONTAINER_NAME").map(|container| container.trim_start_matches('/'));
        let origin = match journal {
            Journal::Containers => {
                let process = self.text(application).and_then(|label| ProcessReference::from_hostname(label).ok());
                crate::observation::workload(identity, process.as_ref(), self.text(name), native, self.text(release))
            }
            Journal::Services => {
                let unit = ["_SYSTEMD_USER_UNIT", "_SYSTEMD_UNIT", "USER_UNIT", "UNIT"].into_iter().filter_map(|field| self.text(field)).find(|unit| unit.starts_with(prefix))?;
                let instance = unit.strip_suffix(".service")?;
                ServiceIdentity { name: Some(instance.strip_prefix(prefix)?.to_owned()), instance: Some(instance.to_owned()), ..identity.clone() }
            }
        };
        let pid = self.text("_PID").filter(|_| matches!(journal, Journal::Services)).and_then(|pid| pid.parse::<i64>().ok()).map(|pid| KeyValue::new(PROCESS_PID, pid));
        let stream = match (journal, self.text("PRIORITY")) {
            (Journal::Containers, Some("3")) => Some("stderr"),
            (Journal::Containers, Some("6")) => Some("stdout"),
            _ => None,
        };
        let attributes = [
            (CONTAINER_ID, self.text("CONTAINER_ID_FULL")),
            (CONTAINER_NAME, native),
            (APPLICATION, self.text(application)),
            ("log.iostream", stream),
            ("log.record.uid", Some(self.cursor.as_str())),
            ("container.log.partial.id", self.text("CONTAINER_PARTIAL_ID")),
            ("container.log.partial.ordinal", self.text("CONTAINER_PARTIAL_ORDINAL")),
            ("container.log.partial.last", self.text("CONTAINER_PARTIAL_LAST")),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some(KeyValue::new(key, value?.to_owned())))
        .chain(pid);
        Some((origin, log_record(at, self.severity(), journal.into(), String::from_utf8_lossy_owned(self.message.join(&b'\n')), attributes)))
    }
}

impl Journal {
    fn failure(self, at: Timestamp, error: &(impl Display + ?Sized)) -> LogRecord {
        let source: &'static str = self.into();
        log_record(at, SeverityNumber::Error, "collection.failed", error.to_string(), [KeyValue::new("collection.source", source)])
    }

    fn failed_batch(self, identity: &ServiceIdentity, at: Timestamp, error: &(impl Display + ?Sized)) -> Batch {
        let failed = resource_logs(identity.attributes(), vec![self.failure(at, error)]);
        Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![failed] })
    }

    fn batch(self, lines: &[Vec<u8>], mut resume: Option<&str>, identity: &ServiceIdentity, received: Timestamp, prefix: &str, fields: &[String; 3]) -> (Batch, Option<String>) {
        let mut last = None;
        let records = lines.iter().flat_map(|line| {
            let (cursor, record) = match read::<Entry>(line) {
                Ok(entry) => {
                    let record = entry.record(self, identity, received, prefix, fields);
                    (Some(entry.cursor), record)
                }
                Err(error) => {
                    let cursor = read::<Value>(line).ok().and_then(|value| value.get("__CURSOR")?.as_str().map(str::to_owned));
                    (cursor, Some((identity.clone(), self.failure(received, &error))))
                }
            };
            let previous = cursor.as_ref().and_then(|_| resume.take());
            let repeated = previous.is_some() && previous == cursor.as_deref();
            let gap = previous.filter(|_| !repeated).map(|_| (identity.clone(), self.failure(received, "the journal no longer contains the saved position")));
            last = cursor.or_else(|| last.take());
            gap.into_iter().chain(record.filter(|_| !repeated))
        });
        let mut resources = BTreeMap::<ServiceIdentity, Vec<LogRecord>>::new();
        records.for_each(|(origin, record)| resources.entry(origin).or_default().push(record));
        let accepted = resources.into_iter().map(|(origin, logs)| resource_logs(origin.attributes(), logs)).collect();
        (Batch::Logs(ExportLogsServiceRequest { resource_logs: accepted }), last)
    }

    async fn follow(
        self,
        project: &Project,
        identity: &ServiceIdentity,
        store: &TelemetryStore,
        (destinations, filters, age): (&[&str], &[String], Duration),
        stop: &CancellationToken,
    ) -> Result<(), DeploymentError> {
        let source = self.into();
        let cursor = store.checkpoint(source).await?;
        let start = cursor.as_ref().map_or_else(|| format!("--since=@{}", Timestamp::now().as_second().saturating_sub(age.seconds()).max(0)), |cursor| format!("--cursor={cursor}"));
        let prefix = service_prefix(project);
        let fields = labels(project).map(|label| label.replace(|character: char| !character.is_ascii_alphanumeric(), "_").to_ascii_uppercase());
        let output = format!(
            "--output-fields=MESSAGE,PRIORITY,_PID,_SYSTEMD_UNIT,_SYSTEMD_USER_UNIT,UNIT,USER_UNIT,SYSLOG_TIMESTAMP,\
             CONTAINER_ID_FULL,CONTAINER_NAME,CONTAINER_PARTIAL_ID,CONTAINER_PARTIAL_ORDINAL,CONTAINER_PARTIAL_LAST,{}",
            fields.join(",")
        );
        let command = ["journalctl", "--quiet", "--all", "--follow", "--no-tail", "--output=json", &output, &start].into_iter().chain(filters.iter().map(String::as_str));
        let output_stream = Machine::Local.lines(command, Privilege::Root).await?;
        let mut stream = core::pin::pin!(output_stream.take_until(stop.cancelled()).try_ready_chunks(128));
        let mut resume = cursor.as_deref();
        while let Some(chunk) = stream.next().await {
            let (lines, ended) = match chunk {
                Ok(lines) => (lines, Ok(())),
                Err(TryReadyChunksError(lines, error)) => (lines, Err(error)),
            };
            let (received, mut rest, mut count) = (Timestamp::now(), lines.as_slice(), lines.len());
            while !rest.is_empty() {
                let (next, later) = rest.split_at(count.min(rest.len()));
                let (batch, last) = self.batch(next, resume, identity, received, &prefix, &fields);
                let saved = match last.as_deref() {
                    Some(position) => store.record_checkpoint(&batch, received, destinations, source, position).await,
                    None => store.record(&batch, received, None, destinations).await.map(drop),
                };
                match saved {
                    Err(StoreError::Oversized { .. }) if next.len() > 1 => {
                        count = next.len().div_ceil(2);
                        continue;
                    }
                    Err(error @ StoreError::Oversized { .. }) => {
                        tracing::warn!(source, %error, "Journal entry exceeded retention");
                        let Some(position) = last.as_deref() else { return Err(error.into()) };
                        let failed = self.failed_batch(identity, received, &error);
                        match store.record_checkpoint(&failed, received, destinations, source, position).await {
                            Err(StoreError::Oversized { .. }) => store.record_checkpoint(&Batch::Logs(ExportLogsServiceRequest::default()), received, destinations, source, position).await?,
                            result => result?,
                        }
                    }
                    result => result?,
                }
                resume = resume.filter(|_| last.is_none());
                rest = later;
            }
            ended?;
        }
        stop.is_cancelled().ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, format!("the {source} journal stopped streaming")).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn labels(project: &Project) -> [String; 3] {
    let namespace = &project.namespace;
    [namespace.key(Label::Name), namespace.key(WorkloadLabel::Application), namespace.key(WorkloadLabel::Release)]
}

pub(super) async fn services(machine: &Machine, prefix: &str, services: &BTreeSet<ServiceId>) -> Result<Vec<String>, DeploymentError> {
    let names = |scope| services.iter().filter(move |service| service.scope == scope).map(|service| format!("{}.service", service.name));
    let system = names(Scope::System).chain([format!("{prefix}{MONITOR}.service")]);
    let system = system.flat_map(|unit| [vec![format!("_SYSTEMD_UNIT={unit}")], vec!["_PID=1".to_owned(), format!("UNIT={unit}")]]);
    let users = names(Scope::User);
    let users = match users.clone().next() {
        Some(_) => {
            let uid = machine.decode::<u32>("login UID", &machine.exec(["id", "-u"], &[], Privilege::User).await?)?;
            users.flat_map(|unit| ["_SYSTEMD_USER_UNIT", "USER_UNIT"].map(|field| vec![format!("_UID={uid}"), format!("{field}={unit}")])).collect()
        }
        None => Vec::new(),
    };
    Ok(Itertools::intersperse(system.chain(users), vec!["+".to_owned()]).flatten().collect())
}

pub(super) async fn collect(project: &Project, identity: &ServiceIdentity, store: &TelemetryStore, (destinations, services, age): (&[&str], &[String], Duration), stop: &CancellationToken) {
    let containers = [format!("CONTAINER_TAG={}.{project}", project.namespace)];
    let follow = async |journal: Journal, filters: &[String]| {
        while let Err(error) = journal.follow(project, identity, store, (destinations, filters, age), stop).await {
            let now = Timestamp::now();
            let batch = journal.failed_batch(identity, now, &Report::new(error));
            if let Err(failure) = store.record(&batch, now, None, destinations).await {
                tracing::warn!(error = %Report::new(failure), "Could not retain journal failure");
            }
            let Some(()) = stop.run_until_cancelled(tokio::time::sleep(Limits::default().delivery_interval)).await else { break };
        }
    };
    Box::pin(futures::future::join(follow(Journal::Containers, &containers), follow(Journal::Services, services))).await;
}
