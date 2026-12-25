use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::BACKUP;
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana_backup::{Capture, RepositoryError};
use zirbana_docker::Host;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine, ports};
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::{Scope, Stop};
use zirbana_service_manager::{Schedule, Service, ServiceId, Timing};

use super::{Backups, Database, Failure, capture, databases, each, repository};
use crate::accounts::Accounts;
use crate::accounts::credentials::Secret;
use crate::host::Run;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::ownership::project;
use crate::record::{self, Record};
use crate::services::ServiceTarget;
use crate::worker::{Duty, VARIABLE};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    schedule: BackupSchedule,
    databases: BTreeSet<Database>,
    record: Record,
    credentials: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn required<'declared>(named: &'declared Environment, instances: &[Instance]) -> Option<(&'declared Store, BackupSchedule, BTreeSet<Database>)> {
    let backups = named.backup.as_ref()?;
    let databases = databases(instances).map(|(database, _)| database).collect::<BTreeSet<_>>();
    Some((&backups.store, backups.schedule?, databases)).filter(|(.., databases)| !databases.is_empty())
}

pub(crate) fn service(Operator { document, project, held, .. }: &Operator<'_>, named: &Environment, instances: &[Instance], record: &Record) -> Result<Option<Service>, DeploymentError> {
    let Some((store, schedule, databases)) = required(named, instances) else { return Ok(None) };
    let sources = databases.iter().map(|database| &database.instance).collect::<BTreeSet<_>>().into_iter().map(|instance| {
        let stored = record.stored(instance)?;
        let engine = stored.ownership()?.engine;
        let system_identifier = stored.instance.system_identifier;
        (engine != ServiceEngine::Postgres || system_identifier.is_some()).ok_or_else(|| PlanError::unrecorded(instance))?;
        let source = record::Instance {
            secrets: [(Generated::Password, stored.secret(Generated::Password)?.clone())].into(),
            ports: ports(engine).iter().map(|&port| Ok((port, stored.port(port)?))).collect::<Result<_, RecordError>>()?,
            system_identifier,
            ownership: stored.instance.ownership.clone(),
            ..record::Instance::default()
        };
        Ok::<_, DeploymentError>((instance.clone(), source))
    });
    let sources = Record { instances: sources.collect::<Result<_, _>>()? };
    let secret = Secret::from(store);
    let variables = secret.variables().chain(secret.ancillary_variables());
    let credentials = variables.filter_map(|name| Some((name.to_string(), held.names.get(name.as_ref())?.expose_secret().to_owned()))).collect();
    let scheduled = Scheduled { backend: document.backend.clone(), environment: named.id.name().clone(), store: store.clone(), schedule, databases, record: sources, credentials };
    Ok(Some(Service {
        id: ServiceId::new(format!("{}{BACKUP}", service_prefix(project)), Scope::System),
        program: engine_path(EngineHome::System).display().to_string(),
        arguments: Duty::command(),
        environment: [(VARIABLE.to_owned(), serde_json::to_string(&Duty::Archive(Box::new(scheduled)))?)].into(),
        schedule: Some(Schedule { timing: Timing::Interval(schedule.every.0), within: schedule.limit().into() }),
        stop: Stop { signal: None, within: Duration::from_secs(90) },
        ..
    }))
}

pub(crate) async fn run(run: &Run, Scheduled { backend, environment, store, schedule, databases, record, credentials }: Scheduled) -> Result<Backups, DeploymentError> {
    let (id, project) = (Uuid::now_v7(), &project(&backend, &environment));
    let connecting = async || {
        let docker = Host::socket(SYSTEM_SOCKET.as_ref()).answer().await?;
        let accounts = Accounts::new(&credentials.into_iter().map(|(name, value)| (name, value.into())).collect(), true);
        Ok::<_, DeploymentError>((docker, repository(&backend, &environment, &store, &accounts).await?))
    };
    let (docker, storage) = &run.bounded(connecting).await?;
    let save = async |database: &Database| {
        let saving = async || {
            let target = ServiceTarget { docker, project, stored: record.stored(&database.instance)?, bound: NonZero::<usize>::MIN };
            let (source, file) = capture(target, &database.name).await?;
            let capture = Capture { subject: &database.subject(), id, captured: source.captured(), is_scheduled: true, description: &source, file: file.path(), retain_until: None };
            Ok::<_, DeploymentError>(storage.save(capture).await?)
        };
        let archive = run.bounded(saving).await?;
        let (unread, unretained) = match run.bounded(async || storage.retain(&archive, schedule.keep.into(), run.parallel).await.map_err(DeploymentError::from)).await {
            Ok((_, unread)) => (unread, None),
            Err(DeploymentError::Repository(RepositoryError::Unremoved { removed, left, unread })) => (unread, Some(RepositoryError::Unremoved { removed, left, unread: Vec::new() }.into())),
            Err(source) => (Vec::new(), Some(source)),
        };
        Ok((archive, unread, unretained.map(|source| Failure::new(database.clone(), source))))
    };
    let discard = async |database: &Database| {
        let subject = database.subject();
        let discarding = storage.discard_unfinished(&subject, |upload, _| upload != id && upload.get_version_num() == id.get_version_num(), run.parallel);
        run.bounded(async || discarding.await.map_err(DeploymentError::from)).await
    };
    let (saved, discarded) = tokio::join!(Box::pin(each(run, &databases, save)), each(run, &databases, discard));
    let ((saved, unsaved), (_, left)) = (saved?, discarded?);
    let (archives, unread, unretained): (Vec<_>, Vec<_>, Vec<_>) = saved.into_iter().collect();
    Ok(Backups { archives, unread: unread.concat(), failures: unsaved.into_iter().chain(unretained.into_iter().flatten()).chain(left).collect(), ..Backups::default() })
}
