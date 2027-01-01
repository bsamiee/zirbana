use core::fmt::Display;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::env;
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, TryStreamExt};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, LOG_IOSTREAM, LOG_RECORD_UID, PROCESS_PID};
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use zirbana::daemon::HostDuty;
use zirbana::telemetry::{SignalLimit, SignalRetention};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{LogEntry, LogItem, LogQuery, LogSource, LogStart, Service, ServiceId, ServiceManager, Severity};
use zirbana_telemetry::export::Destinations;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::TelemetryServer;
use zirbana_telemetry::signals::{OutputStream, log_record, output_record};
use zirbana_telemetry::storage::{Forwarding, JournalEntry, Retention};
use zirbana_telemetry::{ServiceIdentity, Signal, TelemetryStore};

use super::metrics::{Daemons, Sources};
use super::monitoring::Monitor;
use super::monitoring::turns::Turns;
use super::{Source, Supplied, container_name, external, unit, workload};
use crate::DeploymentError;
use crate::host::Run;
use crate::host::ownership::journal_labels;
use crate::machines::daemons::{UnitName, manager, service_prefix};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Collector<'run> {
    pub(super) settings: &'run Monitor,
    pub(super) sources: &'run Sources,
    pub(super) turns: &'run Turns,
    pub(super) project: Project,
    pub(super) identity: ServiceIdentity,
    pub(super) store: TelemetryStore,
    pub(super) parallel: NonZero<usize>,
    pub(super) stop: CancellationToken,
}

impl Collector<'_> {
    async fn receive(&self, server: &TelemetryServer, listen: SocketAddr) {
        let serving = async || server.clone().serve(TcpListener::bind(listen).await?, self.stop.clone().cancelled_owned()).await;
        while let Err(error) = serving().await {
            tracing::error!(%listen, error = %Report::new(error), "the shared observation store does not receive");
            let Some(()) = self.stop.run_until_cancelled(server.forward(sleep(Forwarding::INTERVAL))).await else { break };
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTALLATION]

pub(crate) async fn persistent_journal(machine: &Machine) -> Result<(), DeploymentError> {
    const FOLDER: &str = "/var/log/journal";
    let commands: [&[&str]; 3] = [&["mkdir", "-p", FOLDER], &["systemd-tmpfiles", "--create", "--prefix", FOLDER], &["journalctl", "--flush"]];
    for command in commands {
        machine.root().exec(command).await?;
    }
    Ok(())
}

pub(super) async fn daemons(project: &Project, manager: &ServiceManager, beside: &[Service], is_complete: bool) -> Result<Daemons, DeploymentError> {
    let prefix = service_prefix(project);
    let listing = join_all(Scope::ALL.into_iter().filter(|_| !is_complete).map(|scope| manager.installed(&prefix, scope)));
    let (installed, failures): (Vec<_>, Vec<_>) = listing.await.into_iter().partition_result();
    DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
    let is_kept = |id: &ServiceId| UnitName::read(project, &id.name) != Some(HostDuty::Monitor.into()) && beside.iter().all(|service| service.id.name != id.name);
    let kept = installed.into_iter().flatten().map(|unit| unit.service).filter(is_kept);
    let watched = kept.chain(beside.iter().map(|service| service.id.clone())).collect::<BTreeSet<_>>();
    let login = OptionFuture::from(watched.iter().find(|id| id.scope == Scope::User).map(|_| manager.machine.user())).await.transpose()?;
    Ok(Daemons { home: manager.home.clone(), login, services: watched })
}

// --- [RUNTIME]

impl Monitor {
    pub(super) async fn collect(&self, run: &Run, sources: &Sources, turns: &Turns) -> Result<(), DeploymentError> {
        let SignalRetention { metrics, logs, traces } = self.collection.keep;
        let (project, store) = (self.project(), TelemetryStore::new(&self.database));
        let retention = [(Signal::Metrics, metrics), (Signal::Logs, logs), (Signal::Traces, traces)];
        let retention = retention.map(|(signal, SignalLimit { age, size, backlog })| (signal, Retention { age: age.into(), bytes: size.map(|size| size.0), backlog: Some(backlog.0) }));
        store.apply_retention(retention, Timestamp::now()).await?;
        let shared = self.peers().map(|(name, store)| Ok((name, Destinations::of_store(store.endpoint.as_ref().clone()))));
        let outside = self.forwarding.iter().map(|Supplied { declaration, secrets }| Ok((project.name.clone(), external(declaration, secrets)?)));
        let destinations = shared.chain(outside).collect::<Result<Vec<_>, DeploymentError>>()?;
        let forwarding = store.subscribe(destinations, env::vars_os(), Timestamp::now()).await?;
        let server = TelemetryServer::new(store.clone(), Limits::default(), forwarding.clone());

        let (store, identity) = (store.with_destinations(forwarding.destinations.keys()), ServiceIdentity { host: Some(self.host.to_string()), ..self.origin() });
        let collector = Collector { settings: self, sources, turns, project, identity, store, parallel: run.parallel, stop: CancellationToken::new() };
        let (lifetime, _intake) = (run.unlimited(), collector.stop.clone().drop_guard());
        let ending = async {
            _ = lifetime.interrupted().await;
            collector.stop.cancel();
        };
        let receiving = async {
            match self.collection.stores.iter().find(|store| *store.on.name() == self.host) {
                Some(own) => collector.receive(&server, own.listen).await,
                None => server.forward(collector.stop.cancelled()).await,
            }
        };
        tokio::join!(ending, Box::pin(receiving), Box::pin(collector.sample()), Box::pin(collector.follow_journals()));
        Ok(())
    }
}

// --- [JOURNALS]

impl Collector<'_> {
    async fn follow_journals(&self) {
        const CONTAINER: [&str; 5] = ["CONTAINER_ID_FULL", "CONTAINER_NAME", "CONTAINER_PARTIAL_ID", "CONTAINER_PARTIAL_ORDINAL", "CONTAINER_PARTIAL_LAST"];
        let daemons = &self.sources.daemons;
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
        let Self { settings, store, stop, .. } = self;
        let lost = |position: Option<String>, error: &dyn Display| JournalEntry { position, record: Some((self.identity.clone(), source.failure(Timestamp::now(), error))) };
        let entry = |item: LogItem| match item {
            LogItem::Gap => lost(None, &"the journal no longer contains the saved position"),
            LogItem::Unreadable { cursor, error } => lost(cursor, &Report::new(error)),
            LogItem::Entry(entry) => JournalEntry { record: read(&entry, entry.sent_at.or(entry.at).unwrap_or_else(Timestamp::now)), position: entry.cursor },
        };
        let following = async || {
            let oldest = Timestamp::now().saturating_sub(Duration::from(settings.collection.keep.logs.age)).unwrap_or(Timestamp::UNIX_EPOCH).max(Timestamp::UNIX_EPOCH);
            let start = store.position(source.into()).await?.map_or(LogStart::Since(oldest), LogStart::After);
            let query = LogQuery { source: entries.clone(), fields: fields.clone(), start, follow: true };
            let items = manager.logs(&query).await?.take_until(stop.cancelled()).map_ok(&entry).err_into::<DeploymentError>();
            store.follow_journal(source.into(), items).await?;
            stop.is_cancelled().ok_or_else(|| DeploymentError::from(io::Error::new(ErrorKind::UnexpectedEof, format!("the {source} journal stopped streaming"))))
        };
        while let Err(error) = following().await {
            if let Err(unrecorded) = store.record_journal(source.into(), &[lost(None, &error)], Timestamp::now()).await {
                tracing::warn!(error = %Report::new(unrecorded), cause = %error, "Could not retain journal failure");
            }
            let Some(()) = stop.run_until_cancelled(sleep(Forwarding::INTERVAL)).await else { break };
        }
    }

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
        let stated = Some(&printed).filter(|printed| printed.severity_number() != SeverityNumber::Unspecified).unwrap_or(&journal);
        let (severity_number, severity_text) = (stated.severity_number, stated.severity_text.clone());
        let attributes = printed.attributes.into_iter().filter(|attribute| attribute.key != LOG_IOSTREAM).chain(journal.attributes).collect();
        Some((identity, LogRecord { severity_number, severity_text, event_name: journal.event_name, attributes, ..printed }))
    }
}
