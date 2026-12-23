use futures::future::OptionFuture;

use crate::errors::ServiceError;
use crate::manager::{Control, ServiceManager};
use crate::plan::{Action, Change};
use crate::service::{FileKind, Scope, ServiceId, Start};
use crate::status::ProcessState;

mod calendar;
pub(crate) mod launchctl;
pub(crate) mod property_list;

use self::launchctl::{bootout, bootstrap, domain, require, resume, run, success, target};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn apply(manager: &ServiceManager, change: &Change) -> Result<(), ServiceError> {
    let id @ ServiceId { name, scope } = &change.service;
    let scope = *scope;
    match &change.action {
        Action::Unchanged | Action::Overridden(_) => Ok(()),
        Action::Install(files) => manager.install(change, files).await,
        Action::Remove(paths) => {
            launchctl::stop(manager, id).await?;
            Ok(manager.machine.remove(paths.iter().cloned().chain([manager.uploads(id)]), scope.into()).await?)
        }
        Action::Start(files) | Action::Restart(files) => {
            let (domain, _) = domain(manager, scope).await?;
            let target = format!("{domain}/{name}");
            let logs = &manager.folders(scope).logs;
            manager.machine.exec(["mkdir".as_ref(), "-p".as_ref(), "--".as_ref(), logs.as_os_str()], &[], scope.into()).await?;
            manager.install(change, files).await?;
            let restarts = matches!(change.action, Action::Restart(_));
            OptionFuture::from(restarts.then(|| bootout(manager, scope, &target))).await.transpose()?;
            let Some((list, _)) = files.iter().find(|(_, file)| file.kind == FileKind::PropertyList) else { return Ok(()) };
            let printed = require(manager, Scope::User, &["print-disabled", &domain]).await?;
            if launchctl::disabled(&String::from_utf8_lossy(&printed.stdout), name) {
                require(manager, scope, &["enable", &target]).await?;
            }
            let loads = restarts
                || match launchctl::status(manager, scope, name).await?.process {
                    ProcessState::Running { .. } => false,
                    ProcessState::Exited { .. } | ProcessState::Signalled { .. } => {
                        bootout(manager, scope, &target).await?;
                        true
                    }
                    ProcessState::NotLoaded => true,
                };
            OptionFuture::from(loads.then(|| bootstrap(manager, scope, &domain, list))).await.transpose().map(drop)
        }
    }
}

pub(crate) async fn control(manager: &ServiceManager, id: &ServiceId, action: Control) -> Result<(), ServiceError> {
    let scope = id.scope;
    let target = target(manager, id).await?;
    match action {
        Control::Start | Control::Restart => {
            let arguments = core::iter::once("kickstart").chain((action == Control::Restart).then_some("-k")).chain([target.as_str()]).collect::<Vec<_>>();
            let started = run(manager, scope, &arguments).await?;
            if started.status != 113 {
                return success(manager, &arguments, started).map(drop);
            }
            let lists = [Start::Login, Start::Manual].map(|start| manager.unit_path(id, start));
            let held = manager.machine.read_all(lists.iter().map(AsRef::as_ref), scope.into()).await?;
            match lists.iter().find_map(|list| held.get_key_value(list)) {
                Some((list, bytes)) => {
                    resume(manager, scope, list).await?;
                    OptionFuture::from((!property_list::runs_at_load(bytes)).then(|| kickstart(manager, scope, &target))).await.transpose().map(drop)
                }
                None => success(manager, &arguments, started).map(drop),
            }
        }
        Control::Stop => bootout(manager, scope, &target).await,
        Control::Enable => require(manager, scope, &["enable", &target]).await.map(drop),
        Control::Disable => require(manager, scope, &["disable", &target]).await.map(drop),
        Control::Signal(signal) => require(manager, scope, &["kill", &format!("SIG{signal}"), &target]).await.map(drop),
    }
}

async fn kickstart(manager: &ServiceManager, scope: Scope, target: &str) -> Result<(), ServiceError> { require(manager, scope, &["kickstart", target]).await.map(drop) }
