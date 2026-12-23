use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_machine::Machine;
use zirbana_service_manager::{Schedule, ScheduledService, Scope, ServiceId};

use super::BackupError;
use crate::DeploymentError;
use crate::host::Host;
use crate::machines::daemons::{manager, service_name};

pub(crate) async fn schedule(document: &Document, named: &Environment, host: &Host) -> Result<(), DeploymentError> {
    let identity = format!("{}/{}", document.backend, named.id.name());
    let name = service_name(&format!("backup-{}", hex::encode(&hmac_sha256::Hash::hash(identity.as_bytes())[..12])));
    let services = manager(Machine::Local, &host.home);
    let id = ServiceId::new(name, Scope::User);
    services.recover(&id.name, NonZero::<usize>::MIN).await?;
    let change = match (&named.backup, &named.backup_policy) {
        (Some(_), Some(policy)) => {
            let basis = basis(document, named)?;
            let arguments = vec![
                "backup".to_owned(),
                "create".to_owned(),
                named.id.name().to_string(),
                format!("--directory={}", text(&host.root)?),
                format!("--home={}", text(&host.home)?),
                format!("--path={}", text(Path::new(&host.path))?),
                format!("--scheduled-basis={basis}"),
            ];
            let scheduled = ScheduledService {
                id,
                schedule: Schedule::Interval(policy.every.into()),
                program: text(&host.engine.path)?.to_owned(),
                arguments,
                environment: BTreeMap::new(),
                working_directory: Some(host.root.clone()),
                background: false,
            };
            services.plan_schedule(&scheduled).await?
        }
        _ => services.plan_schedule_removal(id).await?,
    };
    Ok(services.apply_change(&change).await?)
}

pub fn scheduled_basis(document: &Document, environment: &Name, expected: &str) -> Result<(), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    (basis(document, named)? == expected).then_some(()).ok_or_else(|| BackupError::ScheduleChanged(environment.clone()).into())
}

fn basis(document: &Document, named: &Environment) -> Result<String, DeploymentError> {
    let contract = serde_jcs::to_vec(&(&document.backend, &named.id, &document.state, &named.backup, named.backup_policy))?;
    Ok(hex::encode(hmac_sha256::Hash::hash(&contract)))
}

fn text(path: &Path) -> Result<&str, io::Error> { path.to_str().ok_or_else(|| io::Error::other(format!("cannot encode path `{}` for the supervisor", path.display()))) }
