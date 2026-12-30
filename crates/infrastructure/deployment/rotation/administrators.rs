use core::mem;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use zirbana::app::process::Ready;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::environment::Environment;
use zirbana::reference::{Address, Id, Kind};
use zirbana_machine::Machine;
use zirbana_object_storage::container::Former;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_postgres::databases::ServerSpec;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::roles::{LoginState, Role};
use zirbana_service_manager::{Control, FileState, ProcessState, ServiceId, ServiceManager, supervision::Scope};

use super::{Change, OpenRotation, OutOfService};
use crate::DeploymentError;
use crate::continuity::archiving::BaseBackups;
use crate::continuity::schedule::Scheduled;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::Duty;
use crate::machines::daemons::{manager, service_prefix, unit_place};
use crate::observation::service;
use crate::operator::Operator;
use crate::services::postgres::queues::relays::Relay;
use crate::services::{ServiceTarget, access, object_storage, routers, valkey};
use crate::state::record::{BucketKey, InstanceRecord, Login, draw};
use crate::state::work::rotation::{Administrator, Direction, PostgresLogin, Service};
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CREDENTIALS]

impl PostgresLogin {
    async fn change(candidates: &BTreeMap<String, Self>, (operator, state): (&Operator<'_>, &Snapshot), target: ServiceTarget<'_>, claim: &Claim, change: Change) -> Result<(), DeploymentError> {
        if candidates.is_empty() {
            return Ok(());
        }
        let server = target.postgres()?;
        let follow = async |changes| routers::follow(operator, (state, *target.stored), &server, changes).await;
        if change == Change::End(Direction::Back) {
            for relay in candidates.values() {
                follow(server.remove_login(&relay.next.user).await?).await?;
            }
            return Ok(());
        }
        let recorded = candidates
            .values()
            .map(|relay| {
                let database = &relay.next.object;
                let mut roles = role_names(database);
                roles.additional.extend([relay.former.user.clone(), relay.next.user.clone()]);
                (database.clone(), roles)
            })
            .collect::<Vec<_>>();
        let mut live = server.observe(&ServerSpec { recorded: &recorded, .. }).await?;
        DeploymentError::all(mem::take(&mut live.unread).into_values().map(DeploymentError::from))?;
        let is_active = |role: Option<&Role>| role.and_then(Role::managed).is_some_and(|managed| managed.login == LoginState::Active);
        let (eligible, skipped): (Vec<_>, BTreeMap<_, _>) = candidates
            .iter()
            .map(|(role, relay)| {
                let [principal, former, next] = [role, &relay.former.user, &relay.next.user].map(|user| live.roles.get(user));
                let unmanaged = [principal, former, next].contains(&Some(&Role::Unmanaged));
                let active = is_active(next) || change == Change::Issue && is_active(former);
                let managed = !unmanaged && principal.is_some() && live.databases.contains_key(&relay.next.object);
                let selected = managed && (active || change != Change::Issue);
                selected.then_some((role, relay, active.then_some(&relay.standby))).ok_or((role.as_str(), unmanaged.then_some(relay.next.object.as_str())))
            })
            .partition_result();
        if let Some((role, _)) = skipped.first_key_value() {
            let name = target.stored.name;
            (change == Change::Issue).ok_or_else(|| refused(&target.stored.instance.address(name), format!("the relay login for {role} is no longer managed")))?;
            let revising = OpenRotation::revise(claim, |rotation| {
                let Some(service) = rotation.credentials.services.iter_mut().find(|service| *service.instance == *name) else { return };
                let Some(Administrator::Postgres { relays, .. }) = &mut service.administrator else { return };
                let external = skipped.values().flatten().join(", ");
                rotation.progress.unsupported.extend((!external.is_empty()).then(|| (service.address.clone(), format!("the relay logins for {external} are no longer managed"))));
                relays.retain(|key, _| !skipped.contains_key(key.as_str()));
            });
            revising.await?;
        }
        for (role, relay, standby) in eligible {
            let changes = match change {
                Change::Issue => server.issue(&relay.next.issued(role)).await?,
                Change::End(_) => server.retire_login_pair(role, &relay.former.user, standby).await?,
            };
            follow(changes).await?;
        }
        Ok(())
    }
}

impl Administrator {
    pub(super) fn prepare(stored: InstanceRecord<'_>, engine: ServiceEngine) -> Result<Self, DeploymentError> {
        let random = &mut UnwrapErr(SysRng);
        let login = |bootstrap| stored.administrator(bootstrap).map(|(user, password)| Login { user: user.to_owned(), object: String::new(), password: password.clone() });
        Ok(match engine {
            ServiceEngine::Postgres => {
                let relays = stored
                    .ownership()?
                    .shares
                    .keys()
                    .filter_map(|database| {
                        let principal = engine_role(database, EngineRole::Mover);
                        let (user, password) = stored.instance.login(&principal)?;
                        let former = Login { user: user.to_owned(), object: database.clone(), password: password.clone() };
                        let relay = PostgresLogin { former, next: Login::generate(database), standby: draw(Generated::Password, random) };
                        Some((principal, relay))
                    })
                    .collect();
                Self::Postgres { former: login(ADMINISTRATOR)?, next: Login::generate(ADMINISTRATOR), relays }
            }
            ServiceEngine::Valkey | ServiceEngine::Redis => {
                let bootstrap = zirbana_valkey::ADMINISTRATOR;
                Self::Valkey { former: login(bootstrap)?, next: Login::generate(bootstrap) }
            }
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => {
                let former = BucketKey { id: stored.secret(Generated::AccessKeyId)?.clone(), secret: stored.secret(Generated::SecretAccessKey)?.clone() };
                Self::Bucket { former, next: BucketKey::generate(random) }
            }
            engine => return Err(refused(&stored.instance.address(stored.name), format!("{engine} has no online administrator transition"))),
        })
    }

    pub(super) async fn change(&self, serving: (&Operator<'_>, &Snapshot), target: ServiceTarget<'_>, claim: &Claim, change: Change) -> Result<(), DeploymentError> {
        claim.admit().await?;
        match (self, change) {
            (Self::Postgres { next, relays, .. }, Change::Issue) => {
                target.postgres()?.issue_administrator((&next.user, &next.password)).await?;
                PostgresLogin::change(relays, serving, target, claim, change).await
            }
            (Self::Postgres { former, next, relays }, Change::End(direction)) => {
                PostgresLogin::change(relays, serving, target, claim, change).await?;
                let (_, ending) = direction.current_and_ending(former, next);
                Ok(target.postgres()?.retire_administrator(&ending.user).await?)
            }
            (Self::Valkey { next, former }, change) => {
                let container = target.container();
                let (server, within) = (valkey::server(target, &container)?, Ready::within().into());
                match change {
                    Change::Issue => server.issue_administrator(former.into(), next.into(), within).await?,
                    Change::End(direction) => {
                        let (current, ending) = direction.current_and_ending(former, next);
                        server.retire_administrator(current.into(), &ending.user, within).await?;
                    }
                }
                Ok(())
            }
            (Self::Bucket { former, next }, Change::Issue) => object_storage::change_administrator(target, next.access(), Some(Former::Overlapping(former.access()))).await,
            (Self::Bucket { former, next }, Change::End(direction)) => {
                let (current, ending) = direction.current_and_ending(former, next);
                object_storage::change_administrator(target, current.access(), Some(Former::Retired(ending.access()))).await
            }
        }
    }
}

// --- [CONSUMERS]

pub(super) async fn move_host(operator: &Operator<'_>, named: &Environment, claim: &Claim, host: &Id<{ Kind::Machine }>, services: &[&Service]) -> Result<(), DeploymentError> {
    let state = claim.state();
    let configured = named.machines.iter().find(|machine| machine.id == *host).ok_or_else(|| refused(&Address::from(host), "has no machine in the recorded declaration"))?;
    let connection = operator.connections(named).client(configured, &state).await?;
    claim.admit().await?;
    let administered = services.iter().copied().filter(|service| service.is_administered()).collect::<Vec<_>>();
    if !administered.is_empty() {
        renew_settings(operator, &state, Machine::from(connection.clone()), (host, &administered)).await?;
    }
    let servers = services.iter().filter_map(|service| state.services.member(&service.instance, Some(host.name())).ok());
    let mut volumes = servers.filter_map(|server| Some((server, state.member_volume(server)?.name()))).peekable();
    if volumes.peek().is_some() {
        let docker = claim.fenced(operator.engine(&connection)?);
        for (server, volume) in volumes {
            access::keep(&docker, &operator.project, &state, server, volume).await?;
        }
    }
    Ok(())
}

async fn renew_settings(operator: &Operator<'_>, state: &Snapshot, machine: Machine, (host, services): (&Id<{ Kind::Machine }>, &[&Service])) -> Result<(), DeploymentError> {
    let home = machine.home().await?;
    let (manager, project) = (manager(machine, &home), &operator.project);
    let instances = services.iter().map(|service| &*service.instance).collect::<BTreeSet<_>>();
    let installed = manager.installed(&service_prefix(project), Scope::System).await?;
    let find_unit = |duty: HostDuty| Some(unit_place(project, duty)).filter(|(unit, _)| installed.iter().any(|held| held.service == *unit));
    let is_archived = services.iter().any(|service| service.administrator.is_some() && state.service_volumes(&service.instance).next().is_some());
    let archiving = [HostDuty::Backup, HostDuty::BackupSanitized].into_iter().filter_map(find_unit).filter(|_| is_archived);
    let relay = find_unit(HostDuty::OutboxRelay).filter(|_| services.iter().any(|service| service.relay_count() != 0));
    let monitor = find_unit(HostDuty::Monitor).filter(|_| services.iter().any(|service| matches!(service.administrator, None | Some(Administrator::Postgres { .. }))));
    for unit in archiving {
        let change = |mut archive: Scheduled| archive.record.replace_administrators(&instances, &state.services).then_some(archive);
        replace_settings(&manager, host, &unit, change).await?;
    }
    if let Some(unit) = find_unit(HostDuty::BaseBackup).filter(|_| is_archived) {
        let change = |mut copying: BaseBackups| copying.record.replace_administrators(&instances, &state.services).then_some(copying);
        replace_settings(&manager, host, &unit, change).await?;
    }
    if let Some(unit) = &relay
        && replace_settings(&manager, host, unit, |relay: Relay| relay.replace_credentials(&instances, &state.services)).await? == FileState::Outdated
    {
        manager.control(&unit.0, Control::Restart).await?;
    }
    if let Some(unit) = &monitor
        && replace_settings(&manager, host, unit, |settings: service::Settings| settings.replace_credentials(&instances, &state.services)).await? == FileState::Outdated
    {
        manager.control(&unit.0, Control::Restart).await?;
    }
    Ok(())
}

async fn replace_settings<D: Duty>(
    manager: &ServiceManager,
    host: &Id<{ Kind::Machine }>,
    (unit, path): &(ServiceId, PathBuf),
    change: impl FnOnce(D) -> Option<D>,
) -> Result<FileState, DeploymentError> {
    let replacing = manager.replace_file(unit, path, |held| Ok::<_, DeploymentError>(change(read(held)?).map(|next| serde_json::to_vec(&next)).transpose()?));
    let state = Some(replacing.await?).filter(|state| *state != FileState::Absent);
    state.ok_or_else(|| refused(&Address::from(host), format!("cannot move the credentials of installed service {unit} without its settings")))
}

// --- [BACKUPS]

async fn backup(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Id<{ Kind::Machine }>) -> Result<(ServiceManager, [ServiceId; 2]), DeploymentError> {
    let configured = named.machines.iter().find(|machine| machine.id == *name);
    let configured = configured.ok_or_else(|| refused(&Address::from(name), "has no machine in the recorded declaration"))?;
    let machine = Machine::from(operator.connections(named).client(configured, state).await?);
    let home = machine.home().await?;
    Ok((manager(machine, &home), [HostDuty::Backup, HostDuty::BackupSanitized].map(|duty| unit_place(&operator.project, duty).0)))
}

pub(super) async fn running_backups(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    state: &Snapshot,
    (services, away): (&[Service], &OutOfService),
) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
    let archived = services.iter().filter(|service| service.administrator.is_some() && state.service_volumes(&service.instance).next().is_some());
    let machines = archived.flat_map(|service| service.hosts(state)).filter(|machine| !away.holds(machine)).collect::<BTreeSet<_>>();
    let reading = stream::iter(machines).map(async |name| {
        let (manager, units) = backup(operator, named, state, name).await?;
        let statuses = stream::iter(&units).then(async |unit| manager.status(unit).await);
        let is_running = statuses.try_any(async |status| status.as_ref().is_some_and(|unit| matches!(unit.process, ProcessState::Running { .. }))).await?;
        Ok::<_, DeploymentError>(is_running.then(|| name.clone()))
    });
    run.bounded(async || reading.buffer_unordered(run.parallel.get()).try_filter_map(async |machine| Ok(machine)).try_collect().await).await
}

pub(super) async fn wait_for_backup(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let (manager, units) = backup(operator, named, state, name).await?;
    Ok(stream::iter(&units).map(Ok).try_for_each(async |unit| manager.wait_until_ended(unit).await.map(drop)).await?)
}
