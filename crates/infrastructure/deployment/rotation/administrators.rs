use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::sync::OnceCell;
use zirbana::daemon::{BACKUP, COLLECTOR, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::reference::{Address, Segment};
use zirbana_docker::Docker;
use zirbana_machine::Machine;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::databases::ServerSpec;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::roles::RoleState;
use zirbana_provisioning::execution::Exposed;
use zirbana_service_manager::{Control, EnvironmentUpdate, ProcessState, ServiceId, supervision::Scope};
use zirbana_valkey::container::administration;

use super::services::Service;
use super::{Change, Rotation};
use crate::DeploymentError;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::machines::{
    bootstrap::{destination, install_remote},
    daemons::{manager, service_prefix},
};
use crate::observation::collection;
use crate::operator::Operator;
use crate::record::{Authority, BucketKey, Instance, InstanceRecord, Login, ShareCredentials, draw};
use crate::services::{ServiceTarget, access, object_storage, postgres, valkey};
use crate::state::Claim;
use crate::storage::refused;
use crate::worker::{Duty, VARIABLE};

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
    former: String,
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
        let recorded = candidates
            .values()
            .map(|relay| {
                let database = &relay.next.object;
                let mut roles = postgres::role_names(database);
                roles.additional.extend([relay.former.clone(), relay.next.user.clone()]);
                (database.clone(), roles)
            })
            .collect::<Vec<_>>();
        let spec = ServerSpec { databases: &[], logins: &[], recorded: &recorded, .. };
        let (live, unread) = server.observe(&spec, &BTreeMap::new()).await?;
        DeploymentError::all(unread.into_values().map(DeploymentError::from))?;
        let state = |user: &str| live.roles.get(user).map(|login| login.state);
        let (eligible, skipped): (Vec<_>, BTreeMap<_, _>) = candidates
            .iter()
            .map(|(role, relay)| {
                let [principal, former, next] = [role, &relay.former, &relay.next.user].map(|user| state(user));
                let unmanaged = [principal, former, next].contains(&Some(RoleState::Unmanaged));
                let active = next == Some(RoleState::Active) || change == Change::Issue && former == Some(RoleState::Active);
                let managed = !unmanaged && principal.is_some() && live.databases.contains_key(&relay.next.object);
                (managed && active).then_some((role, relay)).ok_or((role.as_str(), unmanaged.then_some(relay.next.object.as_str())))
            })
            .partition_result();
        if let Some((role, _)) = skipped.first_key_value() {
            let name = target.stored.name;
            (change == Change::Issue).ok_or_else(|| refused(&target.stored.instance.address(name), format!("the relay login for {role} is inactive or no longer managed")))?;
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
        for (role, relay) in eligible {
            match change {
                Change::Issue => server.issue_login(&relay.next.object, role, &relay.next.user, &relay.next.password).await?,
                Change::Retire => server.retire_login_pair(role, &relay.former, Some(&relay.standby)).await?,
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
                        let (former, _) = stored.instance.login(&principal)?;
                        let relay = Relay { former: former.to_owned(), next: Login::generate(database), standby: draw(Generated::Password, random) };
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
        let former = match self {
            Self::Postgres { former, next, .. } | Self::Valkey { former, next } => {
                held.credentials.administrator = Some(next.user.clone());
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
            let previous = held.credentials.logins.insert(role.clone(), relay.next.clone());
            held.credentials.overlapping_logins.extend(previous.map(|login| (role.clone(), login)));
        }
    }

    pub(super) fn withdrawing(&self, held: &mut Instance) {
        held.credentials.former_administrator = None;
        for (role, relay) in self.relays().into_iter().flatten() {
            drop(held.credentials.overlapping_logins.remove(role));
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
            (Self::Postgres { former, relays, .. }, Change::Retire) => {
                Relay::change(relays, target, claim, change).await?;
                Ok(target.postgres()?.retire_administrator(&former.user).await?)
            }
            (Self::Valkey { next, former }, _) => {
                let previous = match change {
                    Change::Issue => {
                        valkey::connected(target, async |server| Ok(server.issue_administrator(&next.user, &next.password).await?)).await?;
                        valkey::login(target, &next.user, &next.password).await?;
                        Some((former.user.as_str(), &former.password))
                    }
                    Change::Retire => None,
                };
                for file in administration((&next.user, &next.password), previous) {
                    target.docker.replace_file(&target.project.namespace, &target.container(), file).await?;
                }
                if change == Change::Retire {
                    valkey::connected(target, async |server| Ok(server.retire_administrator(&former.user).await?)).await?;
                }
                Ok(())
            }
            (Self::Bucket { former, next }, _) => object_storage::rotate_administrator(target, former.access(), next.access(), change == Change::Retire).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn move_consumers(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, services: &[Service]) -> Result<(), DeploymentError> {
    let state = claim.state();
    let hosts = services.iter().filter_map(|service| Some((service.consumer()?, service))).into_group_map();
    let checksums = &OnceCell::new();
    let moving = stream::iter(hosts).map(async |(name, affected)| {
        let address = Address::from(Segment::Machine(name.clone()));
        let configured = named.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(&address, "has no machine in the recorded declaration"))?;
        let connections = operator.connections(named);
        let connection = connections.client(configured, &state).await?;
        let machine = Machine::from(connection.clone());
        let folder = destination(&machine, name).await?;
        let manager = manager(machine, &folder.home);
        let prefix = service_prefix(&operator.project);
        claim.admit().await?;
        let changed_instances = affected.iter().map(|service| &service.instance).collect::<BTreeSet<_>>();
        let mut volumes = affected.iter().filter(|service| service.administrator.is_some()).filter_map(|service| Some((&service.instance, state.service_volume(&service.instance)?.1))).peekable();
        let installed = manager.installed(&prefix, Scope::System).await?;
        let find_unit = |suffix: &str| installed.iter().map(|held| &held.service).find(|id| id.name.strip_prefix(&prefix) == Some(suffix));
        let has_volumes = volumes.peek().is_some();
        let backup = find_unit(BACKUP).filter(|_| has_volumes);
        let relay = find_unit(OUTBOX_RELAY).filter(|_| affected.iter().any(|service| service.relay_count() != 0));
        let collector = find_unit(COLLECTOR).filter(|_| affected.iter().any(|service| matches!(service.administrator, None | Some(Administrator::Postgres { .. }))));
        let has_workers = backup.or(relay).or(collector).is_some();
        let engine = OptionFuture::from(has_workers.then_some(async {
            let version = install_remote(&connection, name, &folder, &operator.host.engine, checksums, &BTreeSet::from([Scope::System])).await?;
            Ok::<_, DeploymentError>(EngineHome::System.path(Location::Engine { version: &version }))
        }))
        .await
        .transpose()?;
        let missing = |unit: &ServiceId| refused(&address, format!("cannot move the credentials of installed service {unit} without its settings"));
        let update = async |unit: &ServiceId, revision: Option<String>| {
            let replace = |encoded: &str| {
                let current: Duty = zirbana::decoding::read(encoded.as_bytes())?;
                let revised = match (current, revision) {
                    (Duty::Collect { path, .. }, Some(revision)) => Some(Duty::Collect { path, revision }),
                    (_, Some(_)) => return Err(missing(unit)),
                    (mut duty, None) => duty.replace_service_credentials(&changed_instances, &state.services).then_some(duty),
                };
                revised.as_ref().map(serde_json::to_string).transpose().map_err(DeploymentError::from)
            };
            match manager.update_systemd_environment::<DeploymentError>(unit, engine.as_deref(), VARIABLE, replace).await? {
                EnvironmentUpdate::Missing => Err(missing(unit)),
                EnvironmentUpdate::Unrelated => Ok(false),
                EnvironmentUpdate::Updated => Ok(true),
            }
        };
        let saved = match backup {
            Some(unit) if update(unit, None).await? => Some(unit),
            _ => None,
        };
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
        if let Some(unit) = saved {
            let status = async || manager.status(unit.scope, &unit.name).await?.ok_or_else(|| refused(&address, format!("its service manager is offline while waiting for `{}`", unit.name)));
            while matches!(status().await?.process, ProcessState::Running { .. }) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Ok::<_, DeploymentError>(())
    });
    run.bounded(async || DeploymentError::all(moving.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))).await
}
