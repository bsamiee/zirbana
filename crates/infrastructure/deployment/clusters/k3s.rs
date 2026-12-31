use core::fmt::Display;
use core::iter;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::timeout;
use zirbana::backups::{BackupSchedule, Backups};
use zirbana::cluster::{Cluster, Distribution, K3s};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::Login;
use zirbana_accounts::object_store::{Bucket, Service};
use zirbana_firewall::HostPolicy;
use zirbana_k3s::configuration::{self, InvalidToken, Node, NodeName, Schedule, Token, Tokens};
use zirbana_k3s::membership::{Reason, Topology};
use zirbana_k3s::observation::{Cordon, Status};
use zirbana_k3s::release::{InvalidVersion, Release};
use zirbana_k3s::snapshots::{self, Recovery, Stage};
use zirbana_k3s::{K3sError, Members, Policy};
use zirbana_kubernetes::nodes::{Drain, Loss, Readiness};
use zirbana_machine::facts::network::Interface;
use zirbana_provisioning::errors::{Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::Scope;

use super::reports::{self, MemberStatus, Rotation, TakenSnapshot};
use crate::FailureClass;
use crate::accounts::credentials::token_variable;
use crate::errors::refused;
use crate::host::boxed;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause, Evidence};
use crate::state::work::clusters::{self, ClusterDetails, ClusterIdentity, K3sDetails, Member};
use crate::state::work::servers::HostedServer;
use crate::state::work::steps::StepKind;
use crate::state::work::{self, Infrastructure, Secrets};
use crate::{Classified, DeploymentError};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

struct Declaration<'state> {
    cluster: Id<{ Kind::Cluster }>,
    k3s: &'state K3s,
    is_founded: bool,
    details: K3sDetails,
    identity: ClusterIdentity,
}

impl<'state> Declaration<'state> {
    fn recorded(state: &'state Snapshot, cluster: &Id<{ Kind::Cluster }>) -> Option<Self> {
        let clusters::Cluster { distribution: Distribution::K3s(k3s), .. } = state.work_of(&cluster.into())? else { return None };
        Some(Self::known(state, cluster, k3s)).filter(|recorded| recorded.is_founded)
    }

    fn known(state: &'state Snapshot, cluster: &Id<{ Kind::Cluster }>, k3s: &'state K3s) -> Self {
        let address = Address::from(cluster);
        let recorded = state.k3s(&address);
        let member = |machine: &Id<{ Kind::Machine }>| {
            let located = recorded.and_then(|details| details.members.get(machine).cloned());
            located.or_else(|| Some(Member { address: state.mesh_address(machine.name())?, .. }))
        };
        let members = k3s.members().filter_map(|machine| Some((machine.clone(), member(machine)?))).collect();
        let identity = state.secrets::<clusters::Cluster>(&address).cloned().unwrap_or_default().completed(k3s);
        Self { cluster: cluster.clone(), k3s, is_founded: recorded.is_some(), details: K3sDetails { members, ..recorded.cloned().unwrap_or_default() }, identity }
    }

    fn address(&self) -> Address { (&self.cluster).into() }

    fn node(&self, machine: &Id<{ Kind::Machine }>) -> Result<&NodeName, DeploymentError> {
        self.identity.nodes.get(machine).ok_or_else(|| refused(&self.address(), format!("has no node on {machine}")))
    }

    async fn storage(&self, operator: &Operator<'_>, store: &Store) -> Result<Option<configuration::ObjectStorage>, DeploymentError> {
        let Bucket { name: bucket, endpoint, service: Service::S3 { region, .. }, login: Ok(Login::AccessKey { id: access_key, secret: secret_key }), .. } =
            operator.accounts.bucket(store, store.credential_scope()).await?
        else {
            tracing::warn!(cluster = %self.cluster, %store, "K3s signs in to a bucket with an S3 access key alone, so its snapshots stay on the disks of its servers");
            return Ok(None);
        };
        let endpoint = endpoint.parse().map_err(|failure: http::uri::InvalidUri| refused(&self.address(), format!("cannot reach {store}: {failure}")))?;
        let folder = format!("{}/{}", operator.project.name, self.cluster.name());
        Ok(Some(configuration::ObjectStorage { endpoint, region, bucket, folder, access_key, secret_key, .. }))
    }

    fn topology(&self, snapshots: Option<configuration::ObjectStorage>, schedule: Option<&BackupSchedule>) -> Result<Topology, DeploymentError> {
        let (address, k3s) = (self.address(), self.k3s);
        let settings = k3s.settings.iter().map(|(option, value)| Ok((option.clone(), serde_json::to_value(value)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
        let schedule = schedule.map(|schedule| Schedule { every: quantities::Duration::from(schedule.every).into(), keep: schedule.keep.into() });
        let node = |machine: &Id<{ Kind::Machine }>| {
            let member = self.details.members.get(machine).ok_or_else(|| refused(&address, format!("has no address of {machine}")))?;
            Ok::<_, DeploymentError>(Node { name: self.node(machine)?.clone(), addresses: nev![member.address], reserved: member.reserved, .. })
        };
        let servers = NEVec::try_from_vec(k3s.servers.iter().map(node).collect::<Result<_, _>>()?).ok_or_else(|| refused(&address, "has no server"))?;
        let agents = k3s.agents.iter().map(node).collect::<Result<_, _>>()?;
        let version = k3s.version.to_string().parse().map_err(|failure: InvalidVersion| refused(&address, failure.to_string()))?;
        let (pods, services, is_founded) = (nev![k3s.pods.into()], nev![k3s.services.into()], self.is_founded);
        let cluster = configuration::Cluster { pods, services, snapshots, schedule, settings, is_founded, .. };
        Topology::new(cluster, Release { version, .. }, servers, agents).map_err(|failure| refused(&address, failure.to_string()))
    }
}

// --- [IDENTITY]

impl ClusterIdentity {
    fn completed(self, k3s: &K3s) -> Self {
        let unnamed = k3s.members().filter(|machine| !self.nodes.contains_key(*machine)).filter_map(|machine| {
            let name = machine.name();
            let mut names = iter::once(name.to_string()).chain((1_u32..).map(|number| format!("{name}.{number}"))).map(|name| NodeName::from(name.as_str()));
            Some((machine.clone(), names.find(|name| !self.nodes.values().any(|taken| taken == name))?))
        });
        let nodes = unnamed.chain(self.nodes.clone()).collect();
        let drawn = self.tokens.is_empty().then(|| Snapshot::fresh_key().into());
        Self { tokens: self.tokens.into_iter().chain(drawn).collect(), nodes }
    }

    fn tokens(&self, address: &Address) -> Result<Tokens, DeploymentError> {
        let mut tokens = self.tokens.iter().map(|token| token.expose_secret().parse::<Token>().map_err(|failure: InvalidToken| refused(address, failure.to_string())));
        let declared = tokens.next().ok_or_else(|| refused(address, "has no token in the state, so nobody can open it"))??;
        Ok(Tokens { declared, former: tokens.collect::<Result<_, _>>()? })
    }

    fn forget(&mut self, K3sDetails { members, snapshots, recovery }: &K3sDetails) {
        let needed = snapshots.iter().chain(recovery.as_ref().map(|recovery| &recovery.snapshot)).filter_map(|snapshot| snapshot.token.as_ref()).collect::<BTreeSet<_>>();
        let former = self.tokens.split_off(self.tokens.len().min(1));
        self.tokens.extend(former.into_iter().filter(|token| token.expose_secret().parse::<Token>().is_ok_and(|token| needed.contains(&token.hash))));
        self.nodes.retain(|machine, _| members.contains_key(machine));
    }
}

// --- [CLUSTER]

pub(super) struct K3sCluster<'state> {
    declaration: Declaration<'state>,
    topology: Topology,
    tokens: Tokens,
    hosts: BTreeMap<NodeName, zirbana_machine::Machine>,
    assigned: BTreeMap<Id<{ Kind::Machine }>, IpAddr>,
    policy: Policy,
}

impl<'state> K3sCluster<'state> {
    async fn new(
        operator: &Operator<'_>,
        declaration: Declaration<'state>,
        hosts: BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>,
        backups: Option<&Backups>,
    ) -> Result<Self, DeploymentError> {
        let storage = OptionFuture::from(backups.map(|backups| declaration.storage(operator, &backups.store))).await.transpose()?.flatten();
        let topology = declaration.topology(storage, backups.and_then(|backups| backups.schedule.as_ref()))?;
        let tokens = declaration.identity.tokens(&declaration.address())?;
        let hosts = hosts.into_iter().filter_map(|(machine, host)| Some((declaration.identity.nodes.get(&machine)?.clone(), host))).collect();
        Ok(Self { declaration, topology, tokens, hosts, assigned: BTreeMap::new(), policy: Policy { drain: Drain { accepts: [Loss::LocalData].into(), .. }, .. } })
    }

    pub(super) async fn recorded(operator: &Operator<'_>, cluster: &Id<{ Kind::Cluster }>, state: &'state Snapshot) -> Result<Option<Self>, DeploymentError> {
        let Some(mut declaration) = Declaration::recorded(state, cluster) else { return Ok(None) };
        let members = &mut declaration.details.members;
        let hosts = operator.reach(members.keys(), state).await;
        let locating = hosts.iter().filter_map(|(machine, host)| Some((machine, host, members.get(machine)?.address)));
        let locating = locating.map(async |(machine, host, former)| Ok(present_address(host, former, state.mesh_address(machine.name())).await?.map(|address| (machine.clone(), address))));
        let assigned = DeploymentError::settled::<_, Vec<_>>(locating).await?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let relocated = members.iter_mut().filter_map(|(machine, member)| Some((member, assigned.get(machine)?)));
        relocated.for_each(|(member, address): (&mut Member, &IpAddr)| member.address = *address);
        let backups = state.declared.as_deref().unwrap_or(operator.environment).backup.as_ref();
        Ok(Some(Self { assigned, ..Self::new(operator, declaration, hosts, backups).await? }))
    }

    const fn members(&self) -> Members<'_> { Members { topology: &self.topology, tokens: &self.tokens, machines: &self.hosts, policy: &self.policy, .. } }

    fn waiting(&self, reason: impl Display) -> DeploymentError { DeploymentError::waiting(format_args!("{}: {reason}", self.declaration.cluster)) }

    // --- [CONVERGENCE]

    async fn converge(&mut self, claimed: &Claimed<'_>, around: &Claimed<'_>, asked: Option<&snapshots::Snapshot>, patience: Duration) -> Result<Result<(), Reason>, DeploymentError> {
        self.open_ports(claimed).await?;
        let Self { declaration: Declaration { cluster, details, identity, .. }, topology, tokens, hosts: machines, policy, .. } = self;
        let state = claimed.claim.current().await?;
        let is_whole = claimed.environment.machines.iter().all(|machine| claimed.claim.writes(&Address::from(&machine.id)));
        let unadmitted = identity.nodes.iter().filter(|(machine, _)| is_whole && claimed.unadmitted(&state, cluster, machine).is_some()).map(|(_, node)| node.clone()).collect();
        let fenced = state.fenced_nodes(cluster, identity);
        let recovery = asked.map(|asked| Recovery::new(asked.clone(), details.recovery.as_ref())).or_else(|| details.recovery.clone());
        let mut convergence = Members { topology, tokens, machines, policy, fenced: &fenced, unadmitted: &unadmitted, recovery: recovery.as_ref() }.converge(patience);
        loop {
            let action = match convergence.next().await? {
                Ok(Some(action)) => action,
                settled => break Ok(settled.map(|_| ())),
            };
            let joining = action.new_member().and_then(|joining| identity.nodes.iter().find(|(_, node)| *node == joining));
            let proof = joining.map(|(machine, _)| (machine, member_address(cluster, machine.name()))).filter(|(machine, proof)| state.condition(machine.name()).fences.contains_key(proof));
            if let Some((machine, proof)) = proof {
                let lifting = async |claimed: &Claimed<'_>| claimed.lift_fences(machine.name(), &BTreeSet::from([proof])).await;
                around.briefly([Address::from(machine).operation()], lifting).await?;
            }
            if let Some(recovery) = action.recovery() {
                details.recovery = Some(recovery.clone());
                let recording = claimed.record_cluster(cluster, |recorded, known| {
                    recorded.recovery.clone_from(&details.recovery);
                    known.tokens.clone_from(&identity.tokens);
                });
                recording.await?;
            }
            tracing::info!(%cluster, "{action}");
            claimed.claim.admit().await?;
        }
    }

    async fn open_ports(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let Declaration { details, identity, .. } = &self.declaration;
        let members = details.members.keys().filter_map(|member| Some((member, self.hosts.get_key_value(identity.nodes.get(member)?)?)));
        claimed.admit_peers(members.map(|(member, (node, host))| (member, host, self.topology.policy(node)))).await
    }

    // --- [REPORTS]

    pub(super) async fn observe(&self) -> Result<BTreeMap<Id<{ Kind::Machine }>, MemberStatus>, DeploymentError> {
        let observation = self.members().observe().await?;
        let release = |status: &Status| Some(status.host()?.started.as_ref()?.release.as_ref().map_or_else(|InvalidVersion(version)| version.clone(), ToString::to_string));
        let statuses = self.declaration.details.members.keys().map(|machine| {
            let status = self.declaration.identity.nodes.get(machine).and_then(|node| observation.nodes.get(node));
            (machine.clone(), MemberStatus { release: status.and_then(release), votes: status.is_some_and(Status::votes) })
        });
        Ok(statuses.collect())
    }

    pub(super) async fn snapshots(&self) -> Result<Vec<snapshots::Snapshot>, DeploymentError> { Ok(self.members().snapshots(&self.declaration.details.snapshots).await?) }

    // --- [RECOVERY]

    fn learn(&mut self, token: Option<SecretString>) -> Result<(), DeploymentError> {
        let token = token.filter(|token| token.expose_secret().parse::<Token>().ok().is_none_or(|token| self.tokens.opening(&token.hash).is_none()));
        self.declaration.identity.tokens.extend(token.map(Into::into));
        self.tokens = self.declaration.identity.tokens(&self.declaration.address())?;
        Ok(())
    }

    async fn snapshot(&self, name: &str) -> Result<snapshots::Snapshot, DeploymentError> {
        let snapshots = self.snapshots().await?;
        let known = || snapshots.iter().map(|snapshot| format!("`{}`", snapshot.name)).join(", ");
        let recovered = self.declaration.details.recovery.as_ref().map(|recovery| &recovery.snapshot);
        let snapshot = snapshots.iter().chain(recovered).find(|snapshot| snapshot.name == name);
        snapshot.cloned().ok_or_else(|| refused(&self.declaration.address(), format!("has no snapshot `{name}` on a server that answers. There are: {}", known())))
    }

    async fn proposal(&self, state: &Snapshot, name: &str) -> Result<String, DeploymentError> {
        let Declaration { details, identity, .. } = &self.declaration;
        let (asked, fenced) = (self.snapshot(name).await?, state.fenced_nodes(&self.declaration.cluster, identity));
        let preview = async |recovery: Recovery| {
            let next = Members { fenced: &fenced, recovery: Some(&recovery), ..self.members() }.converge(Duration::ZERO).next().await?.map(|action| action.map(ToString::to_string));
            Ok::<_, DeploymentError>((recovery.stage == Stage::Restored, next))
        };
        let (is_restored, next) = match preview(Recovery::new(asked.clone(), details.recovery.as_ref())).await? {
            (_, Err(Reason::Stateless)) => preview(Recovery::new(asked, None)).await?,
            previewed => previewed,
        };
        let next = next.map_or_else(|reason| said(&reason), |action| action.unwrap_or_else(|| "nothing is left to do".to_owned()));
        Ok(if is_restored {
            format!("was restored to {name} already and would only bring its members back. First: {next}")
        } else {
            format!("would go back to {name}. First: {next}. All members end K3s and its pods, and everything the cluster learned since then is lost")
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTALLATION]

impl Operator<'_> {
    async fn installation<'state>(&self, cluster: &Id<{ Kind::Cluster }>, state: &'state Snapshot) -> Result<K3sCluster<'state>, DeploymentError> {
        boxed(|| K3sCluster::recorded(self, cluster, state)).await?.ok_or_else(|| refused(&cluster.into(), "has no K3s that this environment installed"))
    }

    pub(super) async fn connect_k3s(&self, cluster: &Id<{ Kind::Cluster }>, k3s: &K3s) -> Result<zirbana_kubernetes::Cluster, DeploymentError> {
        let servers = self.reach(&k3s.servers, &self.state().await?).await;
        let servers = NEVec::try_from_vec(servers.into_values().collect()).ok_or_else(|| refused(&cluster.into(), "has no server that answers"))?;
        Ok(zirbana_k3s::connect(servers).await?)
    }

    fn unadmitted(&self, state: &Snapshot, cluster: &Id<{ Kind::Cluster }>, member: &Id<{ Kind::Machine }>) -> Option<Address> {
        let consumer = ComputeTarget::from(cluster.clone());
        let servers = state.records.keys().filter_map(|address| state.hosted_server(address)).filter(|server| server.consumers.contains(&consumer));
        servers.map(HostedServer::address).find(|server| !state.admits(self.environment, server, &member.into()))
    }
}

impl Claimed<'_> {
    async fn with_cluster<T>(
        &self,
        cluster: &Id<{ Kind::Cluster }>,
        beside: impl IntoIterator<Item = Address>,
        work: impl AsyncFnOnce(&Claimed<'_>, &mut K3sCluster<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let entering = async |claimed: &Claimed<'_>| {
            let state = claimed.state();
            let mut installed = claimed.installation(cluster, &state).await?;
            let worked = claimed.while_held(async || work(claimed, &mut installed).await).await?;
            let Declaration { details, identity, .. } = installed.declaration;
            claimed.record_cluster(cluster, |recorded, known| (*recorded, *known) = (details, identity)).await?;
            Ok(worked)
        };
        self.briefly(iter::once(cluster.into()).chain(beside), entering).await
    }

    pub(super) async fn converge_k3s(
        &self,
        connectivity: &Connectivity<'_>,
        cluster: &Cluster,
        k3s: &K3s,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        const PAUSE: Duration = Duration::from_secs(2);
        let state = self.state();
        let (open, stood) = (step.record.open().and_then(|open| open.secrets_of::<clusters::Cluster>()), step.record.secrets_of::<clusters::Cluster>());
        let nodes = [open, stood].into_iter().flatten().flat_map(|identity| identity.nodes.clone()).collect();
        let identity = ClusterIdentity { tokens: stood.or(open).map_or_default(|identity| identity.tokens.clone()), nodes }.completed(k3s);
        step.keep_secrets(Secrets::Cluster(identity.clone())).await?;
        let (recorded, hosts) = (state.k3s(&(&cluster.id).into()), self.reach(identity.nodes.keys(), &state).await);
        let details = K3sDetails { members: self.locate_members(connectivity, k3s, recorded)?, ..recorded.cloned().unwrap_or_default() };
        let declaration = Declaration { cluster: cluster.id.clone(), k3s, is_founded: recorded.is_some(), details, identity };
        let mut installed = K3sCluster::new(self, declaration, hosts, self.environment.backup.as_ref()).await?;
        while let Err(reason) = step.bounded(installed.converge(self, self, None, Duration::ZERO)).await?? {
            if !reason.is_transient() {
                return Err(step.refused(Fault::Unfinished(Pending::Awaiting(said(&reason)))).into());
            }
            step.pause(PAUSE, &said(&reason)).await?;
        }
        let snapshots = installed.snapshots().await?;
        let Declaration { details, mut identity, .. } = installed.declaration;
        let k3s = K3sDetails { snapshots, ..details };
        identity.forget(&k3s);
        Ok(Outputs::confidential::<clusters::Cluster>(ClusterDetails { k3s: Some(k3s), ..self.provide_namespace(cluster, step).await? }, identity))
    }

    pub(super) async fn remove_k3s(&self, cluster: &Id<{ Kind::Cluster }>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(declaration) = Declaration::recorded(&state, cluster) else { return Ok(()) };
        let hosts = self.reach(declaration.identity.nodes.keys(), &state).await;
        let silent = declaration.identity.nodes.keys().filter(|member| !hosts.contains_key(*member) && !state.target(member.name()).is_down()).join(", ");
        silent.is_empty().ok_or_else(|| refused(&cluster.into(), format!("cannot be removed while {silent} does not answer")))?;
        let installed = K3sCluster::new(self, declaration, hosts, None).await?;
        Ok(step.perform(installed.members().uninstall()).await??)
    }

    async fn record_cluster(&self, cluster: &Id<{ Kind::Cluster }>, change: impl FnOnce(&mut K3sDetails, &mut ClusterIdentity)) -> Result<(), DeploymentError> {
        let address = Address::from(cluster);
        let recording = self.claim.record(&address, |record| {
            if let Some(Outputs { values: work::Outputs::Cluster(ClusterDetails { k3s: Some(details), .. }), secrets: Secrets::Cluster(identity) }) = record.outputs_mut() {
                change(details, identity);
            }
        });
        Ok(recording.await?)
    }
}

// --- [MEMBERS]

impl Claimed<'_> {
    fn joined(&self, machine: &Machine) -> Option<&Id<{ Kind::Cluster }>> {
        let cluster = self.environment.clusters.iter().find(|cluster| cluster.members().any(|member| *member == machine.id))?;
        let recorded = self.state().k3s(&(&cluster.id).into())?.members.contains_key(&machine.id);
        recorded.then_some(&cluster.id)
    }

    pub(crate) async fn vacate_node(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let Some(cluster) = self.joined(machine) else { return Ok(()) };
        let leaving = async |claimed: &Claimed<'_>, installed: &mut K3sCluster<'_>| {
            let node = installed.declaration.node(&machine.id)?.clone();
            if let Availability::Cordoned { cause: Cause::Replacement | Cause::Retirement, .. } = claimed.state().target(machine).availability {
                let alone = || DeploymentError::waiting(format_args!("{cluster} has no other server. Add one and let it join first"));
                installed.topology = installed.topology.clone().without(&node).ok_or_else(alone)?;
                return installed.converge(claimed, self, None, TURN).await?.map_err(|reason| installed.waiting(said(&reason)));
            }
            installed.members().observe().await?.absence(&node).map_err(|reason| installed.waiting(reason))?;
            claimed.claim.admit().await?;
            match installed.members().drain(&node, Cordon::Maintenance).await {
                Err(occupied @ K3sError::Occupied { .. }) => Err(installed.waiting(occupied)),
                drained => Ok(drained?),
            }
        };
        self.with_cluster(cluster, [], leaving).await
    }

    pub(crate) async fn readmit_node(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let Some(cluster) = self.joined(machine) else { return Ok(()) };
        let state = self.state();
        if let Some(server) = self.unadmitted(&state, cluster, &machine.id) {
            return Err(DeploymentError::waiting(format_args!("{cluster}: {server} does not admit {} yet", machine.id)));
        }
        let returning = async |claimed: &Claimed<'_>, installed: &mut K3sCluster<'_>| {
            let node = installed.declaration.node(&machine.id)?.clone();
            installed.hosts.contains_key(&node).ok_or_else(|| installed.waiting(format_args!("{} does not answer", machine.id)))?;
            installed.assigned.contains_key(&machine.id).ok_or_else(|| refused(&cluster.into(), format!("finds no address of {} in the network of its former one", machine.id)))?;
            installed.open_ports(self).await?;
            installed.converge(claimed, self, None, TURN).await?.map_err(|reason| installed.waiting(said(&reason)))?;
            claimed.claim.admit().await?;
            Ok(installed.members().readmit(&node, Cordon::Maintenance).await?)
        };
        let members = state.k3s(&cluster.into()).into_iter().flat_map(|details| details.members.keys());
        let others = members.filter(|member| **member != machine.id).map(|member| StepKind::Runtime(member.name()).into());
        self.with_cluster(cluster, others, returning).await
    }

    pub(crate) async fn give_up_node(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let (state, name) = (self.state(), machine.id.name());
        let recorded = self.joined(machine).filter(|_| state.target(name).is_proven_off).and_then(|cluster| Declaration::recorded(&state, cluster));
        let Some(declaration) = recorded else { return Ok(()) };
        let (cluster, node) = (&declaration.cluster, declaration.node(&machine.id)?.to_string());
        let fence = state.condition(name).fences.get(&Address::from(&machine.id));
        let is_proven = matches!(fence.map(|fenced| &fenced.evidence), Some(Evidence::Supplier { .. }));
        let giving_up = async {
            let kubernetes = self.cluster(self.declared_cluster(cluster, &state)?).await?;
            match kubernetes.node(&node).await?.filter(|known| !known.is_out_of_service) {
                None => Ok(()),
                Some(known) if !is_proven && known.readiness == Readiness::Ready => Err(DeploymentError::waiting(format_args!("{cluster} still hears from {}", machine.id))),
                Some(_) => {
                    self.claim.admit().await?;
                    Ok(kubernetes.take_out_of_service(&node).await.map(drop)?)
                }
            }
        };
        timeout(TURN, Box::pin(giving_up)).await.unwrap_or_else(|_| Err(DeploymentError::waiting(format_args!("{cluster} does not answer"))))
    }
}

// --- [MAINTENANCE]

impl Operator<'_> {
    pub(crate) async fn maintain_clusters(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let is_steady = |cluster: &&Cluster| {
            let mut members = cluster.members().filter_map(|member| self.find::<Machine>(member));
            !state.is_stopped() && state.k3s(&(&cluster.id).into()).is_some() && members.all(|member| state.target(member).accepts_work())
        };
        let attending = self.environment.clusters.iter().filter(is_steady).map(async |cluster| {
            let attending = async |claimed: &Claimed<'_>| claimed.attend(&cluster.id).await;
            if let Err(reason) = Box::pin(self.claimed(Scope::write([Address::from(&cluster.id)]), format_args!("look after {}", cluster.id), attending)).await? {
                tracing::info!(cluster = %cluster.id, reason = said(&reason), "a cluster waits");
            }
            Ok(())
        });
        DeploymentError::settled(attending).await
    }

    pub async fn snapshot_cluster(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<TakenSnapshot, DeploymentError> {
        self.require::<Cluster>(cluster)?;
        let taking = async |_: &Claimed<'_>, installed: &mut K3sCluster<'_>| {
            let taken = installed.members().take_snapshot(cluster.name().as_ref()).await?;
            installed.declaration.details.snapshots = installed.snapshots().await?;
            Ok(taken.into())
        };
        let saving = async |claimed: &Claimed<'_>| claimed.with_cluster(cluster, [], taking).await;
        Box::pin(self.claimed(Scope::write([Address::from(cluster)]), format_args!("save {cluster}"), saving)).await
    }

    pub async fn rotate_cluster(&self, cluster: &Id<{ Kind::Cluster }>, is_applied: bool) -> Result<Rotation, DeploymentError> {
        let (declared, address) = (self.require(cluster)?, Address::from(cluster));
        let rotating = async |claimed: &Claimed<'_>| {
            claimed.record_cluster(cluster, |_, identity| identity.tokens.insert(0, Snapshot::fresh_key().into())).await?;
            let unfinished = |reason| Err(refused(&address, format!("has not changed its token everywhere yet, as {}. Run the command again afterwards", said(&reason))));
            claimed.attend(cluster).await?.or_else(unfinished)
        };
        if is_applied {
            Box::pin(self.claimed(whole(declared), format_args!("rotate {cluster}"), rotating)).await?;
        }
        Ok(Rotation { cluster: cluster.clone(), applied: is_applied })
    }

    pub async fn recover_cluster(&self, cluster: &Id<{ Kind::Cluster }>, snapshot: &str, is_applied: bool) -> Result<reports::Recovery, DeploymentError> {
        let (declared, state) = (self.require(cluster)?, self.state().await?);
        let next = self.installation(cluster, &state).await?.proposal(&state, snapshot).await?;
        let volumes = if is_applied {
            let token = self.accounts.credentials().await?.names.get(token_variable(cluster).as_ref()).cloned();
            let recovering = async |claimed: &Claimed<'_>| claimed.restore_cluster(cluster, snapshot, token).await;
            Box::pin(self.claimed(whole(declared), format_args!("recover {cluster}"), recovering)).await?
        } else {
            Vec::new()
        };
        Ok(reports::Recovery { cluster: cluster.clone(), snapshot: snapshot.to_owned(), next, volumes, applied: is_applied })
    }
}

fn whole(cluster: &Cluster) -> Scope { Scope::write(iter::once(Address::from(&cluster.id)).chain(cluster.members().map(Address::from))) }

impl Claimed<'_> {
    async fn attend(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<Result<(), Reason>, DeploymentError> {
        const UNATTENDED: Duration = Duration::from_mins(30);
        let attending = async |claimed: &Claimed<'_>, installed: &mut K3sCluster<'_>| {
            let settled = installed.converge(claimed, self, None, UNATTENDED).await?;
            if let Ok(snapshots) = installed.snapshots().await {
                let Declaration { details, identity, .. } = &mut installed.declaration;
                details.snapshots = snapshots;
                if settled.is_ok() {
                    identity.forget(details);
                }
            }
            Ok(settled)
        };
        self.with_cluster(cluster, [], attending).await
    }

    async fn restore_cluster(&self, cluster: &Id<{ Kind::Cluster }>, snapshot: &str, token: Option<SecretString>) -> Result<Vec<String>, DeploymentError> {
        const WITHIN: Duration = Duration::from_hours(1);
        let restoring = async |claimed: &Claimed<'_>, installed: &mut K3sCluster<'_>| {
            installed.learn(token)?;
            let snapshot = installed.snapshot(snapshot).await?;
            let settled = match installed.converge(claimed, self, Some(&snapshot), WITHIN).await? {
                Err(Reason::Stateless) => {
                    installed.declaration.details.recovery = None;
                    installed.converge(claimed, self, Some(&snapshot), WITHIN).await?
                }
                settled => settled,
            };
            settled.map_err(|reason| refused(&cluster.into(), format!("is not back yet, as {}. Run the command again afterwards", said(&reason))))?;
            installed.declaration.details.recovery = None;
            Ok(installed.members().volumes().await?.iter().map(ToString::to_string).collect())
        };
        self.with_cluster(cluster, [], restoring).await
    }
}

// --- [ADDRESSES]

impl Operator<'_> {
    fn locate_members(&self, connectivity: &Connectivity<'_>, k3s: &K3s, details: Option<&K3sDetails>) -> Result<BTreeMap<Id<{ Kind::Machine }>, Member>, DeploymentError> {
        let locate = |member: &Id<{ Kind::Machine }>| {
            let own = connectivity.hosts.host(&member.into()).map_or_default(|host| host.addresses.iter().copied().filter(IpAddr::is_ipv4).collect::<Vec<_>>());
            let is_reached = |address: &IpAddr| {
                let mut others = k3s.members().filter(|other| *other != member);
                others.all(|other| connectivity.hosts.between(&other.into(), &member.into()).any(|route| route.to.is_some_and(|to| to.address == Some(*address))))
            };
            let known = details.and_then(|details| details.members.get(member)).map(|known| known.address).filter(|known| own.is_empty() || own.contains(known));
            let machine = self.find::<Machine>(member);
            let dialed = machine.and_then(|machine| if let Reach::Direct(host, _) = machine.reach() { host.to_string().parse::<IpAddr>().ok() } else { None });
            let chosen = known.or_else(|| own.iter().copied().find(is_reached)).or_else(|| own.iter().copied().find(IpAddr::is_global));
            let address = chosen.or(dialed.filter(|dialed| own.contains(dialed)));
            let unlocated = || refused(&member.into(), "has no address at which the other members of its cluster reach it. Give them a network or a mesh in common");
            let reserved = connectivity.placement.reserved.get(member).map_or_default(clusters::reserved);
            Ok((member.clone(), Member { address: address.ok_or_else(unlocated)?, reserved, .. }))
        };
        k3s.members().map(locate).collect()
    }
}

async fn present_address(machine: &zirbana_machine::Machine, former: IpAddr, meshed: Option<IpAddr>) -> Result<Option<IpAddr>, DeploymentError> {
    let interfaces = Interface::observe(machine).await?;
    let assigned = || interfaces.iter().flat_map(|interface| &interface.addresses);
    let own = |address: IpAddr| assigned().any(|assigned| assigned.ip == address);
    let beside = assigned().find(|assigned| assigned.network().contains(&former)).map(|assigned| assigned.ip);
    let global = assigned().map(|assigned| assigned.ip).find(|address| address.is_ipv4() && former.is_global() && address.is_global());
    Ok(Some(former).filter(|former| own(*former)).or(beside).or(meshed.filter(|address| own(*address))).or(global))
}

// --- [RECORDS]

pub(crate) fn member_address(cluster: &Id<{ Kind::Cluster }>, machine: &Name) -> Address { Address::from(cluster).child(Segment::Machine(machine.clone())) }

impl Snapshot {
    fn k3s(&self, cluster: &Address) -> Option<&K3sDetails> { self.outputs::<clusters::Cluster>(cluster)?.k3s.as_ref() }

    fn fenced_nodes(&self, cluster: &Id<{ Kind::Cluster }>, ClusterIdentity { nodes, .. }: &ClusterIdentity) -> BTreeSet<NodeName> {
        let is_fenced = |(machine, node): (&Id<{ Kind::Machine }>, &NodeName)| {
            let (fences, target) = (&self.condition(machine.name()).fences, self.target(machine.name()));
            let is_ended = fences.contains_key(&Address::from(machine)) && (!target.is_lost() || target.is_proven_off);
            (is_ended || fences.contains_key(&member_address(cluster, machine.name()))).then(|| node.clone())
        };
        nodes.iter().filter_map(is_fenced).collect()
    }

    pub(crate) fn node_policies<'state>(&'state self, declared: &'state [Cluster], machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (HostPolicy, BTreeMap<Id<{ Kind::Machine }>, Member>)> {
        let recorded = self.works::<clusters::Cluster>().filter_map(move |(address, _)| Declaration::recorded(self, &Id::try_from(address).ok()?));
        let clusters = declared.iter().filter_map(move |cluster| Some(Declaration::known(self, &cluster.id, cluster.k3s()?))).chain(recorded);
        clusters
            .filter(move |cluster| cluster.details.members.contains_key(machine))
            .filter_map(move |cluster| Some((cluster.topology(None, None).ok()?.policy(cluster.node(machine).ok()?), cluster.details.members)))
    }
}

// --- [FAILURES]

fn said(reason: &Reason) -> String {
    match reason {
        Reason::Stateless => format!("{reason} with `zirbana cluster recover`"),
        reason => reason.to_string(),
    }
}

impl Classified for K3sError {
    fn class(&self) -> FailureClass { self.kind().into() }
}
