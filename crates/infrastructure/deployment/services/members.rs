use core::fmt::Display;
use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::daemon::MEMBER;
use zirbana::environment::Environment;
use zirbana::hosting::{Failover, Standbys};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::inventory::{Availability, Evidence, FailureDomain};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::PostgresError;
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{ReplicatedServer, Turn};
use zirbana_postgres::pgbackrest::Stanza;
use zirbana_postgres::replication::{self, MemberName, Membership, Nonvoter, Policy, StandbyLogin};
use zirbana_reachability::paths::Namespace;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Control, Service, ServiceId};
use zirbana_state::records::Fingerprint;

use crate::accounts::compute::provider;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{end_unit, keep_unit, lasting, manager, service_prefix, settings_path};
use crate::network::connectivity::Connectivity;
use crate::plan::notes::{DatabaseMember, DatabaseRole, Note};
use crate::state::Snapshot;
use crate::state::record::Login;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEMBERS]

#[derive(Clone, Copy)]
pub(crate) struct Members<'run> {
    instance: &'run Instance<Hosting>,
    connectivity: &'run Connectivity<'run>,
}

impl<'run> Members<'run> {
    pub(crate) const fn new(instance: &'run Instance<Hosting>, connectivity: &'run Connectivity<'run>) -> Self { Self { instance, connectivity } }

    const fn state(&self) -> &'run Snapshot { self.connectivity.state }

    fn slot(&self, on: &Name) -> Option<&'run str> { self.state().services.member(self.instance.name(), Some(on)).ok()?.member.slot.as_deref() }

    pub(crate) fn has_data(&self, on: &Name) -> bool { self.slot(on).is_some() }

    pub(crate) fn name(&self, on: &Name) -> Result<MemberName, DeploymentError> {
        let taken = self.state().services.members(self.instance.name()).filter_map(|server| server.member.slot.as_deref()).collect::<BTreeSet<_>>();
        let name = self.slot(on).map_or_else(|| MemberName::unused(on.as_ref(), |name| taken.contains(name.to_string().as_str())), str::parse);
        name.map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))
    }

    // --- [POLICIES]

    pub(crate) fn policy(&self, writer: &Id<{ Kind::Machine }>) -> Result<Policy, DeploymentError> {
        let voters = self.voters(writer).into_iter().map(|on| self.name(on.name())).collect::<Result<BTreeSet<_>, _>>()?;
        Policy::new(voters, self.synchronous()).map_err(|error| refused(&self.instance.address(), format!("cannot write on {writer}: {error}")))
    }

    pub(crate) fn policy_with_data(&self, writer: &Id<{ Kind::Machine }>) -> Result<Policy, DeploymentError> {
        let voters = self.voters(writer).into_iter().filter(|on| self.has_data(on.name())).map(|on| self.name(on.name())).collect::<Result<BTreeSet<_>, _>>()?;
        Policy::new(voters, self.synchronous()).or_else(|_| Policy::new(BTreeSet::new(), 0)).map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))
    }

    pub(crate) fn votes(&self, on: &Id<{ Kind::Machine }>, writer: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let (name, policy) = (self.name(on.name())?, self.policy(writer)?);
        let recorded = self.state().replication(self.instance.name()).and_then(|replication| replication.quorum.as_ref());
        Ok(Nonvoter::new(&name, recorded).is_err() || self.has_data(on.name()) && policy.synchronous() > 0 && policy.voters().contains(&name))
    }

    fn synchronous(&self) -> usize { declared(self.connectivity.environment, self.instance).map_or(0, |standbys| standbys.synchronous.into()) }

    fn voters(&self, writer: &Id<{ Kind::Machine }>) -> Vec<&'run Id<{ Kind::Machine }>> {
        let machines = self.connectivity.environment.machines.iter();
        let domains = machines.filter_map(|machine| Some((machine.id.name(), self.state().failure_domain(machine)?))).collect::<BTreeMap<_, _>>();
        self.instance.hosting.outside(writer.name(), |on| domains.get(on)).collect()
    }

    // --- [MEMBERSHIPS]

    pub(crate) fn lacks_certificate(&self, on: &Id<{ Kind::Machine }>) -> bool {
        let has_loaded = self.state().services.member(self.instance.name(), Some(on.name())).is_ok_and(|server| server.member.has_certificate);
        !has_loaded && self.connectivity.certificate(self.instance, on).is_some()
    }

    pub(crate) fn membership(&self, on: &Id<{ Kind::Machine }>, policy: Policy, stanza: Option<Stanza>) -> Result<Membership, DeploymentError> {
        let others = self.instance.hosting.machines().filter(|other| *other != on && self.has_data(other.name()));
        let between = |other| self.connectivity.member_endpoints(self.instance, (on, Namespace::Container), other);
        let reached = others.map(|other| Ok((self.name(other.name())?, between(other)?))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let (names, offered): (Vec<_>, Vec<_>) = reached.into_iter().unzip();
        let reached = DatabaseEndpoint::alike(offered).ok_or_else(|| {
            let lacking = self.instance.hosting.machines().filter(|other| self.lacks_certificate(other)).format(", ");
            let reason = format!("{on} needs TLS to reach every other server of {}, and none is loaded yet on {lacking}. Apply again once it is", self.instance.address());
            DeploymentError::reported(FailureClass::Unavailable, reason)
        })?;
        let tls = reached.first().map_or(Tls::Disabled, |endpoint| endpoint.tls.clone());
        let others = iter::zip(names, reached).map(|(name, DatabaseEndpoint { host, port, .. })| (name, replication::Address { host, port, .. }));
        let stored = self.state().services.stored(self.instance.name())?;
        let Login { user, password, .. } = stored.instance.credentials.replication.as_ref().ok_or_else(|| stored.missing("login of its standbys".to_owned()))?;
        let login = StandbyLogin { user: user.clone(), password: password.clone() };
        Ok(Membership { name: self.name(on.name())?, others: others.collect(), login, tls, policy, stanza, .. })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Seat {
    pub(crate) membership: Membership,
    pub(crate) limits: Limits,
}

#[derive(Debug, Clone)]
pub(crate) enum Limits {
    Least(BTreeMap<String, u64>),
    Default(BTreeMap<String, u64>),
}

impl Limits {
    pub(crate) fn settings(&self, declared: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let (Self::Least(limits) | Self::Default(limits)) = self;
        let stated = limits.iter().filter_map(|(limit, &value)| {
            let declared = declared.iter().find(|(name, _)| name.eq_ignore_ascii_case(limit)).map(|(_, declared)| declared.parse::<u64>());
            let settled = match (self, declared) {
                (_, None) => value,
                (Self::Default(_), Some(_)) => return None,
                (Self::Least(_), Some(declared)) => declared.map_or(value, |declared| declared.max(value)),
            };
            Some((limit.clone(), settled.to_string()))
        });
        declared.clone().into_iter().chain(stated).collect()
    }
}

// --- [DUTY]

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Attendance {
    pub(crate) server: ReplicatedServer,
    pub(crate) is_replaceable: bool,
}

impl Attendance {
    pub(crate) async fn read(machine: &Machine, project: &Project, instance: &Name) -> Result<Option<Self>, DeploymentError> {
        let (_, settings) = place(project, instance);
        let installed = machine.root().read(&settings).await?;
        Ok(installed.map(|installed| zirbana::decoding::read(&installed)).transpose()?)
    }

    pub(crate) async fn pause(&self, machine: Machine) -> Result<(), DeploymentError> {
        let (home, (id, _)) = (machine.home().await?, place(&self.server.project, &self.server.name));
        Ok(manager(machine, &home).stop(&id).await.map(drop)?)
    }

    pub(crate) async fn resume(&self, machine: Machine) -> Result<(), DeploymentError> {
        let (home, (id, _)) = (machine.home().await?, place(&self.server.project, &self.server.name));
        let manager = manager(machine, &home);
        manager.control(&id, Control::Enable).await?;
        Ok(manager.control(&id, Control::Start).await?)
    }

    pub(crate) fn service(&self, version: &str) -> Result<Service, DeploymentError> {
        Ok(lasting(self.unit(place(&self.server.project, &self.server.name), &EngineHome::System.path(Location::Engine { version }))?))
    }

    pub(crate) async fn install(&self, machine: Machine, home: &Path, version: &str) -> Result<Fingerprint, DeploymentError> {
        keep_unit(self.service(version)?, machine, home).await?;
        Ok(Fingerprint::of(self)?)
    }

    async fn copy(&self, docker: &Docker) -> Result<(), DeploymentError> {
        const SETTLING: Duration = Duration::from_mins(10);
        let nonvoter = Nonvoter::new(&self.server.membership.name, None).map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?;
        let copying = self.server.join(docker, nonvoter, SETTLING, async |_, _| Err::<(), _>(DeploymentError::reported(FailureClass::Refused, "it has commits that no other member has")));
        copying.await.map(drop)
    }
}

impl Duty for Attendance {
    const NAME: &'static str = MEMBER;

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        const INTERVAL: Duration = Duration::from_secs(5);
        let (docker, settings) = (&Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref()))?, Fingerprint::of(&self)?);
        let mut last = None;
        let mut note = async |turn: Result<Turn, String>| {
            let attended = Attended { settings, turn };
            if last.as_ref() != Some(&attended) {
                let placed = attended.record(&self.server.project, &self.server.name).await;
                placed.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not note how the member is"));
                last = Some(attended);
            }
        };
        let attending = async || -> Result<(), DeploymentError> {
            let report = async |turn: Result<Turn, PostgresError>| {
                let lacks_data = turn.as_ref().is_ok_and(Turn::lacks_data);
                note(turn.map_err(|error| Report::new(error).to_string())).await;
                if lacks_data
                    && self.is_replaceable
                    && let Err(error) = self.copy(docker).await
                {
                    note(Err(Report::new(error).to_string())).await;
                }
            };
            self.server.attend(docker, INTERVAL, report).await
        };
        run.serve(attending).await
    }
}

// --- [REPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Attended {
    pub(crate) settings: Fingerprint,
    pub(crate) turn: Result<Turn, String>,
}

impl Attended {
    pub(crate) async fn read(machine: &Machine, project: &Project, instance: &Name) -> Result<Option<Self>, DeploymentError> {
        let noted = machine.root().read(&path(project, instance)).await?;
        Ok(noted.map(|noted| zirbana::decoding::read(&noted)).transpose()?)
    }

    async fn record(&self, project: &Project, instance: &str) -> Result<(), DeploymentError> {
        let content = Content::file(serde_json::to_vec(self)?, 0o600);
        Machine::LOCAL.root().place([(path(project, instance), content)]).await?;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [UNITS]

pub(crate) fn machine_of(docker: &Docker) -> Machine { if let Host::Ssh(client) = docker.host() { client.clone().into() } else { Machine::LOCAL } }

pub(crate) fn unit(instance: impl Display) -> String { format!("{instance}.{MEMBER}") }

fn place(project: &Project, instance: impl Display) -> (ServiceId, PathBuf) {
    let unit = unit(instance);
    (ServiceId::new(format!("{}{unit}", service_prefix(project)), Scope::System), settings_path(project, &unit))
}

fn path(project: &Project, instance: impl Display) -> PathBuf { settings_path(project, &format!("{}.turn", unit(instance))) }

pub(crate) async fn dismiss(machine: Machine, project: &Project, instance: &Name) -> Result<(), DeploymentError> { end_unit(&place(project, instance).0, machine).await }

// --- [PLACEMENT]

pub(crate) fn declared(environment: &Environment, instance: &Instance<Hosting>) -> Option<Standbys> {
    environment.instances.iter().find(|declared| Some(&declared.id) == instance.declared.as_ref())?.standbys
}

pub(crate) fn described(environment: &Environment, placement: &Placement, state: Option<&Snapshot>, domains: &BTreeMap<Name, FailureDomain>) -> Vec<Note> {
    let instances = placement.resources.instances.iter().filter(|instance| instance.hosting.machines().next().is_some());
    let replicated = instances.filter_map(|instance| Some((instance, declared(environment, instance)?)));
    let notes = replicated.flat_map(|(instance, standbys)| {
        let writer = state.and_then(|state| state.writer_of(instance)).or_else(|| instance.hosting.machines().next());
        let follows = |on: &Name| state.is_some_and(|state| state.services.member(instance.name(), Some(on)).is_ok_and(|server| server.member.slot.is_some()));
        let members = instance.hosting.machines().map(|on| DatabaseMember {
            machine: on.into(),
            role: match (writer == Some(on), follows(on.name())) {
                (true, _) => DatabaseRole::Writer,
                (false, true) => DatabaseRole::Standby,
                (false, false) => DatabaseRole::Joining,
            },
            failure_domain: domains.get(on.name()).map(ToString::to_string),
        });
        let unsupplied = environment.machines.iter().filter(|machine| instance.hosting.runs_on(machine.id.name()) && provider(&machine.capacity).is_none());
        let unsupplied = unsupplied.filter(|_| standbys.failover() != Failover::Manual).map(|machine| Address::from(&machine.id)).collect::<BTreeSet<_>>();
        let placed = Note::DatabaseMembers { server: instance.address(), members: members.sorted_by_key(|member| member.role).collect(), synchronous: standbys.synchronous };
        iter::once(placed).chain((!unsupplied.is_empty()).then(|| Note::AttendedFailover { server: instance.address(), machines: unsupplied }))
    });
    notes.collect()
}

pub(crate) fn retained(environment: &Environment, state: &Snapshot, stored: BTreeMap<Address, BTreeSet<Name>>) -> BTreeMap<Address, BTreeSet<Name>> {
    let kept = |(server, machines): (Address, BTreeSet<Name>)| {
        let declared = environment.instances.iter().find(|declared| Address::from(&declared.id) == server);
        let servers = declared.map_or(machines.len(), |declared| declared.standbys.map_or(1, |standbys| standbys.servers().get()));
        let Some((instance, _)) = state.services.server(&server).filter(|_| servers < machines.len()) else { return (server, machines) };
        let writer = state.writer(instance).ok().and_then(|server| server.machine).map(Id::name);
        let follows = |on: &Name| state.services.member(instance, Some(on)).is_ok_and(|server| server.member.slot.is_some());
        let first = machines.into_iter().sorted_by_key(|on| (writer != Some(on), !follows(on), state.is_down(on))).take(servers);
        (server, first.collect())
    };
    stored.into_iter().map(kept).collect()
}

pub(crate) fn away(environment: &Environment, Evidence { machines, retained, .. }: &Evidence) -> BTreeMap<Address, Vec<Id<{ Kind::Machine }>>> {
    let is_lost = |on: &Name| machines.get(on).is_some_and(|limits| limits.availability == Availability::Lost);
    let lost = environment.machines.iter().map(|machine| &machine.id).filter(|on| is_lost(on.name())).collect::<Vec<_>>();
    let replicated = environment.instances.iter().filter(|instance| instance.standbys.is_some()).map(|instance| Address::from(&instance.id));
    let away = replicated.filter_map(|server| {
        let stored = retained.get(&server)?;
        let members = lost.iter().filter(|on| stored.contains(on.name())).map(|&on| on.clone()).collect();
        Some((server, members))
    });
    away.collect()
}

pub(crate) fn shortfall(environment: &Environment, instance: &Instance<Hosting>, domains: &BTreeMap<Name, FailureDomain>) -> Option<DeploymentError> {
    let synchronous = usize::from(declared(environment, instance)?.synchronous);
    let short = instance.hosting.exposed(synchronous, |on| domains.get(on));
    let places = instance.hosting.machines().map(|on| match domains.get(on.name()) {
        Some(domain) => format!("{on} in {domain}"),
        None => format!("{on} where nobody states"),
    });
    (!short.is_empty()).then(|| {
        let reason = format!(
            "`synchronous` takes {synchronous} standbys outside the failure domain of the writer, and there are fewer once {} writes. Its servers stand: {}. State the `site` of each machine, or \
                place the instance on machines in more of them",
            short.iter().format(" or "),
            places.format(", ")
        );
        refused(&instance.address(), reason)
    })
}
