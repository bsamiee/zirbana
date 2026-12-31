use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::filesystem::{Server, SharedFilesystem, Source};
use zirbana::network::{Provider, Subnet, Vpc};
use zirbana::provider::{ProviderName, aws, azure, google};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::quotas::Quota;
use zirbana_accounts::{Difference, Lookup, ObjectReference, Observation, ProviderError, Supplier};
use zirbana_costs::prices::Estimate;
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources;
use zirbana_volumes::Export;
use zirbana_volumes::filesystems::{self, ConnectMode, Connection, MountTargetRequest, MountTargets, Redundancy, Request, Throughput};
use zirbana_volumes::offers::{Offer, Offers, Order};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::changes::acquisition_action;
use crate::changes::comparison::{Field, Reading};
use crate::changes::objects::{acquired, review};
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::each;
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::state::work::filesystems::{FilesystemDetails, HostedFilesystem, MountTarget, MountTargetDetails, SubnetReference};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Identities, Snapshot, find_supplied};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATIONS]

#[derive(Debug)]
pub(crate) struct ExistingSubnet {
    pub(crate) network: String,
    pub(crate) range: IpNet,
    zone: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Observed {
    pub(crate) found: Option<Observation<filesystems::SharedFilesystem>>,
    pub(crate) subnets: BTreeMap<ProviderName, ExistingSubnet>,
    pub(crate) targets: Vec<Observation<filesystems::MountTarget>>,
    supplier: Arc<dyn Offers>,
}

pub(crate) struct Reviewed {
    pub(crate) observed: Observed,
    pub(crate) estimate: Option<Estimate>,
    pub(crate) quotas: Option<Vec<Result<Quota, ProviderError>>>,
    pub(crate) loses_backups: bool,
    pub(crate) parts: Vec<(Address, ResourceObservation)>,
}

// --- [WORK]

impl HostedFilesystem {
    fn declared(filesystem: &SharedFilesystem, environment: &Environment, clients: &BTreeSet<Id<{ Kind::Machine }>>, state: &Snapshot) -> Option<Self> {
        let source = match &filesystem.source {
            Source::Nfs { .. } | Source::NfsExport { .. } => return None,
            Source::AwsEfs(spec) => aws::Efs { subnets: Vec::new(), security_groups: Vec::new(), ..spec.clone() }.into(),
            Source::AzureFiles(spec) => azure::Files { subnet: None, ..spec.clone() }.into(),
            Source::GoogleFilestore(_) => filesystem.source.clone(),
        };
        let recorded = || state.work_of::<Self>(&(&filesystem.id).into())?.network.as_ref().filter(|network| environment.networks.iter().any(|declared| declared.id == **network));
        let joined = || joined(&filesystem.source, environment, clients).next().map(|(network, _)| &network.id);
        let joins = matches!(&source, Source::GoogleFilestore(google::Filestore { network: None, .. }));
        Some(Self { source, network: joins.then(|| recorded().or_else(joined)).flatten().cloned() })
    }

    fn network(&self, identities: Identities<'_>) -> Option<String> {
        let stated = if let Source::GoogleFilestore(spec) = &self.source { spec.network.as_ref() } else { None };
        stated.map(ToString::to_string).or_else(|| Some(identities.object(&self.network.as_ref()?.into())?.identity.id.clone()))
    }

    fn request<'work>(&'work self, network: Option<&'work str>) -> Option<Request<'work>> {
        let request = |is_zonal: bool, size: Option<Size>, iops: Option<NonZero<u32>>| {
            let redundancy = if is_zonal { Redundancy::Zonal } else { Redundancy::Regional };
            Request { redundancy, capacity: size.map(|Size(bytes)| bytes), iops, .. }
        };
        Some(match &self.source {
            Source::Nfs { .. } | Source::NfsExport { .. } => return None,
            Source::AwsEfs(spec) => {
                let throughput = match spec.throughput {
                    aws::Throughput::Bursting => Throughput::Bursting,
                    aws::Throughput::Elastic => Throughput::Elastic,
                    aws::Throughput::Provisioned(rate) => Throughput::Provisioned(rate),
                };
                Request { throughput: Some(throughput), automatic_backups: spec.automatic_backups, ..request(spec.zone.is_some(), None, None) }
            }
            Source::AzureFiles(spec) => Request { throughput: spec.throughput.map(Throughput::Provisioned), ..request(spec.redundancy == azure::Redundancy::Local, spec.size, spec.iops) },
            Source::GoogleFilestore(spec) => {
                let mode = if spec.reserved_range.is_some() { ConnectMode::PrivateServiceAccess } else { ConnectMode::DirectPeering };
                let connection = network.map(|network| Connection { network, mode, range: spec.reserved_range.as_deref() });
                Request { tier: spec.tier.as_deref(), connection, ..request(spec.location.try_as_zone_ref().is_some(), spec.size, spec.iops) }
            }
        })
    }
}

// --- [SUPPLIERS]

struct Hosted<'run> {
    address: Address,
    filesystem: &'run SharedFilesystem,
    work: HostedFilesystem,
    supplier: Arc<dyn Offers>,
}

impl<'run> Operator<'run> {
    async fn hosted_filesystem(&self, address: &Address, state: &Snapshot) -> Result<Hosted<'run>, DeploymentError> {
        let address = Address::from(address.root().clone());
        let declared = self.environment.shared_filesystems.iter().find(|filesystem| Address::from(&filesystem.id) == address);
        let hosted = declared.and_then(|filesystem| Some((filesystem, HostedFilesystem::declared(filesystem, self.environment, &BTreeSet::new(), state)?)));
        let (filesystem, work) = hosted.ok_or_else(|| refused(&address, "is not declared at a supplier"))?;
        let supplier = self.accounts.filesystems::<dyn Offers>(&filesystem.source, &address).await?;
        Ok(Hosted { address, filesystem, work, supplier })
    }
}

impl Hosted<'_> {
    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.address, reason) }

    fn filesystems(&self) -> &dyn Supplier<filesystems::SharedFilesystem> { &*self.supplier }

    fn mount_targets(&self) -> &dyn Supplier<filesystems::MountTarget> { &*self.supplier }

    fn takes_targets(&self) -> bool { self.filesystems().capabilities().mount_targets != MountTargets::Included }

    const fn is_borrowed(&self) -> bool { matches!(self.filesystem.source.origin(), Origin::Existing(_)) }

    // --- [OBSERVATION]

    async fn find(&self, state: &Snapshot) -> Result<Option<Observation<filesystems::SharedFilesystem>>, DeploymentError> {
        Ok(find_supplied(self.filesystems(), state.object(&self.address), self.filesystem.source.origin().id()).await?)
    }

    async fn subnets(&self, accounts: &Accounts) -> Result<BTreeMap<ProviderName, ExistingSubnet>, DeploymentError> {
        let stated = match &self.filesystem.source {
            Source::AwsEfs(spec) => spec.subnets.as_slice(),
            Source::AzureFiles(spec) => spec.subnet.as_slice(),
            Source::Nfs { .. } | Source::NfsExport { .. } | Source::GoogleFilestore(_) => &[],
        };
        let opening = (!stated.is_empty()).then(|| accounts.filesystems::<dyn Networks>(&self.filesystem.source, &self.address));
        let Some(networks) = OptionFuture::from(opening).await.transpose()? else { return Ok(BTreeMap::new()) };
        let networks: &dyn Supplier<resources::Subnet> = &*networks;
        let reading = stream::iter(stated).then(async |subnet| {
            let found = networks.read(Lookup::Id(subnet)).await?.ok_or_else(|| self.refuse(format!("names the subnet `{subnet}`, which its supplier does not have")))?;
            let range = found.observed.prefixes.first().copied().ok_or_else(|| self.refuse(format!("names the subnet `{subnet}`, whose range its supplier does not report")))?;
            Ok::<_, DeploymentError>((subnet.clone(), ExistingSubnet { network: found.observed.network, range, zone: found.location.zone.or(found.observed.location) }))
        });
        reading.try_collect().await
    }

    fn observation(&self, found: &Observation<filesystems::SharedFilesystem>, state: &Snapshot) -> ResourceObservation {
        let network = self.work.network(state.into());
        let comparison = self.work.request(network.as_deref()).map_or_default(|request| self.filesystems().compare(found, &request));
        let differing = comparison.differences.iter().map(|difference| difference.field.to_string()).collect::<BTreeSet<_>>();
        let held = state.volumes.named.iter().filter(|(_, volume)| volume.shared().is_some_and(|(filesystem, _)| *filesystem == self.filesystem.id));
        let held = held.map(|(volume, _)| Address::from(volume)).collect_vec();
        let (object, settings) = (state.object(&self.address), differing.iter().format(", "));
        let refusal = comparison.refusal.map(|refusal| match held.as_slice() {
            _ if differing.is_empty() => refusal.to_string(),
            _ if self.is_borrowed() => format!("differs from its declaration in {settings}, which its supplier cannot change. Declare what it has"),
            [] => format!("keeps its {settings}: {refusal}. It holds no volume, so remove it with `destroy --delete {}`, and `apply` orders another", self.address),
            held => format!(
                "keeps its {settings}: {refusal}. Declare another filesystem for {}, take volumes with versions there with `volume move` and other files to new volumes with a program that mounts \
                    both, and remove this one then",
                held.iter().format(", ")
            ),
        });
        let reviewed = refusal.map_or_else(|| review(self.filesystem.source.origin(), object, found, differing.iter().cloned()), Err);
        let is_applied = state.work_of::<HostedFilesystem>(&self.address) == Some(&self.work);
        let capacity = state.outputs::<HostedFilesystem>(&self.address).and_then(|recorded| recorded.details.capacity);
        let differences = comparison
            .differences
            .iter()
            .filter_map(|Difference { field, desired, observed }| Field::compared(&**field, [desired.clone().into(), Reading::known(is_applied.then_some(desired)), observed.clone().into()]));
        let recorded = [Field::of("identity", (), object.map(|object| &object.identity), &found.identity), Field::of("capacity", (), capacity, found.observed.capacity)];
        ResourceObservation::from(reviewed).with_fields(differences.chain(recorded.into_iter().flatten()).unique_by(|field| field.name.clone()))
    }

    fn target_observations(&self, targets: &[Observation<filesystems::MountTarget>], state: &Snapshot) -> impl Iterator<Item = (Address, ResourceObservation)> {
        state.mount_targets(&self.address).filter_map(move |address| {
            let (object, details) = (state.object(address)?, &state.outputs::<MountTarget>(address)?.details);
            let observation = match targets.iter().find(|target| target.identity == object.identity) {
                None => ResourceObservation::absent(Some(object), None),
                Some(found) => {
                    let groups = state.work_of::<MountTarget>(address).and_then(|target| target.security_groups.as_ref());
                    let fields = [
                        Field::of("address", (), details.address, found.observed.address),
                        Field::of("securityGroups", groups, groups, &found.observed.security_groups),
                        Field::of("ready", true, true, found.is_ready()),
                    ];
                    ResourceObservation::compared(fields.into_iter().flatten())
                }
            };
            Some((address.clone(), observation))
        })
    }

    // --- [STEPS]

    async fn acquire(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let work = step.change.work_of::<HostedFilesystem>().cloned().ok_or_else(|| self.refuse("has no recorded order"))?;
        let joined = work.network(Identities::of(state, step));
        let request = work.request(joined.as_deref()).ok_or_else(|| self.refuse("is not declared at a supplier"))?;
        let create = async |step: &mut Step<'_, Infrastructure, DeploymentError>| Ok(step.create(self.filesystems(), request).await?);
        let (object, found) = state.obtain(self.filesystems(), self.filesystem.source.origin(), step, create).await?;
        let found = if self.is_borrowed() { found } else { step.change(self.filesystems(), &object, request, None).await? };
        found.is_ready().ok_or_else(|| self.refuse("is not ready"))?;
        let details = FilesystemDetails { capacity: found.observed.capacity, exports: self.exports(&found).await? };
        Ok(acquired::<HostedFilesystem, _>(step, object, self.filesystem.source.origin(), details))
    }

    async fn exports(&self, found: &Observation<filesystems::SharedFilesystem>) -> Result<Vec<Export>, DeploymentError> {
        Ok(match self.filesystem.source.origin() {
            _ if !self.takes_targets() => found.observed.export.iter().cloned().collect(),
            Origin::Create => Vec::new(),
            Origin::Adopt { .. } | Origin::Existing(_) => {
                let targets = self.supplier.mount_targets(found).await?;
                targets.iter().filter(|target| target.owner.is_none()).filter_map(|target| found.observed.export_at(target)).collect()
            }
        })
    }

    async fn acquire_target(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = step.change.address.clone();
        let work = step.change.work_of::<MountTarget>().cloned().ok_or_else(|| refused(&address, "has no recorded order"))?;
        let takes_groups = self.filesystems().capabilities().mount_targets == MountTargets::PerZone;
        let identities = Identities::of(state, step);
        let id = |part: &Address, object: Option<&ObjectReference>| {
            object.map(|object| object.identity.id.clone()).ok_or_else(|| refused(&address, format!("needs {part}, which has no native identity yet")))
        };
        let filesystem = identities.object(&self.address).cloned().ok_or_else(|| self.refuse("has no native identity yet"))?;
        let (subnet, firewall) = match &work.subnet {
            SubnetReference::Existing(subnet) => (subnet.to_string(), None),
            SubnetReference::Declared { network, cidr } => {
                let [subnet, firewall] = network_parts(network, cidr);
                let is_protected = takes_groups && work.security_groups.is_none();
                (id(&subnet, identities.object(&subnet))?, is_protected.then(|| id(&firewall, identities.current(&firewall))).transpose()?)
            }
        };
        let groups = work.security_groups.as_ref().map(names).or_else(|| firewall.map(|firewall| [firewall].into()));
        let found = self.filesystems().require(&filesystem).await?;
        let request = MountTargetRequest { filesystem: &found, subnet: &subnet, security_groups: groups.as_ref() };
        let create = async |step: &mut Step<'_, Infrastructure, DeploymentError>| Ok(step.create(self.mount_targets(), request).await?);
        let (object, target) = state.obtain(self.mount_targets(), &work.origin, step, create).await?;
        let target = match groups.as_ref().filter(|_| takes_groups) {
            Some(groups) => step.change(self.mount_targets(), &object, groups, None).await?,
            None => target,
        };
        let found = self.filesystems().require(&filesystem).await?;
        let reached = target.observed.address.zip(found.observed.export_at(&target));
        let (ip, export) = reached.ok_or_else(|| refused(&address, "has no address yet at which a machine could mount the filesystem"))?;
        Ok(acquired::<MountTarget, _>(step, object, &work.origin, MountTargetDetails { address: ip, export }))
    }
}

// --- [PLACES]

struct Place {
    range: IpNet,
    subnet: SubnetReference,
    slot: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn changes(connectivity: &Connectivity<'_>, observed: &BTreeMap<Address, Observed>) -> Vec<Desired<Infrastructure>> {
    let (environment, state) = (connectivity.environment, connectivity.state);
    let changes = environment.shared_filesystems.iter().filter_map(|filesystem| {
        let address = Address::from(&filesystem.id);
        let work = HostedFilesystem::declared(filesystem, environment, &connectivity.mounting(&filesystem.id), state)?;
        let (observed, network) = (observed.get(&address), work.network.as_ref().map(Address::from));
        let targets = targets(connectivity, filesystem, observed).into_iter().map(|(part, target)| {
            let needed = if let SubnetReference::Declared { network, cidr } = &target.subnet { Some(network_parts(network, cidr)) } else { None };
            let first = acquisition_action(&target.origin);
            Desired::supplied(part, first, target.into()).needing([address.clone()]).needing(needed.into_iter().flatten())
        });
        let targets = targets.collect_vec();
        let left = state.mount_targets(&address).filter(|recorded| observed.is_some() && targets.iter().all(|target| target.address != **recorded));
        let left = left.map(|recorded| Desired::withdrawn(recorded.clone())).collect_vec();
        let ordered = Desired::supplied(address, acquisition_action(filesystem.source.origin()), work.into()).needing(network);
        Some(iter::once(ordered).chain(targets).chain(left))
    });
    changes.flatten().collect()
}

pub(crate) fn networks<'run>(filesystem: &SharedFilesystem, environment: &'run Environment, state: Option<&Snapshot>) -> Option<Vec<&'run Vpc>> {
    let networks = candidates(&filesystem.source, environment).filter(|_| *filesystem.source.origin() == Origin::Create)?;
    let address = Address::from(&filesystem.id);
    let recorded = state.into_iter().flat_map(|state| {
        let targets = state.mount_targets(&address).filter_map(|target| state.work_of::<MountTarget>(target));
        let joined = targets.filter_map(|target| if let SubnetReference::Declared { network, .. } = &target.subnet { Some(network) } else { None });
        joined.chain(state.work_of::<HostedFilesystem>(&address).and_then(|work| work.network.as_ref()))
    });
    let recorded = recorded.collect::<BTreeSet<_>>();
    let (joined, others): (Vec<_>, Vec<_>) = networks.partition(|network| recorded.contains(&network.id));
    Some(match &filesystem.source {
        Source::AzureFiles(_) => [joined, others].concat(),
        _ if joined.is_empty() => others,
        _ => joined,
    })
}

fn candidates<'environment>(source: &Source, environment: &'environment Environment) -> Option<impl Iterator<Item = &'environment Vpc> + use<'environment>> {
    let is_provider: fn(&Provider) -> bool = match source {
        Source::AwsEfs(spec) if spec.subnets.is_empty() => |provider| matches!(provider, Provider::Aws(_)),
        Source::AzureFiles(spec) if spec.subnet.is_none() => |provider| matches!(provider, Provider::Azure(_)),
        Source::GoogleFilestore(spec) if spec.network.is_none() => |provider| matches!(provider, Provider::Google(_)),
        Source::Nfs { .. } | Source::NfsExport { .. } | Source::AwsEfs(_) | Source::AzureFiles(_) | Source::GoogleFilestore(_) => return None,
    };
    Some(environment.networks.iter().filter(move |network| network.provider.as_ref().is_some_and(is_provider)))
}

fn joined<'environment>(source: &Source, environment: &'environment Environment, clients: &BTreeSet<Id<{ Kind::Machine }>>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
    let subnets = candidates(source, environment).into_iter().flatten().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
    subnets.filter(|(_, subnet)| subnet.members().any(|member| clients.contains(member)))
}

fn network_parts(network: &Id<{ Kind::Network }>, range: &IpNet) -> [Address; 2] { [StepKind::Subnet(network.name(), range), StepKind::Firewall(network.name())].map(Address::from) }

// --- [MOUNT_TARGETS]

fn mount_targets<'plan>(connectivity: &'plan Connectivity<'_>, observed: &'plan BTreeMap<Address, Observed>) -> impl Iterator<Item = (Address, MountTarget, Option<&'plan Observed>)> {
    connectivity.environment.shared_filesystems.iter().flat_map(move |filesystem| {
        let observed = observed.get(&Address::from(&filesystem.id));
        targets(connectivity, filesystem, observed).into_iter().map(move |(address, target)| (address, target, observed))
    })
}

fn targets(connectivity: &Connectivity<'_>, filesystem: &SharedFilesystem, observed: Option<&Observed>) -> Vec<(Address, MountTarget)> {
    let (environment, state) = (connectivity.environment, connectivity.state);
    let (is_zonal, stated, zone, groups) = match &filesystem.source {
        Source::AwsEfs(spec) if !matches!(spec.origin, Origin::Existing(_)) => (true, spec.subnets.as_slice(), spec.zone.as_deref(), spec.security_groups.as_slice()),
        Source::AzureFiles(spec) if !matches!(spec.origin, Origin::Existing(_)) => (false, spec.subnet.as_slice(), None, [].as_slice()),
        Source::Nfs { .. } | Source::NfsExport { .. } | Source::AwsEfs(_) | Source::AzureFiles(_) | Source::GoogleFilestore(_) => return Vec::new(),
    };
    let part = |range: &IpNet| Address::from(StepKind::MountTarget(filesystem.id.name(), range));
    let is_recorded = |range: &IpNet| state.record(&part(range)).is_some_and(|record| !record.is_vacant());
    let existing = stated.iter().filter_map(|subnet| {
        let ExistingSubnet { network, range, zone } = observed?.subnets.get(subnet)?;
        Some(Place { range: *range, subnet: SubnetReference::Existing(subnet.clone()), slot: if is_zonal { zone.clone() } else { Some(network.clone()) } })
    });
    let clients = connectivity.mounting(&filesystem.id);
    let joined = joined(&filesystem.source, environment, &clients).collect_vec();
    let network = joined.iter().find(|(_, subnet)| is_recorded(&subnet.cidr)).or(joined.first()).map(|(network, _)| &network.id);
    let is_served = |(joined, subnet): &(&Vpc, &Subnet)| !is_zonal || Some(&joined.id) == network && zone.is_none_or(|zone| subnet.location.as_deref() == Some(zone));
    let native = |network: &Id<{ Kind::Network }>| state.object(&network.into()).map_or_else(|| network.name().to_string(), |object| object.identity.id.clone());
    let declared = joined.iter().copied().filter(is_served).map(|(network, subnet)| Place {
        range: subnet.cidr,
        subnet: SubnetReference::Declared { network: network.id.clone(), cidr: subnet.cidr },
        slot: if is_zonal { subnet.location.as_ref().map(ToString::to_string) } else { Some(native(&network.id)) },
    });
    let foreign = observed.into_iter().flat_map(|observed| &observed.targets).filter(|target| target.owner.is_none());
    let taken = foreign.flat_map(|target| [&target.location.zone, &target.observed.zone_name, &target.observed.network]).flatten().collect_vec();
    let is_open = |place: &Place| is_recorded(&place.range) || place.slot.as_ref().is_none_or(|slot| !taken.iter().any(|taken| taken.eq_ignore_ascii_case(slot)));
    let open = existing.chain(declared).filter(is_open).map(|place| (place.slot.clone(), [place]));
    let chosen = grouped::<_, _, Vec<_>>(open).into_values().filter_map(|places| places.into_iter().min_by_key(|place| !is_recorded(&place.range)));
    let security_groups = (!groups.is_empty()).then(|| groups.iter().cloned().collect::<BTreeSet<_>>());
    chosen.map(|Place { range, subnet, .. }| (part(&range), MountTarget { subnet, security_groups: security_groups.clone(), origin: Origin::Create })).collect()
}

impl Snapshot {
    pub(crate) fn mount_targets(&self, filesystem: &Address) -> impl Iterator<Item = &Address> {
        let is_target = |address: &Address| matches!(address.segments(), [_, Segment::Subnet(_)]) && filesystem.contains(address);
        self.records.iter().filter(move |(address, record)| is_target(address) && !record.is_vacant()).map(|(address, _)| address)
    }
}

fn names(groups: &BTreeSet<ProviderName>) -> BTreeSet<String> { groups.iter().map(ToString::to_string).collect() }

// --- [OBSERVATION]

impl Operator<'_> {
    pub(crate) async fn observe_shared_filesystems(&self, state: &Snapshot, selected: impl Fn(&Address) -> bool, priced: Option<Timestamp>) -> Vec<(Address, Result<Reviewed, DeploymentError>)> {
        let environment = self.environment;
        let hosted = environment.shared_filesystems.iter().filter(|filesystem| matches!(environment.filesystem_server(&filesystem.id), Some(Server::Supplier(_))));
        let hosted = hosted.map(|filesystem| (Address::from(&filesystem.id), filesystem)).filter(|(address, _)| selected(address));
        each(hosted, self.run.parallel, async |(address, filesystem)| (address, self.review_filesystem(filesystem, state, priced).await)).await
    }

    async fn review_filesystem(&self, filesystem: &SharedFilesystem, state: &Snapshot, priced: Option<Timestamp>) -> Result<Reviewed, DeploymentError> {
        let hosted = self.hosted_filesystem(&(&filesystem.id).into(), state).await?;
        let (subnets, found) = tokio::join!(hosted.subnets(&self.accounts), hosted.find(state));
        let (subnets, found) = (subnets?, found?);
        let reading = found.as_ref().filter(|_| hosted.takes_targets()).map(|found| hosted.supplier.mount_targets(found));
        let targets = OptionFuture::from(reading).await.transpose()?.unwrap_or_default();
        let observation = found.as_ref().map_or_else(|| ResourceObservation::absent(state.object(&hosted.address), filesystem.source.origin().id()), |found| hosted.observation(found, state));
        let is_due = !matches!(observation.state, ObservedState::Current | ObservedState::Unread(_));
        let order = hosted.work.request(None).filter(|_| !hosted.is_borrowed()).map(|request| Order::Filesystem { request, current: found.as_ref() });
        let offer = OptionFuture::from(priced.zip(order).map(|(at, order)| offer(&*hosted.supplier, order, is_due, at))).await;
        let (estimate, quotas) = offer.map(|Offer { estimate, quotas }| (estimate, quotas)).unzip();
        let quotas = quotas.filter(|quotas| is_due && (found.is_none() || !quotas.is_empty()));
        let loses_backups =
            found.as_ref().is_some_and(|found| found.observed.automatic_backups == Some(true)) && matches!(&filesystem.source, Source::AwsEfs(aws::Efs { automatic_backups: Some(false), .. }));
        let parts = iter::once((hosted.address.clone(), observation)).chain(hosted.target_observations(&targets, state)).collect();
        Ok(Reviewed { observed: Observed { found, subnets, targets, supplier: hosted.supplier }, estimate, quotas, loses_backups, parts })
    }

    pub(crate) async fn estimate_filesystem(&self, address: &Address, state: &Snapshot, at: Timestamp) -> Result<Estimate, DeploymentError> {
        let hosted = self.hosted_filesystem(address, state).await?;
        let found = hosted.find(state).await?;
        let order = match StepKind::of(address) {
            Some(StepKind::MountTarget(..)) => Order::MountTarget { subnet: None, filesystem: found.as_ref() },
            _ => Order::Filesystem { request: hosted.work.request(None).ok_or_else(|| hosted.refuse("is not declared at a supplier"))?, current: found.as_ref() },
        };
        Ok(hosted.supplier.estimate(order, at).await?)
    }
}

pub(crate) async fn target_offers(connectivity: &Connectivity<'_>, observed: &BTreeMap<Address, Observed>, at: Timestamp) -> Vec<(Address, Offer)> {
    let orders = mount_targets(connectivity, observed).filter_map(|(address, target, observed)| Some((address, target.subnet, observed?)));
    let reading = stream::iter(orders.collect_vec()).then(async |(address, subnet, observed)| {
        let subnet = match &subnet {
            SubnetReference::Existing(subnet) => Some(&**subnet),
            SubnetReference::Declared { network, cidr } => connectivity.state.object(&StepKind::Subnet(network.name(), cidr).into()).map(|object| object.identity.id.as_str()),
        };
        let order = Order::MountTarget { subnet, filesystem: observed.found.as_ref() };
        let offer = offer(&*observed.supplier, order, connectivity.state.object(&address).is_none(), at).await;
        (address, offer)
    });
    reading.collect().await
}

pub(crate) fn open_targets(connectivity: &Connectivity<'_>, observed: &BTreeMap<Address, Observed>) -> Vec<(Address, Address)> {
    let open = mount_targets(connectivity, observed).filter_map(|(address, target, _)| match target {
        MountTarget { subnet: SubnetReference::Declared { network, .. }, security_groups: None, .. } => Some((address, Address::from(&network))),
        MountTarget { .. } => None,
    });
    open.filter(|(address, _)| connectivity.state.object(address).is_none()).collect()
}

async fn offer(supplier: &dyn Offers, order: Order<'_>, is_due: bool, at: Timestamp) -> Offer {
    if is_due { supplier.offer(order, at).await } else { Offer { estimate: supplier.estimate(order, at).await.unwrap_or_else(|error| Estimate::unknown(&error)), quotas: Vec::new() } }
}

// --- [STEPS]

impl Operator<'_> {
    pub(crate) async fn change_shared_filesystem(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let is_target = matches!(StepKind::of(address), Some(StepKind::MountTarget(..)));
        if step.change.action != Action::Remove {
            let hosted = self.hosted_filesystem(address, state).await?;
            return if is_target { hosted.acquire_target(state, step).await } else { hosted.acquire(state, step).await };
        }
        let object = state.removable(address).ok_or_else(|| refused(address, "has no recorded native identity"))?;
        let supplier = self.recorded_filesystem(address, state).await?;
        if is_target {
            step.remove::<filesystems::MountTarget>(&*supplier, object).await?;
        } else {
            step.remove::<filesystems::SharedFilesystem>(&*supplier, object).await?;
        }
        Ok(Outputs::default())
    }
}

// --- [REMOVAL]

impl Operator<'_> {
    pub(crate) async fn recorded_filesystem(&self, address: &Address, state: &Snapshot) -> Result<Arc<dyn Offers>, DeploymentError> {
        let filesystem = Address::from(address.root().clone());
        let work = state
            .work(&filesystem)
            .or_else(|| Some(&state.lone_order(&filesystem)?.work))
            .and_then(Work::of::<HostedFilesystem>)
            .ok_or_else(|| refused(&filesystem, "has no recorded order at a supplier"))?;
        Ok(self.accounts.filesystems(&work.source, address).await?)
    }

    pub(crate) async fn other_mount_targets(&self, filesystem: &Address, state: &Snapshot) -> Result<BTreeSet<String>, DeploymentError> {
        let supplier = self.recorded_filesystem(filesystem, state).await?;
        let filesystems: &dyn Supplier<filesystems::SharedFilesystem> = &*supplier;
        let object = state.object(filesystem).filter(|_| filesystems.capabilities().mount_targets != MountTargets::Included);
        let Some(found) = OptionFuture::from(object.map(|object| filesystems.recorded(object))).await.transpose()?.flatten() else { return Ok(BTreeSet::new()) };
        let ours = state.mount_targets(filesystem).filter_map(|target| state.object(target)).map(|object| object.identity.id.as_str()).collect::<BTreeSet<_>>();
        let targets = supplier.mount_targets(&found).await?;
        Ok(targets.iter().filter(|target| !ours.contains(target.identity.id.as_str())).map(|target| format!("mount target {}", target.identity.id)).collect())
    }
}

pub(crate) async fn describe(supplier: &dyn Offers, object: &ObjectReference) -> Result<Option<String>, DeploymentError> {
    let filesystems: &dyn Supplier<filesystems::SharedFilesystem> = supplier;
    let Some(found) = filesystems.recorded(object).await? else { return Ok(None) };
    let snapshots = supplier.snapshots(&found).await?;
    let snapshots = (!snapshots.is_empty()).then(|| format!(" with its snapshots {}", snapshots.iter().map(|snapshot| &snapshot.identity.id).sorted().format(", ")));
    let backups = (found.observed.automatic_backups == Some(true)).then_some(", whose daily backups AWS keeps for up to 35 days after this and charges for");
    Ok(Some(format!("{}{}{}", found.identity.id, snapshots.unwrap_or_default(), backups.unwrap_or_default())))
}
