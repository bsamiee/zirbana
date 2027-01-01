use core::fmt::Display;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use itertools::Itertools;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana::daemon::MEMBER;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::hosting::{Failover, Standbys};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project, ProjectClient};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{Container, ReplicatedServer, Turn};
use zirbana_postgres::pgbackrest::Stanza;
use zirbana_postgres::replication::{self, MemberName, Membership, Policy};
use zirbana_reachability::paths::{Namespace, Transport};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Control, Service, ServiceManager};
use zirbana_state::records::Fingerprint;

use crate::accounts::compute::provider;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::machines::daemons::{UnitName, services_on, settings_path};
use crate::network::connectivity::Connectivity;
use crate::notes::{DatabaseMember, DatabaseRole, Note};
use crate::state::Snapshot;
use crate::state::logins::PasswordLogin;
use crate::state::volumes::VolumeEntry;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Members<'run> {
    pub(super) instance: &'run Instance<Hosting>,
    pub(super) connectivity: &'run Connectivity<'run>,
}

impl<'run> Members<'run> {
    pub(crate) const fn new(instance: &'run Instance<Hosting>, connectivity: &'run Connectivity<'run>) -> Self { Self { instance, connectivity } }

    pub(crate) fn has_data(&self, on: &Name) -> bool { self.state().services.has_data(self.instance.name(), on) }

    pub(crate) fn name(&self, on: &Name) -> Result<MemberName, DeploymentError> {
        let taken = self.state().services.members(self.instance.name()).filter_map(|server| server.member.slot.as_deref()).collect::<BTreeSet<_>>();
        let own = self.state().services.member(self.instance.name(), Some(on)).ok().and_then(|server| server.member.slot.as_deref());
        let name = own.map_or_else(|| MemberName::unused(on.as_ref(), |name| taken.contains(name.to_string().as_str())), str::parse);
        name.map_err(|error| DeploymentError::reported(FailureClass::Defect, error))
    }

    const fn state(&self) -> &'run Snapshot { self.connectivity.state }

    // --- [POLICIES]

    pub(crate) fn policy(&self, writer: &Id<{ Kind::Machine }>) -> Result<Policy, DeploymentError> {
        Policy::new(self.voters(writer, |_| true)?, self.synchronous()).map_err(|error| refused(&self.instance.address(), format!("cannot write on {writer}: {error}")))
    }

    pub(crate) fn policy_with_data(&self, writer: &Id<{ Kind::Machine }>) -> Result<Policy, DeploymentError> {
        Ok(Policy::new(self.voters(writer, |on| self.has_data(on))?, self.synchronous()).unwrap_or_default())
    }

    pub(crate) fn votes(&self, on: &Id<{ Kind::Machine }>, writer: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let (name, next) = (self.name(on.name())?, self.policy(writer)?);
        let recorded = self.state().quorum(self.instance.name());
        Ok(recorded.is_some_and(|quorum| quorum.policy.relies_on(&name)) || self.has_data(on.name()) && next.relies_on(&name))
    }

    fn synchronous(&self) -> usize { declared(self.connectivity.environment, self.instance).map_or(0, |standbys| standbys.synchronous.into()) }

    fn voters(&self, writer: &Id<{ Kind::Machine }>, includes: impl Fn(&Name) -> bool) -> Result<BTreeSet<MemberName>, DeploymentError> {
        let machines = self.connectivity.environment.machines.iter();
        let domains = machines.filter_map(|machine| Some((machine.id.name(), self.state().failure_domain(machine)?))).collect::<BTreeMap<_, _>>();
        let voters = self.instance.hosting.outside(writer.name(), |on| domains.get(on)).map(Id::name);
        voters.filter(|on| includes(on)).map(|on| self.name(on)).collect()
    }

    // --- [MEMBERSHIPS]

    pub(crate) fn lacks_certificate(&self, on: &Id<{ Kind::Machine }>) -> bool { !self.connectivity.has_loaded(self.instance, on) && self.connectivity.certificate(self.instance, on).is_some() }

    pub(crate) fn endpoints(
        &self,
        on: &Id<{ Kind::Machine }>,
        namespace: Namespace,
        except: Option<&Id<{ Kind::Machine }>>,
    ) -> Result<Vec<(&'run Id<{ Kind::Machine }>, DatabaseEndpoint)>, DeploymentError> {
        let from = self.connectivity.caller(on.into(), namespace);
        let writer = self.state().writer_of(self.instance);
        let dialed = self.instance.hosting.machines().filter(|member| except != Some(*member) && (self.has_data(member.name()) || writer == Some(*member))).collect::<Vec<_>>();
        let offered = dialed.iter().map(|member| self.connectivity.member_endpoints(self.instance, &from, member)).collect::<Result<Vec<_>, _>>()?;
        let endpoints = DatabaseEndpoint::alike(offered).ok_or_else(|| {
            let lacking = self.instance.hosting.machines().filter(|member| self.lacks_certificate(member)).format(", ");
            let reason = format!("{on} needs TLS to reach every server of {}, and none is loaded yet on {lacking}. Apply again once it is", self.instance.address());
            DeploymentError::reported(FailureClass::Unavailable, reason)
        })?;
        Ok(iter::zip(dialed, endpoints).collect())
    }

    pub(crate) fn membership(&self, on: &Id<{ Kind::Machine }>, policy: Policy, stanza: Option<Stanza>) -> Result<Membership, DeploymentError> {
        let others = self.endpoints(on, Namespace::Container, Some(on))?;
        let tls = others.first().map_or(Transport::Plain, |(_, endpoint)| endpoint.tls.clone());
        let others = others.into_iter().map(|(other, DatabaseEndpoint { host, port, .. })| Ok((self.name(other.name())?, replication::Address { host, port, .. })));
        let stored = self.state().services.stored(self.instance.name())?;
        let PasswordLogin { user, password } = &stored.member_logins()?.replication;
        let (user, password) = (user.clone(), SecretString::clone(password));
        Ok(Membership { name: self.name(on.name())?, others: others.collect::<Result<_, DeploymentError>>()?, user, password, tls, policy, stanza, .. })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Attendance {
    pub(crate) project: Project,
    pub(crate) instance: Name,
    pub(crate) data_directory: String,
    pub(crate) membership: Membership,
}

impl Attendance {
    pub(crate) async fn read(machine: &Machine, project: &Project, instance: &Name) -> Result<Option<Self>, DeploymentError> { UnitName::Member(instance.to_string()).settings(machine, project).await }

    pub(crate) fn server<'run>(&'run self, docker: &'run ProjectClient) -> ReplicatedServer<'run> {
        Container { docker, name: self.instance.as_ref(), data_directory: &self.data_directory }.member(&self.membership)
    }

    pub(crate) fn service(&self, version: &str) -> Result<Service, DeploymentError> { self.unit_name().continuous(self, &self.project, version) }

    pub(crate) async fn install(&self, services: &ServiceManager, version: &str) -> Result<Fingerprint, DeploymentError> {
        services.install(&self.service(version)?).await?;
        Ok(Fingerprint::of(self)?)
    }

    pub(crate) async fn pause(&self, machine: Machine) -> Result<(), DeploymentError> {
        services_on(machine.clone()).await?.stop(&self.unit_name().id(&self.project, Scope::System)).await?;
        Ok(machine.root().place([(path(&self.project, &self.instance), Content::Absent)]).await.map(drop)?)
    }

    pub(crate) async fn resume(&self, machine: Machine) -> Result<(), DeploymentError> {
        let (manager, id) = (services_on(machine).await?, self.unit_name().id(&self.project, Scope::System));
        manager.control(&id, Control::Enable).await?;
        Ok(manager.control(&id, Control::Start).await?)
    }

    fn unit_name(&self) -> UnitName { UnitName::Member(self.instance.to_string()) }
}

impl Duty for Attendance {
    const NAME: &'static str = MEMBER;

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        const INTERVAL: Duration = Duration::from_secs(5);
        let (docker, settings) = (&Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref()))?.project(&self.project, NonZero::<usize>::MIN), Fingerprint::of(&self)?);
        let attending = async || -> Result<(), DeploymentError> {
            let mut last = None;
            let report = async |turn: Result<Turn, PostgresError>| {
                let attended = Attended { settings, turn: turn.map_err(|error| Report::new(error).to_string()) };
                if last.as_ref() != Some(&attended) {
                    let placed = attended.record(&self.project, &self.instance).await;
                    placed.unwrap_or_else(|error| tracing::warn!(%error, "could not note how the member is"));
                    last = Some(attended);
                }
            };
            self.server(docker).attend(INTERVAL, report).await
        };
        run.serve(attending).await
    }
}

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

    async fn record(&self, project: &Project, instance: &Name) -> Result<(), DeploymentError> {
        let content = Content::file(serde_json::to_vec(self)?, 0o600);
        Machine::LOCAL.root().place([(path(project, instance), content)]).await?;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn review(environment: &Environment, placement: &Placement, state: Option<&Snapshot>) -> (Vec<Note>, Vec<DeploymentError>) {
    let instances = placement.resources.instances.iter();
    let replicated = instances.filter_map(|instance| Some((instance, instance.hosting.machines().next()?, declared(environment, instance)?)));
    let reviewed = replicated.map(|(instance, first, standbys)| {
        let (server, writer) = (instance.address(), state.and_then(|state| state.writer_of(instance)).unwrap_or(first));
        let members = instance.hosting.machines().map(|on| DatabaseMember {
            machine: on.into(),
            role: match (writer == on, state.is_some_and(|state| state.services.has_data(instance.name(), on.name()))) {
                (true, _) => DatabaseRole::Writer,
                (false, true) => DatabaseRole::Standby,
                (false, false) => DatabaseRole::Joining,
            },
            failure_domain: placement.failure_domain(on.name()).map(ToString::to_string),
        });
        let unsupplied = environment.machines.iter().filter(|machine| instance.hosting.runs_on(machine.id.name()) && provider(&machine.capacity).is_none());
        let unsupplied = unsupplied.filter(|_| standbys.failover() != Failover::Manual).map(|machine| Address::from(&machine.id)).collect::<BTreeSet<_>>();
        let attended = (!unsupplied.is_empty()).then(|| Note::AttendedFailover { server: server.clone(), machines: unsupplied });
        let placed = Note::DatabaseMembers { server, members: members.sorted_by_key(|member| member.role).collect(), synchronous: standbys.synchronous };
        let (synchronous, exposed) = (usize::from(standbys.synchronous), instance.hosting.exposed(standbys.synchronous.into(), |on| placement.failure_domain(on)));
        let places = instance.hosting.machines().map(|on| match placement.failure_domain(on.name()) {
            Some(domain) => format!("{on} in {domain}"),
            None => format!("{on} where nobody states"),
        });
        let reason = (!exposed.is_empty()).then(|| {
            format!(
                "`synchronous` takes {synchronous} standbys outside the failure domain of the writer, and there are fewer once {} writes. Its servers stand: {}. State the `site` of each machine, or \
                        place the instance on machines in more of them",
                exposed.iter().format(" or "),
                places.format(", ")
            )
        });
        (iter::once(placed).chain(attended), reason.map(|reason| refused(&instance.address(), reason)))
    });
    let (notes, exposed): (Vec<_>, Vec<_>) = reviewed.unzip();
    (notes.into_iter().flatten().collect(), exposed.into_iter().flatten().collect())
}

pub(crate) fn stored(environment: &Environment, state: &Snapshot, instance: &Name) -> BTreeSet<Id<{ Kind::Machine }>> {
    let declared = environment.instances.find(&state.services.address(instance));
    let servers = declared.map_or(usize::MAX, |declared| declared.standbys.map_or(1, |standbys| standbys.servers().get()));
    let writer = state.writing_machine(instance).map(Id::name);
    let machines = state.service_volumes(instance).filter_map(VolumeEntry::local_machine).unique();
    let first = machines.sorted_by_key(|&on| (writer != Some(on), !state.services.has_data(instance, on), state.target(on).is_down(), on)).take(servers);
    first.map(|on| on.clone().into()).collect()
}

fn declared(environment: &Environment, instance: &Instance<Hosting>) -> Option<Standbys> { environment.instances.find(instance.declared.as_ref()?)?.standbys }
fn path(project: &Project, instance: impl Display) -> PathBuf { settings_path(project, format_args!("{}.turn", UnitName::Member(instance.to_string()))) }
