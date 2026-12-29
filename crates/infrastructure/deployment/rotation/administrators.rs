use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::app::process::Ready;
use zirbana::daemon::{BACKUP, BACKUP_SANITIZED, COLLECTOR, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::Docker;
use zirbana_machine::Machine;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::databases::ServerSpec;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::roles::RoleState;
use zirbana_provisioning::outputs::Exposed;
use zirbana_service_manager::{Control, EnvironmentUpdate, ServiceId, ServiceManager, ServiceStatus, supervision::Scope};

use super::services::Service;
use super::{Change, Rotation};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, VARIABLE};
use crate::machines::daemons::{manager, service_prefix};
use crate::observation::collection;
use crate::operator::Operator;
use crate::services::{ServiceTarget, access, object_storage, postgres, valkey};
use crate::state::record::{Authority, BucketKey, Instance, InstanceRecord, Login, ShareCredentials, draw};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum Administrator {
    Postgres { former: Login, next: Login, relays: BTreeMap<String, Relay> },
    Valkey { former: Login, next: Login },
    Bucket { former: BucketKey, next: BucketKey },
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Relay {
    former: Login,
    next: Login,
    #[serde_as(serialize_as = "Exposed")]
    standby: SecretString,
}

impl Relay {
    async fn change(candidates: &BTreeMap<String, Self>, target: ServiceTarget<'_>, claim: &Claim, change: Change) -> Result<(), DeploymentError> {
        if candidates.is_empty() {
            return Ok(());
        }
        let server = target.postgres()?;
        if change == Change::Withdraw {
            for relay in candidates.values() {
                server.remove_login(&relay.former.user).await?;
            }
            return Ok(());
        }
        let recorded = candidates
            .values()
            .map(|relay| {
                let database = &relay.next.object;
                let mut roles = postgres::role_names(database);
                roles.additional.extend([relay.former.user.clone(), relay.next.user.clone()]);
                (database.clone(), roles)
            })
            .collect::<Vec<_>>();
        let (live, unread) = server.observe(&ServerSpec { recorded: &recorded, .. }).await?;
        DeploymentError::all(unread.into_values().map(DeploymentError::from))?;
        let state = |user: &str| live.roles.get(user).map(|login| login.state);
        let (eligible, skipped): (Vec<_>, BTreeMap<_, _>) = candidates
            .iter()
            .map(|(role, relay)| {
                let [principal, former, next] = [role, &relay.former.user, &relay.next.user].map(|user| state(user));
                let unmanaged = [principal, former, next].contains(&Some(RoleState::Unmanaged));
                let active = next == Some(RoleState::Active) || change == Change::Issue && former == Some(RoleState::Active);
                let managed = !unmanaged && principal.is_some() && live.databases.contains_key(&relay.next.object);
                let selected = managed && (active || change == Change::Retire);
                selected.then_some((role, relay, active.then_some(&relay.standby))).ok_or((role.as_str(), unmanaged.then_some(relay.next.object.as_str())))
            })
            .partition_result();
        if let Some((role, _)) = skipped.first_key_value() {
            let name = target.stored.name;
            (change == Change::Issue).ok_or_else(|| refused(&target.stored.instance.address(name), format!("the relay login for {role} is no longer managed")))?;
            claim
                .update(|draft| {
                    let rotation = draft.rotation.as_deref_mut().ok_or(Rotation::ABSENT)?;
                    let service = rotation.services.iter_mut().find(|service| service.instance == *name).ok_or(Rotation::ABSENT)?;
                    let Some(Administrator::Postgres { relays, .. }) = &mut service.administrator else { return Err(Rotation::ABSENT) };
                    let external = skipped.values().flatten().join(", ");
                    rotation.unsupported.extend((!external.is_empty()).then(|| (service.address.clone(), format!("the relay logins for {external} are no longer managed"))));
                    relays.retain(|key, _| !skipped.contains_key(key.as_str()));
                    Ok(())
                })
                .await?;
        }
        for (role, relay, standby) in eligible {
            match change {
                Change::Issue => server.issue(&relay.next.issued(role)).await?,
                Change::Retire => server.retire_login_pair(role, &relay.former.user, standby).await?,
                Change::Withdraw => server.remove_login(&relay.former.user).await?,
            }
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
                        let relay = Relay { former, next: Login::generate(database), standby: draw(Generated::Password, random) };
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

    pub(super) const fn relays(&self) -> Option<&BTreeMap<String, Relay>> {
        match self {
            Self::Postgres { relays, .. } => Some(relays),
            Self::Valkey { .. } | Self::Bucket { .. } => None,
        }
    }

    // --- [CREDENTIALS]

    pub(super) fn activate(&self, held: &mut Instance) {
        let bootstrap = match self {
            Self::Postgres { .. } => Some(ADMINISTRATOR),
            Self::Valkey { .. } => Some(zirbana_valkey::ADMINISTRATOR),
            Self::Bucket { .. } => None,
        };
        let former = match self {
            Self::Postgres { former, next, .. } | Self::Valkey { former, next } => {
                held.credentials.administrator = Some(next.user.clone()).filter(|user| bootstrap != Some(user.as_str()));
                held.secrets.insert(Generated::Password, next.password.clone());
                Authority::Login(former.clone())
            }
            Self::Bucket { former, next } => {
                held.secrets.extend([(Generated::AccessKeyId, next.id.clone()), (Generated::SecretAccessKey, next.secret.clone())]);
                Authority::Bucket(former.clone())
            }
        };
        held.credentials.former_administrator = Some(former);
        for (role, relay) in self.relays().into_iter().flatten() {
            held.credentials.overlapping_logins.extend((relay.former.user != *role).then(|| (role.clone(), relay.former.clone())));
            held.credentials.sign_in_as(role, &relay.next);
        }
    }

    pub(super) fn reversed(self) -> Self {
        match self {
            Self::Postgres { former, next, relays } => {
                let relays = relays.into_iter().map(|(role, Relay { former, next, standby })| (role, Relay { former: next, next: former, standby }));
                Self::Postgres { former: next, next: former, relays: relays.collect() }
            }
            Self::Valkey { former, next } => Self::Valkey { former: next, next: former },
            Self::Bucket { former, next } => Self::Bucket { former: next, next: former },
        }
    }

    pub(super) fn forget(&self, held: &mut Instance) {
        held.credentials.former_administrator = None;
        self.relays().into_iter().flat_map(BTreeMap::keys).for_each(|role| drop(held.credentials.overlapping_logins.remove(role)));
    }

    pub(super) fn withdrawing(&self, held: &mut Instance) {
        self.forget(held);
        for (role, relay) in self.relays().into_iter().flatten() {
            drop(held.shares.insert(role.clone(), ShareCredentials::Login { password: relay.standby.clone() }));
        }
    }

    // --- [SERVERS]

    pub(super) async fn change(&self, target: ServiceTarget<'_>, claim: &Claim, change: Change) -> Result<(), DeploymentError> {
        claim.admit().await?;
        match (self, change) {
            (Self::Postgres { next, relays, .. }, Change::Issue) => {
                target.postgres()?.issue_administrator((&next.user, &next.password)).await?;
                Relay::change(relays, target, claim, change).await
            }
            (Self::Postgres { former, relays, .. }, Change::Retire | Change::Withdraw) => {
                Relay::change(relays, target, claim, change).await?;
                Ok(target.postgres()?.retire_administrator(&former.user).await?)
            }
            (Self::Valkey { next, former }, change) => {
                let container = target.container();
                let (server, within) = (valkey::server(target, &container)?, Ready::within().into());
                match change {
                    Change::Issue => server.issue_administrator((&former.user, &former.password), (&next.user, &next.password), within).await?,
                    Change::Retire | Change::Withdraw => server.retire_administrator((&next.user, &next.password), &former.user, within).await?,
                }
                Ok(())
            }
            (Self::Bucket { former, next }, _) => object_storage::rotate_administrator(target, former.access(), next.access(), change != Change::Issue).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn move_consumers(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, services: &[Service]) -> Result<(), DeploymentError> {
    let state = claim.state();
    let hosts = services.iter().filter_map(|service| Some((service.consumer()?, service))).into_group_map();
    let moving = stream::iter(hosts).map(async |(name, affected)| {
        let address = Address::from(Segment::Machine(name.clone()));
        let configured = named.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(&address, "has no machine in the recorded declaration"))?;
        let connections = operator.connections(named);
        let connection = connections.client(configured, &state).await?;
        let machine = Machine::from(connection.clone());
        let home = machine.home().await?;
        let manager = manager(machine, &home);
        let prefix = service_prefix(&operator.project);
        claim.admit().await?;
        let changed_instances = affected.iter().map(|service| &service.instance).collect::<BTreeSet<_>>();
        let mut volumes = affected.iter().filter(|service| service.administrator.is_some()).filter_map(|service| Some((&service.instance, state.service_volume(&service.instance)?.1))).peekable();
        let installed = manager.installed(&prefix, Scope::System).await?;
        let find_unit = |suffix: &str| installed.iter().map(|held| &held.service).find(|id| id.name.strip_prefix(&prefix) == Some(suffix));
        let has_volumes = volumes.peek().is_some();
        let archiving = [BACKUP, BACKUP_SANITIZED].into_iter().filter_map(find_unit).filter(|_| has_volumes);
        let relay = find_unit(OUTBOX_RELAY).filter(|_| affected.iter().any(|service| service.relay_count() != 0));
        let collector = find_unit(COLLECTOR).filter(|_| affected.iter().any(|service| matches!(service.administrator, None | Some(Administrator::Postgres { .. }))));
        let missing = |unit: &ServiceId| refused(&address, format!("cannot move the credentials of installed service {unit} without its settings"));
        let update = async |unit: &ServiceId, revision: Option<String>| {
            let replace = |encoded: &str| {
                let mut duty = Duty::read(encoded)?;
                let renewed = match (&mut duty, revision) {
                    (Duty::Collect(settings), Some(revision)) => {
                        settings.revision = revision;
                        true
                    }
                    (Duty::Archive(archive), None) => archive.record.replace_administrators(&changed_instances, &state.services),
                    (Duty::Relay(logins), None) => logins.iter_mut().filter_map(|login| login.renew(&changed_instances, &state.services)).count() != 0,
                    _ => return Err(missing(unit)),
                };
                renewed.then(|| duty.encode()).transpose()
            };
            match manager.update_systemd_environment::<DeploymentError>(unit, None, VARIABLE, replace).await? {
                EnvironmentUpdate::Missing => Err(missing(unit)),
                EnvironmentUpdate::Unrelated => Ok(false),
                EnvironmentUpdate::Updated => Ok(true),
            }
        };
        for unit in archiving {
            update(unit, None).await?;
        }
        if let Some(unit) = relay
            && update(unit, None).await?
        {
            manager.control(unit, Control::Restart).await?;
        }
        if let Some(unit) = collector {
            match collection::replace_credentials(&manager.machine, &operator.project, &changed_instances, &state.services).await? {
                collection::Replacement::Missing => return Err(missing(unit)),
                collection::Replacement::Unrelated => (),
                collection::Replacement::Updated(revision) => {
                    update(unit, Some(revision)).await?;
                    manager.control(unit, Control::Restart).await?;
                }
            }
        }
        if has_volumes {
            let docker = claim.fenced(Docker::connect(zirbana_docker::Host::from(&connection))?);
            for (instance, retained) in volumes {
                access::keep(&docker, &operator.project, &state, instance, &retained.volume).await?;
            }
        }
        Ok::<_, DeploymentError>(())
    });
    run.bounded(async || DeploymentError::all(moving.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))).await
}

// --- [BACKUPS]

async fn backup(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name) -> Result<(ServiceManager, [ServiceId; 2]), DeploymentError> {
    let configured = named.machines.iter().find(|machine| machine.id.name() == name);
    let configured = configured.ok_or_else(|| refused(&Address::from(Segment::Machine(name.clone())), "has no machine in the recorded declaration"))?;
    let machine = Machine::from(operator.connections(named).client(configured, state).await?);
    let home = machine.home().await?;
    let unit = |duty: &str| ServiceId::new(format!("{}{duty}", service_prefix(&operator.project)), Scope::System);
    Ok((manager(machine, &home), [BACKUP, BACKUP_SANITIZED].map(unit)))
}

pub(super) async fn running_backups(run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, services: &[Service]) -> Result<BTreeSet<Name>, DeploymentError> {
    let archived = services.iter().filter(|service| service.administrator.is_some() && state.service_volume(&service.instance).is_some());
    let machines = archived.filter_map(Service::consumer).collect::<BTreeSet<_>>();
    let reading = stream::iter(machines).map(async |name| {
        let (manager, units) = backup(operator, named, state, name).await?;
        let statuses = stream::iter(&units).then(async |unit| manager.status(unit.scope, &unit.name).await);
        let is_running = statuses.try_any(async |status| status.as_ref().is_some_and(ServiceStatus::needs_stop)).await?;
        Ok::<_, DeploymentError>(is_running.then(|| name.clone()))
    });
    run.bounded(async || reading.buffer_unordered(run.parallel.get()).try_filter_map(async |machine| Ok(machine)).try_collect().await).await
}

pub(super) async fn wait_for_backup(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name) -> Result<(), DeploymentError> {
    let (manager, units) = backup(operator, named, state, name).await?;
    Ok(stream::iter(&units).map(Ok).try_for_each(async |unit| manager.wait_until_ended(unit).await.map(drop)).await?)
}
