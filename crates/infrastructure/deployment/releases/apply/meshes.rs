use core::{net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_mesh_networks::{Enrollment, Membership, Mesh, MeshError};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo};
use zirbana_ssh::Client;

use super::Deploying;
use crate::DeploymentError;
use crate::application::Platform;
use crate::errors::{refused, unsupported_by};
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::hosts::Reported;
use crate::network::meshes::{DeclaredMesh, Peers, enrollment, require_told, widened};
use crate::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MembershipStage, MeshConfiguration, MeshEnrollment, MeshHost, MeshOpening, WireguardNetwork};
use crate::state::work::steps::StepKind;
use crate::state::work::{self, Infrastructure};
use crate::state::{Identities, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    // --- [MEMBERSHIPS]

    pub(super) async fn change_membership(&self, name: &Name, id: Uuid, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state, claimed) = (step.change, self.claimed.state(), &self.claimed);
        let Some(request) = change.work_of::<MembershipRequest>().filter(|_| change.action.is_change()) else { return Ok(Outputs::default()) };
        let machine = self.hosts.get(name).filter(|_| !state.is_down(name)).map(|host| host.machine);
        match (change.action, machine) {
            (Action::Remove, declared) => {
                let (mesh, here) = (state.mesh(id), Address::from(StepKind::Machine(name)));
                let is_own = |address: &IpAddr| mesh.member(name).is_some_and(|joined| joined.membership.addresses.contains(address));
                let is_meshed = |address: &IpAddr| mesh.members().any(|(_, joined)| joined.membership.addresses.contains(address));
                self.require_unused(&change.address, |host, address| is_own(address) || declared.is_some() && *host == here && is_meshed(address)).await?;
                let former = state.declared.iter().flat_map(|environment| &environment.machines).find(|machine| machine.id.name() == name && !state.is_down(name));
                let client = match (declared, former) {
                    (Some(machine), _) => Some(claimed.client(machine, &state).await?),
                    (None, Some(machine)) => claimed.client(machine, &state).await.ok(),
                    (None, None) => None,
                };
                self.proceed(step, (name, id, request), client.as_ref(), None).await
            }
            (_, None) => Err(refused(&change.address, "belongs to a machine that is not declared")),
            (_, Some(machine)) => {
                let client = Box::pin(claimed.first_login(machine, Identities::of(&state, step))).await?;
                claimed.enroll(machine, &state, &client).await?;
                let is_dialed = |membership: &Membership| client.config().host.parse::<IpAddr>().is_ok_and(|host| membership.addresses.contains(&host));
                for former in state.displaced(name, id, request, enrollment(&change.address, &client)) {
                    let is_reached = former.mesh == id || !former.membership.is_some_and(is_dialed);
                    is_reached.ok_or_else(|| {
                        let mesh = former.request.mesh();
                        let reason = format!("cannot leave {mesh} first, as SSH reaches the machine through it alone. Give it an address outside of it, or a `jump` host that has one");
                        refused(&change.address, reason)
                    })?;
                    step.admit().await?;
                    step.bounded(Box::pin(claimed.end_membership((name, Some(&client)), former, |member| self.leaves_mesh(former.mesh, member)))).await??;
                }
                let declared = self.inventory.mesh.as_ref().filter(|declared| declared.id == id).map(|declared| &declared.configuration);
                let mesh = match (request, declared) {
                    (MembershipRequest::Account(mesh), _) => Some(claimed.accounts.mesh(mesh).await?),
                    (MembershipRequest::Wireguard { .. }, Some(MeshConfiguration::Wireguard(network))) if step.request.withdrawal.is_none() => {
                        let machines = [(machine.id.clone(), client.clone().into())].into();
                        Some(Peers { machines, ..state.mesh(id).peers(network.clone(), BTreeMap::new()) }.network()?.into())
                    }
                    (MembershipRequest::Wireguard { .. }, _) => None,
                };
                self.proceed(step, (name, id, request), Some(&client), mesh.as_ref()).await
            }
        }
    }

    async fn proceed(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        (name, id, request): (&Name, Uuid, &MembershipRequest),
        client: Option<&Client>,
        mesh: Option<&Mesh>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let silent = || unsupported_by(name, "it has to answer before it can join a mesh");
        let (recorded, removes) = (step.outputs_of::<MembershipRequest>().cloned(), step.change.action == Action::Remove);
        let is_member = recorded.is_some();
        let first = match (recorded, step.request.receipt_of::<MembershipRequest>(), client) {
            (Some(JoinedMesh { request, membership }), ..) if removes => MembershipStage::Leaving { request, membership: Some(membership) },
            (_, Some(stage), _) => stage.clone(),
            (_, None, _) if removes => return Ok(Outputs::default()),
            (_, None, Some(client)) => MembershipStage::Joining { request: enrollment(&step.change.address, client), membership: None },
            (_, None, None) => return Err(silent()),
        };
        let command = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: MembershipStage| match stage {
            MembershipStage::Joining { request, membership } => {
                let machine = client.ok_or_else(silent)?.clone().into();
                let mesh = mesh.ok_or_else(|| refused(&step.change.address, "joins a mesh that the environment does not declare"))?;
                let enrollment = Enrollment { request, name: name.as_ref(), within: step.admit().await? };
                match step.bounded(mesh.join(&machine, &enrollment)).await? {
                    Ok(membership) => Ok(Next::Complete(Outputs::of::<MembershipRequest>(JoinedMesh { request, membership }))),
                    Err(MeshError::Exposed { membership: exposed, .. }) if membership.is_none() => Ok(Next::Stage(MembershipStage::Joining { request, membership: Some(*exposed) })),
                    Err(error) => Err(error.into()),
                }
            }
            MembershipStage::Leaving { request: peer, membership } => {
                step.admit().await?;
                let leaving = MeshEnrollment { id: peer, mesh: id, request, membership: membership.as_ref() };
                step.bounded(Box::pin(self.claimed.end_membership((name, client), leaving, |member| self.leaves_mesh(id, member)))).await??;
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

    // --- [NETWORKS]

    pub(super) async fn connect_mesh(&self, id: Uuid, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, state) = (step.change, self.claimed.state());
        match (change.work_of::<MeshConfiguration>().filter(|_| change.action.is_change()), change.action) {
            (None, _) | (Some(MeshConfiguration::Wireguard(_)), Action::Remove) => Ok(Outputs::default()),
            (Some(MeshConfiguration::Account(mesh)), action) => {
                let account = self.claimed.accounts.mesh(mesh).await?;
                let _turn = self.claimed.shared.meshes.lock().await;
                let state = self.claimed.state();
                let recorded = state.mesh(id).openings().cloned().unwrap_or_default();
                let admitted = (action != Action::Remove).then(|| widened(recorded, &self.connectivity(&state).mesh_openings(id, mesh)));
                step.admit().await?;
                let external = step.bounded(state.mesh(id).admit(&account, mesh, admitted.as_ref().unwrap_or(&BTreeMap::new()))).await??;
                self.notes.lock().insert(id, external.into_iter().collect());
                Ok(admitted.map_or_default(|admitted| Outputs::of::<MeshConfiguration>(ConnectedMesh::Rules(admitted))))
            }
            (Some(MeshConfiguration::Wireguard(network)), _) => {
                let hosts = self.mesh_hosts(id, network, &state).await;
                step.admit().await?;
                step.bounded(self.connect(state.mesh(id).peers(network.clone(), hosts.clone()))).await??;
                Ok(Outputs::of::<MeshConfiguration>(ConnectedMesh::Peers(hosts)))
            }
        }
    }

    async fn connect(&self, peers: Peers<'_>) -> Result<BTreeSet<String>, DeploymentError> {
        const THREE_HANDSHAKES: Duration = Duration::from_secs(15);
        let turn = self.claimed.shared.meshes.lock().await;
        let state = self.claimed.state();
        let mesh = state.mesh(peers.mesh.id);
        let joined = Peers { mesh, ..peers }.among(|machine| mesh.is_member(machine.name()));
        let peers = Peers { machines: self.claimed.reach(joined.declared.members.keys(), &state).await, ..joined };
        let network = peers.network()?;
        self.open_ports(&peers, &state).await?;
        let untold = require_told(network.connect().await, self.review.machine().map(|cut| cut.machine.name()))?;
        drop(turn);
        let closed = self.claimed.closed_ports(&peers, &network, &network.evidence(THREE_HANDSHAKES).await.unreached).await;
        self.notes.lock().insert(mesh.id, closed);
        Ok(untold)
    }

    async fn open_ports(&self, peers: &Peers<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let admissions = peers.admissions();
        let written = peers.machines.iter().filter(|(member, _)| self.claimed.claim.writes(&Address::from(*member).child(Segment::Runtime)));
        let opening = written.filter_map(|(member, host)| Some((self.claimed.declared_machine(member, state)?, host))).map(async |(machine, host)| {
            let admitted = admissions.get::<str>(machine.id.name().as_ref()).cloned().unwrap_or_default();
            self.claimed.admit_peers(machine, host, admitted, BTreeSet::new()).await.map_err(|error| error.at(&machine.id))
        });
        DeploymentError::all(join_all(opening).await.into_iter().filter_map(Result::err))
    }

    async fn mesh_hosts(&self, id: Uuid, network: &WireguardNetwork, state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, MeshHost> {
        let declared = network.members.keys().filter_map(|member| self.hosts.get(member.name()));
        let read = join_all(declared.map(async |host| {
            let observing = async {
                let server = self.claimed.server(host.machine, state.into()).await?;
                let facts = match host.facts() {
                    Some(_) => None,
                    None => Some(Box::pin(self.claimed.observe_host(&self.claimed.client(host.machine, state).await?, None)).await?.0),
                };
                Ok::<_, DeploymentError>((facts, server))
            };
            (host, observing.await.inspect_err(|error| tracing::warn!(machine = %host.machine.id, %error, "its addresses were not read, so the mesh goes on with those it had")).ok())
        }));
        let read = read.await;
        let fresh = read.iter().filter_map(|(host, read)| Some((host.machine.id.name(), read.as_ref()?.0.as_ref()?))).collect::<BTreeMap<_, _>>();
        let connectivity = self.claimed.connectivity(&self.placement, state, self.reports().refreshed(fresh.iter().map(|(&name, &facts)| (name, facts))));
        let recorded = state.mesh(id).wireguard().map(|peers| peers.hosts);
        let hosts = read.iter().filter_map(|(host, read)| {
            let machine = &host.machine.id;
            let current = read.as_ref().and_then(|(_, server)| {
                let public = Reported { facts: fresh.get(machine.name()).copied().or(host.facts()), server: server.as_ref() }.public(host.machine);
                Some(MeshHost::new(connectivity.hosts.host(&machine.into())?, public.unwrap_or_default()))
            });
            Some((machine.clone(), current.or_else(|| recorded.as_ref()?.get(machine).cloned())?))
        });
        hosts.collect()
    }

    pub(super) async fn leave_ranges(&self, id: Uuid, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let mesh = state.mesh(id);
        let Some(peers) = mesh.wireguard() else { return Ok(()) };
        let range = IpNet::V4(peers.declared.range);
        let is_current = |address: &IpAddr| range.contains(address);
        let addresses = mesh.present().flat_map(|(_, joined)| joined.membership.addresses.iter().copied());
        let former = addresses.filter(|address| !is_current(address)).collect::<BTreeSet<_>>();
        if former.is_empty() {
            return Ok(());
        }
        self.require_unused(&step.change.address, |_, address| former.contains(address)).await?;
        step.admit().await?;
        let members = peers.declared.members.clone();
        let untold = self.connect(Peers { ranges: NEBTreeSet::new(peers.declared.range), ..peers }).await?;
        let told = members.keys().map(Id::name).filter(|member| !untold.contains::<str>(member.as_ref())).collect::<BTreeSet<_>>();
        for (machine, _) in mesh.present().filter(|(machine, _)| told.contains(machine)) {
            let member = Address::from(StepKind::Membership(machine, &id));
            let narrowing = self.claimed.claim.record(&member, |record| {
                if let Some(work::Outputs::Membership(joined)) = record.outputs_mut().map(|outputs| &mut outputs.values)
                    && let Some(addresses) = NEBTreeSet::try_from_set(joined.membership.addresses.iter().copied().filter(is_current).collect())
                {
                    joined.membership = Membership { addresses, ranges: [range].into(), ..joined.membership.clone() };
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
        let current = connectivity.mesh_openings(*id, mesh);
        let _turn = self.claimed.shared.meshes.lock().await;
        let state = self.claimed.state();
        let Some(recorded) = state.mesh(*id).openings().filter(|_| self.claimed.claim.writes(&address)) else { return Ok(()) };
        let next = chosen(recorded.clone(), &current);
        if next == *recorded {
            return Ok(());
        }
        let account = self.claimed.accounts.mesh(mesh).await?;
        self.claimed.claim.admit().await?;
        let external = state.mesh(*id).admit(&account, mesh, &next).await?;
        self.notes.lock().insert(*id, external.into_iter().collect());
        let recording = self.claimed.claim.record(&address, |record| record.outputs_mut().into_iter().for_each(|outputs| outputs.values = work::Outputs::Mesh(ConnectedMesh::Rules(next.clone()))));
        Ok(recording.await?)
    }

    // --- [USERS]

    pub(super) async fn settle_paths(&self) -> Result<(), DeploymentError> {
        let settling = self.claimed.claim.update(|next| {
            next.settle_paths();
            Ok::<_, DeploymentError>(())
        });
        settling.await
    }

    async fn require_unused(&self, address: &Address, is_left: impl Fn(&Address, &IpAddr) -> bool) -> Result<(), DeploymentError> {
        let connected = self.hosts.values().filter_map(|host| Some((&host.machine.id, host.runtime.get()?.connection.config().host.parse::<IpAddr>().ok()?)));
        let logins = connected.filter(|(machine, dialed)| is_left(&(*machine).into(), dialed)).map(|(machine, _)| machine).collect::<Vec<_>>();
        logins
            .is_empty()
            .ok_or_else(|| refused(address, format!("stays, as SSH reaches {} through it alone. Give them an address outside of it, or a `jump` host that has one", logins.iter().format(", "))))?;
        self.settle_paths().await?;
        let current = self.claimed.claim.current().await?;
        let callers = current.callers_through(is_left);
        callers.is_empty().ok_or_else(|| {
            let reason = Pending::Awaiting(format!("{} still use it", callers.iter().format(", ")));
            ChangeError { address: address.clone(), request: None, fault: Fault::Unfinished(reason) }.into()
        })
    }
}
