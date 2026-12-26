use core::fmt::Display;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::StreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, PROCESS_PID};
use serde::Deserialize;
use serde_json::Value;
use serde_with::{BytesOrString, DisplayFromStr, OneOrMany, serde_as};
use zirbana::daemon::MONITOR;
use zirbana::quantities::Duration;
use zirbana::reference::ProcessReference;
use zirbana_docker::{Label, Project};
use zirbana_machine::{Machine, MachineError, commands::Privilege};
use zirbana_service_manager::{Service, supervision::Scope};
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
        let process = self.text(application).and_then(|label| ProcessReference::from_hostname(label).ok());
        let native = self.text("CONTAINER_NAME").map(|container| container.trim_start_matches('/'));
        let labelled = self.text(name);
        let unit = ["_SYSTEMD_USER_UNIT", "_SYSTEMD_UNIT", "USER_UNIT", "UNIT"].into_iter().filter_map(|field| self.text(field)).find(|unit| unit.starts_with(prefix));
        let origin = match journal {
            Journal::Containers => crate::observation::workload(identity, process.as_ref(), labelled, native, self.text(release)),
            Journal::Services => {
                let instance = unit?.strip_suffix(".service")?;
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

    fn batch(self, lines: &[Result<Vec<u8>, MachineError>], mut resume: Option<&str>, identity: &ServiceIdentity, received: Timestamp, prefix: &str, fields: &[String; 3]) -> (Batch, Option<String>) {
        let (mut resources, mut last) = (BTreeMap::<ServiceIdentity, Vec<LogRecord>>::new(), None);
        let mut failures = Vec::new();
        for line in lines {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    failures.push(self.failure(received, &Report::new(error)));
                    continue;
                }
            };
            let entry = zirbana::decoding::read::<Entry>(line);
            let cursor = match &entry {
                Ok(entry) => Some(entry.cursor.clone()),
                Err(_) => zirbana::decoding::read::<Value>(line).ok().and_then(|value| value.get("__CURSOR")?.as_str().map(str::to_owned)),
            };
            if let Some(cursor) = cursor {
                last = Some(cursor);
                if let Some(held) = resume.take() {
                    if Some(held) == last.as_deref() {
                        continue;
                    }
                    failures.push(self.failure(received, "the journal no longer contains the saved position"));
                }
            }
            match entry {
                Ok(entry) =>
                    if let Some((origin, record)) = entry.record(self, identity, received, prefix, fields) {
                        resources.entry(origin).or_default().push(record);
                    },
                Err(error) => failures.push(self.failure(received, &error)),
            }
        }
        let accepted = resources.into_iter().map(|(origin, logs)| resource_logs(origin.attributes(), logs));
        let failed = (!failures.is_empty()).then(|| resource_logs(identity.attributes(), failures));
        (Batch::Logs(ExportLogsServiceRequest { resource_logs: accepted.chain(failed).collect() }), last)
    }

    async fn follow(self, project: &Project, identity: &ServiceIdentity, store: &TelemetryStore, (destinations, filters, age): (&[&str], &[String], Duration)) -> Result<(), DeploymentError> {
        let source = self.into();
        let cursor = store.checkpoint(source).await?;
        let start = cursor.as_ref().map_or_else(|| format!("--since=@{}", Timestamp::now().as_second().saturating_sub(age.seconds()).max(0)), |cursor| format!("--cursor={cursor}"));
        let prefix = service_prefix(project);
        let fields = [project.namespace.key(Label::Name), project.namespace.key(WorkloadLabel::Application), project.namespace.key(WorkloadLabel::Release)].map(|label| field(&label));
        let output = format!(
            "--output-fields=MESSAGE,PRIORITY,_PID,_SYSTEMD_UNIT,_SYSTEMD_USER_UNIT,UNIT,USER_UNIT,SYSLOG_TIMESTAMP,\
             CONTAINER_ID_FULL,CONTAINER_NAME,CONTAINER_PARTIAL_ID,CONTAINER_PARTIAL_ORDINAL,CONTAINER_PARTIAL_LAST,{}",
            fields.join(",")
        );
        let command = ["journalctl", "--quiet", "--all", "--follow", "--no-tail", "--output=json", &output, &start].into_iter().chain(filters.iter().map(String::as_str));
        let mut stream = Machine::Local.lines(command, Privilege::Root).await?.ready_chunks(128);
        let mut resume = cursor.as_deref();
        while let Some(lines) = stream.next().await {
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
                        if let Some(position) = last.as_deref() {
                            let failed = self.failed_batch(identity, received, &error);
                            match store.record_checkpoint(&failed, received, destinations, source, position).await {
                                Err(StoreError::Oversized { .. }) => store.record_checkpoint(&Batch::Logs(ExportLogsServiceRequest::default()), received, destinations, source, position).await?,
                                result => result?,
                            }
                        }
                    }
                    result => result?,
                }
                if last.is_some() {
                    resume = None;
                }
                rest = later;
            }
        }
        Err(io::Error::new(ErrorKind::UnexpectedEof, format!("the {source} journal stopped streaming")).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn services(machine: &Machine, project: &Project, services: &[Service]) -> Result<Vec<String>, DeploymentError> {
    let names = |scope| services.iter().filter(move |service| service.id.scope == scope).map(|service| format!("{}.service", service.id.name));
    let system = names(Scope::System).chain([format!("{}{MONITOR}.service", service_prefix(project))]);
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

pub(super) async fn collect(project: &Project, identity: &ServiceIdentity, store: &TelemetryStore, (destinations, services, age): (&[&str], &[String], Duration)) {
    let containers = [format!("CONTAINER_TAG={}.{}", project.namespace, project.name)];
    let follow = async |journal: Journal, filters: &[String]| {
        loop {
            let error = journal.follow(project, identity, store, (destinations, filters, age)).await;
            if let Err(error) = error {
                let now = Timestamp::now();
                let batch = journal.failed_batch(identity, now, &Report::new(error));
                super::sample(store, &batch, now, destinations).await;
            }
            tokio::time::sleep(Limits::default().delivery_interval).await;
        }
    };
    Box::pin(futures::future::join(follow(Journal::Containers, &containers), follow(Journal::Services, services))).await;
}

fn field(label: &str) -> String { label.chars().map(|character| if character.is_ascii_alphanumeric() { character.to_ascii_uppercase() } else { '_' }).collect() }
