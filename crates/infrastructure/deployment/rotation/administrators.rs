use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::sync::OnceCell;
use zirbana::daemon::{BACKUP, COLLECTOR, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::Recorded;
use zirbana_docker::{Docker, containers::is_running};
use zirbana_machine::Machine;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_provisioning::execution::Exposed;
use zirbana_service_manager::{Control, ProcessState, ServiceId, supervision::Scope};
use zirbana_valkey::container::administration;

use super::services::locations;
use crate::DeploymentError;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::machines::{
    bootstrap::{destination, install_remote},
    daemons::{manager, service_prefix},
};
use crate::observation::collection;
use crate::operator::Operator;
use crate::record::{Authority, BucketKey, Instance, InstanceRecord, Login, draw};
use crate::services::{ServiceTarget, access, object_storage, postgres, valkey};
use crate::state::{Claim, Snapshot};
use crate::storage::refused;
use crate::worker::{Duty, VARIABLE};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Administrator {
    pub(super) instance: Name,
    pub(super) machine: Option<Name>,
    pub(super) address: Address,
    engine: ServiceEngine,
    replacement: Replacement,
}

impl Rename for Administrator {
    fn renamed(self, renames: &Renames) -> Self {
        let machine = self.machine.map(|name| renames.name::<{ Kind::Machine }>(name));
        Self { machine, address: self.address.renamed(renames), ..self }
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum Replacement {
    Hosted {
        server: Recorded,
        #[serde_as(serialize_as = "Exposed")]
        next: SecretString,
    },
    Postgres {
        former: Login,
        next: Login,
        relays: BTreeMap<String, Relay>,
    },
    Valkey {
        former: Login,
        next: Login,
    },
    Bucket {
        former: BucketKey,
        next: BucketKey,
    },
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Relay {
    former: String,
    next: Login,
    #[serde_as(serialize_as = "Exposed")]
    standby: SecretString,
}

pub(super) async fn discover(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    state: &Snapshot,
    requested: &BTreeSet<Address>,
) -> Result<(Vec<Administrator>, BTreeMap<Address, String>), DeploymentError> {
    let instances = state
        .services
        .instances
        .iter()
        .filter_map(|(name, held)| {
            let engine = held.ownership.as_ref()?.engine;
            let address = held.address(name).child(Segment::Runtime);
            let addressed = requested.is_empty() || requested.iter().any(|wanted| wanted.contains(&address));
            (addressed && !held.secrets.is_empty() && matches!(engine, ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs))
                .then_some((InstanceRecord { name, instance: held }, address, engine))
        })
        .collect::<Vec<_>>();
    let unlocated = instances.iter().filter(|(held, ..)| state.home(held.name).is_none() && !held.instance.ports.is_empty()).map(|(held, ..)| held.name.clone()).collect::<BTreeSet<_>>();
    let running = OptionFuture::from((!unlocated.is_empty()).then(|| locations(run, operator, named, state, &unlocated))).await.transpose()?.unwrap_or_default();
    let connections = operator.connections(named);
    let preparing = stream::iter(instances).map(async |(held, address, engine)| {
        let home = state.home(held.name).or_else(|| running.get(held.name));
        let machine = match (engine, home) {
            (_, Some(home)) => home,
            (ServiceEngine::Valkey | ServiceEngine::Redis, None) if !held.instance.keeps_data() && state.is_stopped() => {
                return Ok(Ok(Administrator { instance: held.name.clone(), machine: None, address, engine, replacement: replacement(held, engine)? }));
            }
            (ServiceEngine::Postgres, None) if crate::hosted::configuration(state, &address)?.is_some_and(|configuration| configuration.is_generated()) => {
                let server = state.held(&address)?.ok_or_else(|| refused(&address, "its managed PostgreSQL server is absent"))?;
                let replacement = Replacement::Hosted { server, next: draw(Generated::Password, &mut UnwrapErr(SysRng)) };
                return Ok(Ok(Administrator { instance: held.name.clone(), machine: None, address, engine, replacement }));
            }
            (_, None) => return Ok(Err((address, "the administrator has no recorded machine or running server".to_owned()))),
        };
        if matches!(engine, ServiceEngine::Seaweedfs | ServiceEngine::Rustfs) {
            let configured = named.machines.iter().find(|configured| configured.id.name() == machine).ok_or_else(|| refused(&address, "has no machine in the recorded declaration"))?;
            let docker = connections.docker(configured, state).await?;
            let live = docker.container(&operator.project.container_name(held.name)).await?;
            if live.as_ref().is_some_and(|container| is_running(container) && !object_storage::has_administrator_file(container)) {
                return Ok(Err((address, format!("{engine} still uses its startup login. Apply the service before rotating administrator credentials"))));
            }
        }
        Ok::<_, DeploymentError>(Ok(Administrator { instance: held.name.clone(), machine: Some(machine.clone()), address, engine, replacement: replacement(held, engine)? }))
    });
    let prepared = preparing.buffered(run.parallel.get()).try_collect::<Vec<_>>().await?;
    Ok(prepared.into_iter().partition_result())
}

fn replacement(stored: InstanceRecord<'_>, engine: ServiceEngine) -> Result<Replacement, DeploymentError> {
    let random = &mut UnwrapErr(SysRng);
    let login = |bootstrap| stored.administrator(bootstrap).map(|(user, password)| Login { user: user.to_owned(), object: String::new(), password: password.clone() });
    Ok(match engine {
        ServiceEngine::Postgres => {
            let relays = postgres::recorded_roles(&[], stored.instance)
                .into_iter()
                .filter_map(|(database, roles)| {
                    let principal = roles.additional.into_iter().next()?;
                    let (former, _) = stored.instance.login(&principal)?;
                    let relay = Relay { former: former.to_owned(), next: Login::generate(&database), standby: draw(Generated::Password, random) };
                    Some((principal, relay))
                })
                .collect();
            Replacement::Postgres { former: login(ADMINISTRATOR)?, next: Login::generate(ADMINISTRATOR), relays }
        }
        ServiceEngine::Valkey | ServiceEngine::Redis => {
            let bootstrap = zirbana_valkey::ADMINISTRATOR;
            Replacement::Valkey { former: login(bootstrap)?, next: Login::generate(bootstrap) }
        }
        ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => Replacement::Bucket {
            former: BucketKey { id: stored.secret(Generated::AccessKeyId)?.clone(), secret: stored.secret(Generated::SecretAccessKey)?.clone() },
            next: BucketKey::generate(random),
        },
        engine => return Err(refused(&stored.instance.address(stored.name), format!("{engine} has no online administrator transition"))),
    })
}

impl Administrator {
    pub(super) fn activate(&self, held: &mut Instance) {
        match &self.replacement {
            Replacement::Hosted { .. } => (),
            Replacement::Postgres { former, next, .. } | Replacement::Valkey { former, next } => {
                held.credentials.administrator = Some(next.user.clone());
                held.secrets.insert(Generated::Password, next.password.clone());
                held.credentials.former_administrator = Some(Authority::Login(former.clone()));
            }
            Replacement::Bucket { former, next } => {
                held.secrets.extend([(Generated::AccessKeyId, next.id.clone()), (Generated::SecretAccessKey, next.secret.clone())]);
                held.credentials.former_administrator = Some(Authority::Bucket(former.clone()));
            }
        }
        if let Replacement::Postgres { relays, .. } = &self.replacement {
            held.credentials.logins.extend(relays.iter().map(|(role, relay)| (role.clone(), relay.next.clone())));
        }
    }

    pub(super) fn withdrawing(&self, held: &mut Instance) {
        held.credentials.former_administrator = None;
        if let Replacement::Postgres { relays, .. } = &self.replacement {
            held.shares.extend(relays.iter().map(|(role, relay)| (role.clone(), crate::record::ShareCredentials::Login { password: relay.standby.clone() })));
        }
    }

    pub(super) async fn change_hosted(&self, run: &Run, operator: &Operator<'_>, claim: &Claim) -> Result<(), DeploymentError> {
        let Replacement::Hosted { server, next } = &self.replacement else { return Ok(()) };
        let state = claim.state();
        let address = &self.address;
        (state.held(address)?.as_ref() == Some(server)).ok_or_else(|| refused(address, "its recorded PostgreSQL server changed during rotation"))?;
        if state.services.stored(&self.instance)?.secret(Generated::Password)?.expose_secret() == next.expose_secret() {
            return Ok(());
        }
        let accounts = operator.supplier_accounts().await?;
        let opened = crate::hosted::Opened::of(accounts, &state, address, Some(server.clone())).await?.ok_or_else(|| refused(address, "the recorded PostgreSQL server is absent"))?;
        claim.admit().await?;
        opened
            .administer(address, &state, run.parallel, async |postgres, access| {
                access.login.is_none().then_some(()).ok_or_else(|| refused(address, "the provider supplies its administrator login"))?;
                Ok(postgres.change_password(next).await?)
            })
            .await?;
        claim
            .update(|draft| {
                let held = draft.services.instances.get_mut(&self.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&self.instance))?;
                held.secrets.insert(Generated::Password, next.clone());
                Ok::<_, DeploymentError>(())
            })
            .await
    }

    pub(super) async fn change(&self, run: &Run, operator: &Operator<'_>, claim: &Claim, docker: &Docker, retiring: bool) -> Result<(), DeploymentError> {
        claim.admit().await?;
        let state = claim.state();
        let stored = state.services.stored(&self.instance)?;
        let target = ServiceTarget { docker, project: &operator.project, stored, bound: run.parallel };
        (stored.ownership()?.engine == self.engine).ok_or_else(|| refused(&self.address, "its recorded server engine changed during rotation"))?;
        Box::pin(target.rotating(&state, true, async |server| Box::pin(self.change_reached(server, retiring)).await)).await
    }

    async fn change_reached(&self, target: ServiceTarget<'_>, retiring: bool) -> Result<(), DeploymentError> {
        match (&self.replacement, retiring) {
            (Replacement::Hosted { .. }, _) => Err(refused(&self.address, "its administrator belongs to a hosted server")),
            (Replacement::Postgres { next, relays, .. }, false) => {
                let postgres = target.postgres()?;
                postgres.issue_administrator((&next.user, &next.password)).await?;
                for (role, relay) in relays {
                    postgres.issue_login(&relay.next.object, role, &relay.next.user, &relay.next.password).await?;
                }
                Ok(())
            }
            (Replacement::Postgres { former, relays, .. }, true) => {
                let postgres = target.postgres()?;
                for (role, relay) in relays {
                    postgres.retire_login_pair(role, &relay.former, Some(&relay.standby)).await?;
                }
                Ok(postgres.retire_administrator(&former.user).await?)
            }
            (Replacement::Valkey { next, former }, retiring) => {
                if !retiring {
                    valkey::connected(target, async |server| Ok(server.issue_administrator(&next.user, &next.password).await?)).await?;
                    valkey::login(target, &next.user, &next.password).await?;
                }
                let previous = (!retiring).then_some((former.user.as_str(), &former.password));
                for file in administration((&next.user, &next.password), previous) {
                    target.docker.replace_file(&target.project.namespace, &target.container(), file).await?;
                }
                if retiring {
                    valkey::connected(target, async |server| Ok(server.retire_administrator(&former.user).await?)).await?;
                }
                Ok(())
            }
            (Replacement::Bucket { former, next }, retiring) => object_storage::rotate_administrator(target, former.access(), next.access(), retiring).await,
        }
    }
}

pub(super) async fn move_consumers(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, jobs: &[Administrator], hosted: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let mut hosts = jobs.iter().filter_map(|job| Some((job.machine.as_ref()?, job))).into_group_map();
    if !hosted.is_empty() && collection::configured(named).is_some() {
        for instance in hosted {
            let address = state.services.address(instance).child(Segment::Runtime);
            if let Some(host) = crate::hosted::configuration(&state, &address)?.and_then(|configured| configured.collector(named)) {
                hosts.entry(host.name()).or_default();
            }
        }
    }
    let checksums = &OnceCell::new();
    let moving = stream::iter(hosts).map(async |(name, affected)| {
        let address = Address::from(Segment::Machine(name.clone()));
        let configured = named.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(&address, "has no machine in the recorded declaration"))?;
        let connections = operator.connections(named);
        let connection = connections.client(configured, &state).await?;
        let machine = Machine::from(connection.clone());
        let folder = destination(&machine, name).await?;
        let manager = manager(machine, &folder.home);
        let docker = claim.fenced(Docker::connect(zirbana_docker::Host::from(&connection))?);
        let prefix = service_prefix(&operator.project);
        let duty = |suffix| ServiceId::new(format!("{prefix}{suffix}"), Scope::System);
        claim.admit().await?;
        let changed_instances = affected.iter().map(|job| &job.instance).chain(hosted.iter().copied()).collect::<BTreeSet<_>>();
        let [backup, relay, collector] = [BACKUP, OUTBOX_RELAY, COLLECTOR].map(duty);
        let installed = manager.installed(&prefix, Scope::System).await?;
        let has_workers = installed.iter().any(|held| [&backup, &relay, &collector].contains(&&held.service));
        let engine = OptionFuture::from(has_workers.then_some(async {
            let version = install_remote(&connection, name, &folder, &operator.host.engine, checksums, &BTreeSet::from([Scope::System])).await?;
            Ok::<_, DeploymentError>(EngineHome::System.path(Location::Engine { version: &version }))
        }))
        .await
        .transpose()?;
        let update = |encoded: &str| {
            let mut current: Duty = zirbana::decoding::read(encoded.as_bytes())?;
            current.replace_service_credentials(&changed_instances, &state.services).then(|| serde_json::to_string(&current).map_err(DeploymentError::from)).transpose()
        };
        let saved = manager.update_systemd_environment::<DeploymentError>(&backup, engine.as_deref(), VARIABLE, update).await?;
        if affected.iter().any(|job| matches!(&job.replacement, Replacement::Postgres { relays, .. } if !relays.is_empty()))
            && manager.update_systemd_environment::<DeploymentError>(&relay, engine.as_deref(), VARIABLE, update).await?
        {
            manager.control(&relay, Control::Restart).await?;
        }
        if let Some(revision) = collection::replace_credentials(&manager.machine, &operator.project, &changed_instances, &state.services).await? {
            let replaced = manager
                .update_systemd_environment::<DeploymentError>(&collector, engine.as_deref(), VARIABLE, |encoded| {
                    Ok(match zirbana::decoding::read(encoded.as_bytes())? {
                        Duty::Collect { path, .. } => Some(serde_json::to_string(&Duty::Collect { path, revision })?),
                        _ => None,
                    })
                })
                .await?;
            if replaced {
                manager.control(&collector, Control::Restart).await?;
            }
        }
        for job in &affected {
            if let Some((_, retained)) = state.service_volume(&job.instance) {
                access::keep(&docker, &operator.project, &state, &job.instance, &retained.volume).await?;
            }
        }
        if saved {
            run.bounded(async || {
                let status = async || manager.status(backup.scope, &backup.name).await?.ok_or_else(|| refused(&address, format!("its service manager is offline while waiting for `{}`", backup.name)));
                while matches!(status().await?.process, ProcessState::Running { .. }) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Ok::<_, DeploymentError>(())
            })
            .await?;
        }
        Ok::<_, DeploymentError>(())
    });
    DeploymentError::all(moving.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
}
