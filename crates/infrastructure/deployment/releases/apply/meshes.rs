use core::{net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use ipnet::Ipv4Net;
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_mesh_networks::wireguard::Network;
use zirbana_mesh_networks::{Enrollment, Membership, Mesh, MeshError};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo};
use zirbana_ssh::Client;

use super::Deploying;
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::errors::{refused, unsupported_by};
use crate::machines::connections::Connections;
use crate::machines::{configuration, hosts, servers};
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::hosts::Reported;
use crate::network::meshes::{DeclaredMesh, enrollment, openings, require_told};
use crate::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MembershipStage, MeshConfiguration, MeshHost, MeshOpening, WireguardNetwork};
use crate::state::work::{self, Infrastructure, Resource, Settled};
use crate::state::{Claim, Identities, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    // --- [MEMBERSHIPS]

    pub(super) async fn change_membership(&self, (name, id): (&Name, Uuid), step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state) = (step.change, self.claim.state());
        let Some(request) = MembershipRequest::work(&change.work).filter(|_| change.action.is_change()) else { return Ok(Outputs::default()) };
        let declared = self.inventory.mesh.as_ref().filter(|declared| declared.id == id);
        let machine = self.named.machines.iter().find(|machine| machine.id.name() == name && !state.is_down(name));
        let goes = |mesh: Uuid, member: &Name| !(self.inventory.mesh.as_ref().is_some_and(|declared| declared.id == mesh) && self.named.machines.iter().any(|declared| declared.id.name() == member));
        let running = (&self.connections, self.claim);
        match (change.action, machine) {
            (Action::Remove, declared) => {
                let own = state.membership(name, id).map_or_default(|joined| joined.membership.addresses.iter().copied().collect::<BTreeSet<_>>());
                let (all, here) = (state.mesh_addresses(id), Address::from(Segment::Machine(name.clone())));
                let stays = declared.is_some();
                self.require_unused(&change.address, |host, address| own.contains(address) || stays && *host == here && all.contains(address)).await?;
                let former = state.declared.iter().flat_map(|environment| &environment.machines).find(|machine| machine.id.name() == name && !state.is_down(name));
                let client = match (declared, former) {
                    (Some(machine), _) => Some(self.connections.client(machine, &state).await?),
                    (None, Some(machine)) => self.connections.client(machine, &state).await.ok(),
                    (None, None) => None,
                };
                change_membership(step, running, (name, id, request), (client.as_ref(), None), |member| goes(id, member)).await
            }
            (_, None) => Err(refused(&change.address, "belongs to a machine that is not declared")),
            (_, Some(machine)) => {
                let client = Box::pin(servers::first_login(&self.connections, machine, Identities::of(&state, step))).await?;
                self.connections.enroll(self.claim, machine, &state, &client).await?;
                let is_dialed = |membership: &Membership| client.host().parse::<IpAddr>().is_ok_and(|host| membership.addresses.contains(&host));
                for (former, held, enrollment, membership) in state.displaced(name, (id, request), enrollment(&change.address, &client)) {
                    let is_reached = former == id || !membership.is_some_and(is_dialed);
                    is_reached.ok_or_else(|| {
                        refused(
                            &change.address,
                            format!("cannot leave {} first, as SSH reaches the machine through it alone. Give it an address outside of it, or a `jump` host that has one", held.mesh()),
                        )
                    })?;
                    step.admit().await?;
                    let leaving = async {
                        let turn = self.operator.meshes.lock().await;
                        let state = self.claim.current().await?;
                        self.connections.end_membership(&turn, &state, (name, Some(&client)), (former, held, enrollment, membership), |member| goes(former, member)).await
                    };
                    step.bounded(Box::pin(leaving)).await??;
                }
                let mesh = match (request, declared.map(|declared| &declared.configuration)) {
                    (MembershipRequest::Account(mesh), _) => Some(self.operator.supplier_accounts().await?.mesh(mesh).await?.mesh),
                    (MembershipRequest::Wireguard { .. }, Some(MeshConfiguration::Wireguard(network))) if step.request.withdrawal.is_none() =>
                        Some(network.network((id, network.ranges(id, &state)), &BTreeMap::new(), &state, &BTreeMap::from([(machine.id.clone(), client.clone().into())]))?.into()),
                    (MembershipRequest::Wireguard { .. }, _) => None,
                };
                change_membership(step, running, (name, id, request), (Some(&client), mesh.as_ref()), |member| goes(id, member)).await
            }
        }
    }

    // --- [NETWORKS]

    pub(super) async fn connect_mesh(&self, id: Uuid, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state) = (step.change, self.claim.state());
        let Some(configuration) = MeshConfiguration::work(&change.work).filter(|_| change.action.is_change()) else { return Ok(Outputs::default()) };
        match (configuration, change.action) {
            (MeshConfiguration::Wireguard(_), Action::Remove) => Ok(Outputs::default()),
            (MeshConfiguration::Account(mesh), Action::Remove) => {
                let account = self.operator.supplier_accounts().await?.mesh(mesh).await?;
                step.admit().await?;
                let external = step.bounded(account.admit((id, &state), mesh, &BTreeMap::new())).await??;
                self.notes.lock().insert(id, external.into_iter().collect());
                Ok(Outputs::default())
            }
            (MeshConfiguration::Account(mesh), _) => {
                let account = self.operator.supplier_accounts().await?.mesh(mesh).await?;
                let _turn = self.operator.meshes.lock().await;
                let state = self.claim.state();
                let recorded = state.mesh(id).and_then(|(_, connected)| if let ConnectedMesh::Rules(recorded) = connected { Some(recorded.clone()) } else { None });
                let admitted = widened(recorded.unwrap_or_default(), &openings(&self.connectivity_with(&state, |_| None), (id, mesh)));
                step.admit().await?;
                let external = step.bounded(account.admit((id, &state), mesh, &admitted)).await??;
                self.notes.lock().insert(id, external.into_iter().collect());
                Ok(MeshConfiguration::complete(ConnectedMesh::Rules(admitted), ()))
            }
            (MeshConfiguration::Wireguard(network), _) => {
                let hosts = self.mesh_hosts(id, network, &state).await;
                step.admit().await?;
                step.bounded(self.connect((id, network.ranges(id, &state)), network, &hosts)).await??;
                Ok(MeshConfiguration::complete(ConnectedMesh::Peers(hosts), ()))
            }
        }
    }

    async fn connect(&self, network: (Uuid, NEBTreeSet<Ipv4Net>), declared: &WireguardNetwork, hosts: &BTreeMap<Id<{ Kind::Machine }>, MeshHost>) -> Result<BTreeSet<String>, DeploymentError> {
        const THREE_HANDSHAKES: Duration = Duration::from_secs(15);
        let turn = self.operator.meshes.lock().await;
        let state = self.claim.state();
        let (id, joined) = (network.0, declared.among(|machine| state.is_member(machine.name(), network.0)));
        let machines = self.connections.reach(joined.members.keys(), &state).await;
        let network = joined.network(network, hosts, &state, &machines)?;
        self.open_ports(&network, machines.keys(), &state).await?;
        let untold = require_told(network.connect().await, self.review.machine().map(|cut| cut.machine.name()))?;
        drop(turn);
        let closed = joined.closed_ports((&network, THREE_HANDSHAKES), (&machines, &state.mesh_keys(id)?), self.bound).await;
        self.notes.lock().insert(id, closed);
        Ok(untold)
    }

    async fn open_ports<'member>(&self, network: &Network, members: impl Iterator<Item = &'member Id<{ Kind::Machine }>>, state: &Snapshot) -> Result<(), DeploymentError> {
        let claimed = members.filter(|member| self.claim.writes(&Address::from(*member).child(Segment::Runtime))).filter_map(|member| self.connections.declared(member, state));
        let opening = claimed.map(async |machine| {
            let opened = async {
                let connection = self.connections.client(machine, state).await?;
                configuration::admit(self.claim, &self.operator.project, &(network.admissions(machine.id.name().as_ref()), BTreeSet::new()), (machine, &connection)).await
            };
            opened.await.map_err(|error: DeploymentError| error.at(&machine.id))
        });
        DeploymentError::all(join_all(opening).await.into_iter().filter_map(Result::err))
    }

    async fn mesh_hosts(&self, id: Uuid, network: &WireguardNetwork, state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, MeshHost> {
        let declared = network.members.keys().filter_map(|member| self.hosts.get(member.name()));
        let read = join_all(declared.map(async |host| {
            let observing = async {
                let server = self.connections.server(host.machine, state.into()).await?;
                let facts = match host.facts() {
                    Some(_) => None,
                    None => Some(Box::pin(hosts::observe(&self.connections.client(host.machine, state).await?, None, self.bound)).await?.0),
                };
                Ok::<_, DeploymentError>((facts, server))
            };
            (host, observing.await.inspect_err(|error| tracing::warn!(machine = %host.machine.id, %error, "its addresses were not read, so the mesh goes on with those it had")).ok())
        }));
        let read = read.await;
        let fresh = read.iter().filter_map(|(host, read)| Some((host.machine.id.name(), read.as_ref()?.0.as_ref()?))).collect::<BTreeMap<_, _>>();
        let connectivity = self.connectivity_with(state, |name| fresh.get(name).copied());
        let recorded = state.wireguard(id).map(|(_, hosts)| hosts);
        let hosts = read.iter().filter_map(|(host, read)| {
            let machine = &host.machine.id;
            let current = read.as_ref().and_then(|(_, server)| {
                let public = Reported { facts: fresh.get(machine.name()).copied().or(host.facts()), server: server.as_ref() }.public(host.machine);
                Some(MeshHost::new(connectivity.hosts.host(&machine.into())?, &public.unwrap_or_default()))
            });
            Some((machine.clone(), current.or_else(|| recorded?.get(machine).cloned())?))
        });
        hosts.collect()
    }

    pub(super) async fn leave_ranges(&self, id: Uuid, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let Some((network, hosts)) = state.wireguard(id) else { return Ok(()) };
        let is_current = |address: &IpAddr| if let IpAddr::V4(address) = address { network.range.contains(address) } else { false };
        let addresses = state.present_memberships(id).flat_map(|(_, joined)| joined.membership.addresses.iter().copied());
        let former = addresses.filter(|address| !is_current(address)).collect::<BTreeSet<_>>();
        if former.is_empty() {
            return Ok(());
        }
        self.require_unused(&step.change.address, |_, address| former.contains(address)).await?;
        step.admit().await?;
        let untold = self.connect((id, NEBTreeSet::new(network.range)), network, hosts).await?;
        let told = network.members.keys().map(Id::name).filter(|member| !untold.contains::<str>(member.as_ref())).collect::<BTreeSet<_>>();
        for (machine, _) in state.present_memberships(id).filter(|(machine, _)| told.contains(machine)) {
            let member = machine_address(machine, Some(Segment::Mesh(id)));
            let narrowing = self.claim.record(&member, |record| {
                if let Some(work::Outputs::Membership(joined)) = record.outputs_mut().map(|outputs| &mut outputs.values)
                    && let Some(addresses) = NEBTreeSet::try_from_set(joined.membership.addresses.iter().copied().filter(is_current).collect())
                {
                    joined.membership = Membership { addresses, ranges: [network.range.into()].into(), ..joined.membership.clone() };
                }
            });
            narrowing.await?;
        }
        Ok(())
    }

    // --- [ACCESS]

    pub(super) async fn admit_connections(&self, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> { self.reconcile_connections(connectivity, widened).await }

    pub(super) async fn settle_connections(&self, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> { self.reconcile_connections(connectivity, |_, current| current.clone()).await }

    async fn reconcile_connections(
        &self,
        connectivity: &Connectivity<'_>,
        chosen: impl Fn(BTreeMap<Id<{ Kind::Machine }>, MeshOpening>, &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> BTreeMap<Id<{ Kind::Machine }>, MeshOpening>,
    ) -> Result<(), DeploymentError> {
        let Some(DeclaredMesh { id, configuration: MeshConfiguration::Account(mesh), .. }) = &self.inventory.mesh else { return Ok(()) };
        let address = Address::from(Segment::Mesh(*id));
        let current = openings(connectivity, (*id, mesh));
        let _turn = self.operator.meshes.lock().await;
        let state = self.claim.state();
        let Some((_, ConnectedMesh::Rules(recorded))) = state.mesh(*id).filter(|_| self.claim.writes(&address)) else { return Ok(()) };
        let next = chosen(recorded.clone(), &current);
        if next == *recorded {
            return Ok(());
        }
        let account = self.operator.supplier_accounts().await?.mesh(mesh).await?;
        self.claim.admit().await?;
        let external = account.admit((*id, &state), mesh, &next).await?;
        self.notes.lock().insert(*id, external.into_iter().collect());
        let recording = self.claim.record(&address, |record| record.outputs_mut().into_iter().for_each(|outputs| outputs.values = work::Outputs::Mesh(ConnectedMesh::Rules(next.clone()))));
        Ok(recording.await?)
    }

    // --- [USERS]

    async fn require_unused(&self, address: &Address, is_left: impl Fn(&Address, &IpAddr) -> bool) -> Result<(), DeploymentError> {
        let connected = self.hosts.values().filter_map(|host| Some((&host.machine.id, host.runtime.get()?.connection.host().parse::<IpAddr>().ok()?)));
        let logins = connected.filter(|(machine, dialed)| is_left(&(*machine).into(), dialed)).map(|(machine, _)| machine).collect::<Vec<_>>();
        logins
            .is_empty()
            .ok_or_else(|| refused(address, format!("stays, as SSH reaches {} through it alone. Give them an address outside of it, or a `jump` host that has one", logins.iter().format(", "))))?;
        self.settle_paths().await?;
        let current = self.claim.current().await?;
        let callers = current.callers_through(is_left);
        callers.is_empty().ok_or_else(|| {
            let reason = Pending::Awaiting(format!("{} still use it", callers.iter().format(", ")));
            ChangeError { address: address.clone(), request: None, fault: Fault::Unfinished(reason) }.into()
        })
    }
}

async fn change_membership(
    step: &mut Step<'_, Infrastructure, DeploymentError>,
    (connections, claim): (&Connections<'_>, &Claim),
    (name, id, request): (&Name, Uuid, &MembershipRequest),
    (client, mesh): (Option<&Client>, Option<&Mesh>),
    goes: impl Fn(&Name) -> bool,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let (recorded, removes) = (step.outputs_of::<MembershipRequest>().cloned(), step.change.action == Action::Remove);
    let is_member = recorded.is_some();
    let first = match (recorded, step.receipt().and_then(MembershipRequest::receipt), client) {
        (Some(JoinedMesh { request, membership }), ..) if removes => MembershipStage::Leaving { request, membership: Some(membership) },
        (_, Some(stage), _) => stage.clone(),
        (_, None, _) if removes => return Ok(Outputs::default()),
        (_, None, Some(client)) => MembershipStage::Joining { request: enrollment(&step.change.address, client), membership: None },
        (_, None, None) => return Err(silent(name)),
    };
    let command = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: MembershipStage| match stage {
        MembershipStage::Joining { request, membership } => {
            let machine = client.ok_or_else(|| silent(name))?.clone().into();
            let mesh = mesh.ok_or_else(|| refused(&step.change.address, "joins a mesh that the environment does not declare"))?;
            let enrollment = Enrollment { request, name: name.as_ref(), within: step.admit().await? };
            match step.bounded(mesh.join(&machine, &enrollment)).await? {
                Ok(membership) => Ok(Next::Complete(MembershipRequest::complete(JoinedMesh { request, membership }, ()))),
                Err(MeshError::Exposed { membership: exposed, .. }) if membership.is_none() => Ok(Next::Stage(MembershipStage::Joining { request, membership: Some(*exposed) })),
                Err(error) => Err(error.into()),
            }
        }
        MembershipStage::Leaving { request: enrollment, membership } => {
            step.admit().await?;
            let leaving = async {
                let turn = connections.operator.meshes.lock().await;
                let state = claim.current().await?;
                connections.end_membership(&turn, &state, (name, client), (id, request, enrollment, membership.as_ref()), &goes).await
            };
            step.bounded(Box::pin(leaving)).await??;
            Ok(if removes { Next::Complete(Outputs::default()) } else { Next::Undone { reason: "a newer declaration took its place".to_owned() } })
        }
    };
    let undo = |stage: MembershipStage, cause: Cause<'_, DeploymentError>| match (cause, stage) {
        (Cause::Failed(_), _) => Undo::Irreversible,
        (Cause::Withdrawn(_), _) if is_member => Undo::Nothing,
        (Cause::Withdrawn(_), MembershipStage::Joining { request, membership } | MembershipStage::Leaving { request, membership }) => Undo::Stage(MembershipStage::Leaving { request, membership }),
    };
    step.proceed(first, command, undo).await
}

fn silent(name: &Name) -> DeploymentError { unsupported_by(name, "it has to answer before it can join a mesh") }

fn widened(recorded: BTreeMap<Id<{ Kind::Machine }>, MeshOpening>, current: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> BTreeMap<Id<{ Kind::Machine }>, MeshOpening> {
    let joined = current.iter().map(|(machine, opening)| (machine.clone(), recorded.get(machine).map_or_else(|| opening.clone(), |known| known.joined(opening))));
    let joined = joined.collect::<BTreeMap<_, _>>();
    recorded.into_iter().chain(joined).collect()
}
