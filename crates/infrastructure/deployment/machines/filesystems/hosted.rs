use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::filesystem::{Server, SharedFilesystem, Source};
use zirbana::names::VariableName;
use zirbana::network::{Provider, Subnet, Vpc};
use zirbana::provider::{ProviderName, aws, azure};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::quotas::Quota;
use zirbana_accounts::{Lookup, ObjectReference, Observation, ProviderError, Supplier, is_same};
use zirbana_costs::prices::Estimate;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources;
use zirbana_volumes::Export;
use zirbana_volumes::filesystems::{self, Connection, MountTargetChange, MountTargetRequest, MountTargets, Redundancy, Request, Throughput};
use zirbana_volumes::offers::{FilesystemOrder, Offer, Offers, Order};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredAction, DesiredChange, acquisition_action};
use crate::errors::refused;
use crate::machines::connections::Connections;
use crate::network::connectivity::Connectivity;
use crate::plan::inventory::each;
use crate::state::volumes::NamedStorage;
use crate::state::work::filesystems::{FilesystemDetails, HostedFilesystem, MountTarget, MountTargetDetails, NetworkReference, Service, SubnetReference};
use crate::state::work::storage::ProviderScope;
use crate::state::work::{Infrastructure, Resource, Settled, Supplied, Work};
use crate::state::{Identities, Snapshot};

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
        let Server::Supplier(scope) = environment.filesystem_server(&filesystem.id)? else { return None };
        let (redundancy, service) = match &filesystem.source {
            Source::Nfs { .. } | Source::NfsExport { .. } => return None,
            Source::AwsEfs(spec) => {
                let throughput = match spec.throughput {
                    aws::Throughput::Bursting => Throughput::Bursting,
                    aws::Throughput::Elastic => Throughput::Elastic,
                    aws::Throughput::Provisioned(rate) => Throughput::Provisioned(rate),
                };
                (if spec.zone.is_some() { Redundancy::Zonal } else { Redundancy::Regional }, Service::Efs { throughput, automatic_backups: spec.automatic_backups })
            }
            Source::AzureFiles(spec) => {
                let redundancy = match spec.redundancy {
                    azure::Redundancy::Local => Redundancy::Zonal,
                    azure::Redundancy::Zone => Redundancy::Regional,
                };
                (redundancy, Service::AzureFiles { resource_group: spec.resource_group.clone(), size: spec.size, iops: spec.iops, throughput: spec.throughput })
            }
            Source::GoogleFilestore(spec) => {
                let region = spec.location.try_as_region_ref().cloned();
                let redundancy = if region.is_some() { Redundancy::Regional } else { Redundancy::Zonal };
                let recorded = state.work(&(&filesystem.id).into()).and_then(Self::work).and_then(Self::joined_network);
                let recorded = recorded.filter(|network| environment.networks.iter().any(|declared| declared.id == **network));
                let mut joined = joined(environment, clients).filter(|(network, _)| matches!(network.provider, Some(Provider::Google(_)))).map(|(network, _)| &network.id);
                let network = spec.network.clone().map(NetworkReference::Existing).or_else(|| recorded.or_else(|| joined.next()).cloned().map(NetworkReference::Declared));
                (redundancy, Service::Filestore { region, size: spec.size, iops: spec.iops, tier: spec.tier.clone(), network, reserved_range: spec.reserved_range.clone() })
            }
        };
        let scope = ProviderScope { credential: scope.credential.cloned(), location: scope.location.into() };
        Some(Self { scope, redundancy, service, origin: filesystem.origin().clone() })
    }

    const fn joined_network(&self) -> Option<&Id<{ Kind::Network }>> {
        if let Service::Filestore { network: Some(NetworkReference::Declared(network)), .. } = &self.service { Some(network) } else { None }
    }

    fn network(&self, identities: Identities<'_>) -> Option<String> {
        match &self.service {
            Service::Filestore { network: Some(NetworkReference::Existing(network)), .. } => Some(network.to_string()),
            Service::Filestore { network: Some(NetworkReference::Declared(network)), .. } => identities.object(&network.into()).map(|object| object.identity.id.clone()),
            Service::Filestore { network: None, .. } | Service::AzureFiles { .. } | Service::Efs { .. } => None,
        }
    }

    fn request<'work>(&'work self, network: Option<&'work str>, found: Option<&'work filesystems::SharedFilesystem>) -> Option<Request<'work>> {
        let network = network.or_else(|| found?.network.as_deref());
        let capacity = |size: &Option<Size>| size.map(|Size(bytes)| bytes).or_else(|| found?.capacity);
        let service = match &self.service {
            Service::AzureFiles { size, iops, throughput, .. } => filesystems::Service::AzureFiles { capacity: capacity(size)?, iops: *iops, throughput_mibps: *throughput },
            Service::Efs { throughput, automatic_backups } => filesystems::Service::Efs { throughput: *throughput, automatic_backups: *automatic_backups },
            Service::Filestore { size, iops, tier, reserved_range, .. } => {
                let connection = if reserved_range.is_some() { Connection::PrivateServiceAccess } else { Connection::DirectPeering };
                filesystems::Service::Filestore { capacity: capacity(size)?, iops: *iops, tier: tier.as_deref(), network: network?, connection, range: reserved_range.as_deref() }
            }
        };
        Some(Request { redundancy: self.redundancy, service })
    }

    fn order<'work>(&'work self, current: Option<&'work Observation<filesystems::SharedFilesystem>>) -> Order<'work> {
        let order = FilesystemOrder { redundancy: self.redundancy, current, .. };
        Order::Filesystem(match &self.service {
            Service::AzureFiles { size, iops, throughput, .. } =>
                FilesystemOrder { capacity: size.map(|Size(bytes)| bytes), iops: *iops, throughput: throughput.map(Throughput::Provisioned), ..order },
            Service::Efs { throughput, automatic_backups } => FilesystemOrder { throughput: Some(*throughput), automatic_backups: *automatic_backups, ..order },
            Service::Filestore { size, iops, tier, .. } => FilesystemOrder { tier: tier.as_deref(), capacity: size.map(|Size(bytes)| bytes), iops: *iops, ..order },
        })
    }
}

// --- [SUPPLIERS]

struct Hosted<'run> {
    address: Address,
    filesystem: &'run SharedFilesystem,
    credential: Option<&'run VariableName>,
    supplier: Arc<dyn Offers>,
}

impl<'run> Hosted<'run> {
    async fn open(address: &Address, environment: &'run Environment, accounts: &Accounts) -> Result<Self, DeploymentError> {
        let address = Address::from(address.root().clone());
        let declared = environment.shared_filesystems.iter().find(|filesystem| Address::from(&filesystem.id) == address);
        let hosted = declared.and_then(|filesystem| if let Server::Supplier(scope) = environment.filesystem_server(&filesystem.id)? { Some((filesystem, scope.credential)) } else { None });
        let (filesystem, credential) = hosted.ok_or_else(|| refused(&address, "is not declared at a supplier"))?;
        let supplier = accounts.filesystems::<dyn Offers>(&filesystem.source, credential, &address).await?;
        Ok(Self { address, filesystem, credential, supplier })
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.address, reason) }

    fn filesystems(&self) -> &dyn Supplier<filesystems::SharedFilesystem> { &*self.supplier }

    fn mount_targets(&self) -> &dyn Supplier<filesystems::MountTarget> { &*self.supplier }

    fn takes_targets(&self) -> bool { self.filesystems().capabilities().mount_targets != MountTargets::Included }

    const fn is_borrowed(&self) -> bool { matches!(self.filesystem.origin(), Origin::Existing(_)) }

    // --- [OBSERVATION]

    async fn find(&self, state: &Snapshot) -> Result<Option<Observation<filesystems::SharedFilesystem>>, DeploymentError> {
        Ok(match (state.object(&self.address), self.filesystem.origin().id()) {
            (Some(object), _) => self.filesystems().recorded(object).await?,
            (None, Some(id)) => self.filesystems().read(Lookup::Id(id)).await?,
            (None, None) => None,
        })
    }

    async fn subnets(&self, accounts: &Accounts) -> Result<BTreeMap<ProviderName, ExistingSubnet>, DeploymentError> {
        let stated = match &self.filesystem.source {
            Source::AwsEfs(spec) => spec.subnets.as_slice(),
            Source::AzureFiles(spec) => spec.subnet.as_slice(),
            Source::Nfs { .. } | Source::NfsExport { .. } | Source::GoogleFilestore(_) => &[],
        };
        let opening = (!stated.is_empty()).then(|| accounts.filesystems::<dyn Networks>(&self.filesystem.source, self.credential, &self.address));
        let Some(networks) = OptionFuture::from(opening).await.transpose()? else { return Ok(BTreeMap::new()) };
        let networks: &dyn Supplier<resources::Subnet> = &*networks;
        let reading = stream::iter(stated).then(async |subnet| {
            let found = networks.read(Lookup::Id(subnet)).await?.ok_or_else(|| self.refuse(format!("names the subnet `{subnet}`, which its supplier does not have")))?;
            let range = found.observed.prefixes.first().copied().ok_or_else(|| self.refuse(format!("names the subnet `{subnet}`, whose range its supplier does not report")))?;
            Ok::<_, DeploymentError>((subnet.clone(), ExistingSubnet { network: found.observed.network, range, zone: found.location.zone.or(found.observed.location) }))
        });
        reading.try_collect().await
    }

    fn absence(&self, state: &Snapshot) -> ResourceObservation {
        let id = state.object(&self.address).map(|object| object.identity.id.as_str()).or_else(|| self.filesystem.origin().id());
        id.map_or_else(|| ObservedState::Absent.into(), |id| ResourceObservation::lost(ObservedState::Unread(format!("{id} is gone at its supplier"))))
    }

    fn observation(&self, found: &Observation<filesystems::SharedFilesystem>, work: &HostedFilesystem, state: &Snapshot) -> ResourceObservation {
        let network = work.network(state.into());
        let comparison = work.request(network.as_deref(), Some(&found.observed)).map_or_default(|request| self.filesystems().compare(found, &request));
        let differing = comparison.differences.iter().map(|difference| difference.field.to_string()).collect::<BTreeSet<_>>();
        let held = state.volumes.named.iter().filter(|(_, volume)| matches!(&volume.storage, NamedStorage::Shared { filesystem, .. } if *filesystem == self.filesystem.id));
        let held = held.map(|(volume, _)| Address::from(volume)).collect_vec();
        let reviewed = match comparison.refusal {
            Some(refusal) if differing.is_empty() => Err(refusal.to_string()),
            Some(_) if self.is_borrowed() => Err(format!("has another {} than declared, which its supplier cannot change. Declare what it has", differing.iter().format(", "))),
            Some(refusal) if held.is_empty() =>
                Err(format!("keeps its {}: {refusal}. It holds no volume, so remove it with `destroy --delete {}`, and `apply` orders another", differing.iter().format(", "), self.address)),
            Some(refusal) => Err(format!(
                "keeps its {}: {refusal}. Declare another filesystem for {}, take volumes with versions there with `volume move` and other files to new volumes with a program that mounts both, and \
                    remove this one then",
                differing.iter().format(", "),
                held.iter().format(", ")
            )),
            None if self.is_borrowed() && !differing.is_empty() => Err(format!("has another {} than declared, and `existing` never changes it. `adopt` takes it over", differing.iter().format(", "))),
            None if self.is_borrowed() && !found.ready => Err("is not ready, and `existing` never changes it. `adopt` takes it over".to_owned()),
            None => {
                let [unrecorded, unready] = [("object", state.object(&self.address).is_none()), ("ready", !found.ready)].map(|(field, is_due)| is_due.then(|| field.to_owned()));
                Ok(differing.into_iter().chain(unrecorded).chain(unready).collect::<BTreeSet<_>>())
            }
        };
        let is_applied = state.work(&self.address).and_then(HostedFilesystem::work) == Some(work);
        let known = |value: &Value| if is_applied { Reading::from(value.clone()) } else { Reading::Unknown };
        let capacity = state.outputs::<HostedFilesystem>(&self.address).and_then(|recorded| recorded.details.capacity);
        let differences = comparison
            .differences
            .iter()
            .filter_map(|difference| Field::compared(difference.field.as_ref(), [Reading::from(difference.desired.clone()), known(&difference.desired), Reading::from(difference.observed.clone())]));
        let recorded = [
            Field::compared("identity", [Reading::Unknown, Reading::known(state.object(&self.address).map(|object| &object.identity)), Reading::known(Some(&found.identity))]),
            Field::compared("capacity", [Reading::Unknown, Reading::known(capacity), Reading::known(found.observed.capacity)]),
        ];
        let fields = differences.chain(recorded.into_iter().flatten()).unique_by(|field| field.name.clone()).collect();
        ResourceObservation { state: reviewed.map_or_else(ObservedState::Unread, ObservedState::from), fields: [(None, fields)].into(), .. }
    }

    fn target_observations(&self, targets: &[Observation<filesystems::MountTarget>], state: &Snapshot) -> impl Iterator<Item = (Address, ResourceObservation)> {
        recorded_targets(&self.address, state).filter_map(move |address| {
            let (object, details) = (state.object(address)?, &state.outputs::<MountTarget>(address)?.details);
            let Some(found) = targets.iter().find(|target| target.identity == object.identity) else {
                return Some((address.clone(), ResourceObservation::lost(ObservedState::Unread(format!("{} is gone at its supplier", object.identity.id)))));
            };
            let stated = state.work(address).and_then(MountTarget::work).and_then(|target| target.security_groups.as_ref()).map(names);
            let groups = || Reading::known(stated.as_ref());
            let fields = [
                Field::compared("address", [Reading::Unknown, Reading::known(Some(details.address)), Reading::known(found.observed.address)]),
                Field::compared("securityGroups", [groups(), groups(), Reading::known(found.observed.security_groups.as_ref())]),
            ];
            let fields = fields.into_iter().flatten().collect_vec();
            let differing = fields.iter().map(|field| field.name.clone()).chain((!found.ready).then(|| "ready".to_owned())).collect::<BTreeSet<_>>();
            Some((address.clone(), ResourceObservation { state: differing.into(), fields: [(None, fields)].into(), .. }))
        })
    }

    // --- [STEPS]

    async fn acquire(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let work = HostedFilesystem::work(&step.change.work).cloned().ok_or_else(|| self.refuse("has no recorded order"))?;
        let (origin, joined) = (self.filesystem.origin(), work.network(Identities::of(state, step)));
        let create = async |step: &mut Step<'_, Infrastructure, DeploymentError>| {
            let request = work.request(joined.as_deref(), None).ok_or_else(|| self.refuse("needs a `size`, and at Google a network, to be ordered"))?;
            Ok(step.create(self.filesystems(), request).await?)
        };
        let (object, found) = state.obtain(self.filesystems(), origin, step, create).await?;
        let observed = found.observed.clone();
        let found = match work.request(joined.as_deref(), Some(&observed)).filter(|_| !self.is_borrowed()) {
            Some(request) => step.change(self.filesystems(), &object, request, None).await?,
            None => found,
        };
        found.ready.ok_or_else(|| self.refuse("is not ready"))?;
        let details = FilesystemDetails { capacity: found.observed.capacity, exports: self.exports(&found).await? };
        Ok(HostedFilesystem::complete(Supplied::new(step.outputs_of::<HostedFilesystem>(), object, origin, details), ()))
    }

    async fn exports(&self, found: &Observation<filesystems::SharedFilesystem>) -> Result<Vec<Export>, DeploymentError> {
        Ok(match self.filesystem.origin() {
            _ if !self.takes_targets() => found.observed.export.iter().cloned().collect(),
            Origin::Create => Vec::new(),
            Origin::Adopt(_) | Origin::Existing(_) => {
                let targets = self.supplier.mount_targets(found).await?;
                targets.iter().filter(|target| target.owner.is_none()).filter_map(|target| found.observed.export_at(target)).collect()
            }
        })
    }

    async fn acquire_target(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = step.change.address.clone();
        let work = MountTarget::work(&step.change.work).cloned().ok_or_else(|| refused(&address, "has no recorded order"))?;
        let takes_groups = self.filesystems().capabilities().mount_targets == MountTargets::PerZone;
        let identities = Identities::of(state, step);
        let id = |part: &Address, object: Option<&ObjectReference>| {
            object.map(|object| object.identity.id.clone()).ok_or_else(|| refused(&address, format!("needs {part}, which has no native identity yet")))
        };
        let filesystem = identities.object(&self.address).cloned().ok_or_else(|| self.refuse("has no native identity yet"))?;
        let (subnet, firewall) = match &work.subnet {
            SubnetReference::Existing(subnet) => (subnet.to_string(), None),
            SubnetReference::Declared { network, cidr } => {
                let [subnet, firewall] = [Segment::Subnet(*cidr), Segment::Ingress].map(|part| Address::from(network).child(part));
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
            Some(security_groups) => step.change(self.mount_targets(), &object, MountTargetChange { security_groups }, None).await?,
            None => target,
        };
        let found = self.filesystems().require(&filesystem).await?;
        let reached = target.observed.address.zip(found.observed.export_at(&target));
        let (ip, export) = reached.ok_or_else(|| refused(&address, "has no address yet at which a machine could mount the filesystem"))?;
        Ok(MountTarget::complete(Supplied::new(step.outputs_of::<MountTarget>(), object, &work.origin, MountTargetDetails { address: ip, export }), ()))
    }
}

// --- [PLACES]

struct Place<'declared> {
    network: Option<&'declared Id<{ Kind::Network }>>,
    zone: Option<&'declared str>,
    range: IpNet,
    subnet: SubnetReference,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn changes(connectivity: &Connectivity<'_>, observed: &BTreeMap<Address, Observed>) -> Vec<DesiredChange> {
    let Connectivity { environment, state, .. } = *connectivity;
    let changes = environment.shared_filesystems.iter().filter_map(|filesystem| {
        let (address, clients) = (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id));
        let work = HostedFilesystem::declared(filesystem, environment, &clients, state)?;
        let observed = observed.get(&address);
        let network = work.joined_network().map(Address::from);
        let targets = targets(filesystem, environment, &clients, observed, state).into_iter().map(|(range, target)| {
            let needed = match &target.subnet {
                SubnetReference::Declared { network, cidr } => [Segment::Subnet(*cidr), Segment::Ingress].map(|part| Address::from(network).child(part)).to_vec(),
                SubnetReference::Existing(_) => Vec::new(),
            };
            let intent = DesiredAction::Supplied(acquisition_action(&target.origin));
            DesiredChange::new(address.child(Segment::Subnet(range)), intent, target.into()).needing([address.clone()]).needing(needed)
        });
        let targets = targets.collect_vec();
        let left = recorded_targets(&address, state).filter(|recorded| observed.is_some() && targets.iter().all(|target| target.address != **recorded));
        let left = left.map(|recorded| DesiredChange::new(recorded.clone(), DesiredAction::Withdrawn, Work::None)).collect_vec();
        let ordered = DesiredChange::new(address.clone(), DesiredAction::Supplied(acquisition_action(filesystem.origin())), work.into()).needing(network);
        Some(iter::once(ordered).chain(targets).chain(left).collect_vec())
    });
    changes.flatten().collect()
}

pub(crate) fn networks<'run>(filesystem: &SharedFilesystem, environment: &'run Environment, state: Option<&Snapshot>) -> Option<Vec<&'run Vpc>> {
    let is_provider: fn(&Provider) -> bool = match &filesystem.source {
        Source::AwsEfs(spec) if spec.origin == Origin::Create && spec.subnets.is_empty() => |provider| matches!(provider, Provider::Aws(_)),
        Source::AzureFiles(spec) if spec.origin == Origin::Create && spec.subnet.is_none() => |provider| matches!(provider, Provider::Azure(_)),
        Source::GoogleFilestore(spec) if spec.origin == Origin::Create && spec.network.is_none() => |provider| matches!(provider, Provider::Google(_)),
        Source::Nfs { .. } | Source::NfsExport { .. } | Source::AwsEfs(_) | Source::AzureFiles(_) | Source::GoogleFilestore(_) => return None,
    };
    let networks = environment.networks.iter().filter(|network| network.provider.as_ref().is_some_and(is_provider)).collect_vec();
    let address = Address::from(&filesystem.id);
    let held = |network: &Vpc| {
        state.is_some_and(|state| {
            let targets = recorded_targets(&address, state).filter_map(|target| state.work(target).and_then(MountTarget::work));
            let mut joined = targets.filter_map(|target| if let SubnetReference::Declared { network, .. } = &target.subnet { Some(network) } else { None });
            state.work(&address).and_then(HostedFilesystem::work).and_then(HostedFilesystem::joined_network) == Some(&network.id) || joined.contains(&network.id)
        })
    };
    let (standing, others): (Vec<_>, Vec<_>) = networks.into_iter().partition(|network| held(network));
    Some(match &filesystem.source {
        Source::AzureFiles(_) => [standing, others].concat(),
        _ if standing.is_empty() => others,
        _ => standing,
    })
}

fn targets(filesystem: &SharedFilesystem, environment: &Environment, clients: &BTreeSet<Id<{ Kind::Machine }>>, observed: Option<&Observed>, state: &Snapshot) -> Vec<(IpNet, MountTarget)> {
    let address = Address::from(&filesystem.id);
    let foreign = observed.into_iter().flat_map(|observed| &observed.targets).filter(|target| target.owner.is_none()).collect_vec();
    let existing = |subnet: &ProviderName| {
        let ExistingSubnet { range, zone, .. } = observed?.subnets.get(subnet)?;
        Some(Place { network: None, zone: zone.as_deref(), range: *range, subnet: SubnetReference::Existing(subnet.clone()) })
    };
    let declared = |is_provider: fn(&Provider) -> bool| {
        let subnets = joined(environment, clients).filter(move |(network, _)| network.provider.as_ref().is_some_and(is_provider));
        let place = |(network, subnet): (&Vpc, &Subnet)| SubnetReference::Declared { network: network.id.clone(), cidr: subnet.cidr };
        subnets.map(|(network, subnet)| Place { network: Some(&network.id), zone: subnet.location.as_deref(), range: subnet.cidr, subnet: place((network, subnet)) }).collect_vec()
    };
    let is_recorded = |place: &Place<'_>| state.record(&address.child(Segment::Subnet(place.range))).is_some_and(|record| !record.is_vacant());
    let (places, security_groups) = match &filesystem.source {
        _ if matches!(filesystem.origin(), Origin::Existing(_)) => (Vec::new(), None),
        Source::Nfs { .. } | Source::NfsExport { .. } | Source::GoogleFilestore(_) => (Vec::new(), None),
        Source::AwsEfs(spec) => {
            let places = match spec.subnets.as_slice() {
                [] => {
                    let places = declared(|provider| matches!(provider, Provider::Aws(_)));
                    let network = places.iter().find(|place| is_recorded(place)).or(places.first()).and_then(|place| place.network);
                    let is_served = |place: &Place<'_>| place.network == network && spec.zone.as_deref().is_none_or(|zone| place.zone == Some(zone));
                    places.into_iter().filter(is_served).collect_vec()
                }
                stated => stated.iter().filter_map(existing).collect_vec(),
            };
            let taken = foreign.iter().flat_map(|target| [&target.location.zone, &target.observed.zone_name]).flatten().map(String::as_str).collect::<BTreeSet<_>>();
            let is_open = |place: &Place<'_>| is_recorded(place) || place.zone.is_none_or(|zone| !taken.contains(zone));
            let groups = (!spec.security_groups.is_empty()).then(|| spec.security_groups.iter().cloned().collect::<BTreeSet<_>>());
            (places.into_iter().filter(is_open).map(|place| (place.zone.map(str::to_owned), place)).collect_vec(), groups)
        }
        Source::AzureFiles(spec) => {
            let places = spec.subnet.as_ref().map_or_else(|| declared(|provider| matches!(provider, Provider::Azure(_))), |subnet| existing(subnet).into_iter().collect());
            let native = |place: &Place<'_>| match (&place.subnet, place.network) {
                (SubnetReference::Existing(subnet), _) => observed?.subnets.get(subnet).map(|subnet| subnet.network.as_str()),
                (SubnetReference::Declared { .. }, network) => state.object(&network?.into()).map(|object| object.identity.id.as_str()),
            };
            let is_taken = |network: &str| foreign.iter().filter_map(|target| target.observed.network.as_deref()).any(|taken| is_same(zirbana_accounts::Provider::Azure, taken, network));
            let is_open = |place: &Place<'_>| is_recorded(place) || native(place).is_none_or(|network| !is_taken(network));
            (places.into_iter().filter(is_open).map(|place| (place.network.map(|network| network.name().to_string()), place)).collect_vec(), None)
        }
    };
    let grouped = grouped::<_, _, Vec<_>>(places.into_iter().map(|(group, place)| (group, [(!is_recorded(&place), place)])));
    let chosen = grouped.into_values().filter_map(|places| places.into_iter().min_by_key(|(is_new, _)| *is_new));
    chosen.map(|(_, Place { range, subnet, .. })| (range, MountTarget { subnet, security_groups: security_groups.clone(), origin: Origin::Create })).collect()
}

fn joined<'environment>(environment: &'environment Environment, clients: &BTreeSet<Id<{ Kind::Machine }>>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
    let subnets = environment.networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
    subnets.filter(|(_, subnet)| subnet.members().any(|member| clients.contains(member)))
}

pub(crate) fn recorded_targets<'state>(filesystem: &Address, state: &'state Snapshot) -> impl Iterator<Item = &'state Address> {
    let is_target = |address: &Address| matches!(address.segments(), [_, Segment::Subnet(_)]) && filesystem.contains(address);
    state.records.iter().filter(move |(address, record)| is_target(address) && !record.is_vacant()).map(|(address, _)| address)
}

fn names(groups: &BTreeSet<ProviderName>) -> BTreeSet<String> { groups.iter().map(ToString::to_string).collect() }

// --- [OBSERVATION]

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &Snapshot,
    bound: NonZero<usize>,
    selected: impl Fn(&Address) -> bool,
    priced: Option<Timestamp>,
) -> Vec<(Address, Result<Reviewed, DeploymentError>)> {
    let hosted = environment.shared_filesystems.iter().filter(|filesystem| matches!(environment.filesystem_server(&filesystem.id), Some(Server::Supplier(_))));
    let hosted = hosted.map(|filesystem| (Address::from(&filesystem.id), filesystem)).filter(|(address, _)| selected(address));
    each(hosted, bound, async |(address, filesystem)| (address, review(filesystem, environment, accounts, state, priced).await)).await
}

async fn review(filesystem: &SharedFilesystem, environment: &Environment, accounts: &Accounts, state: &Snapshot, priced: Option<Timestamp>) -> Result<Reviewed, DeploymentError> {
    let hosted = Hosted::open(&(&filesystem.id).into(), environment, accounts).await?;
    let work = HostedFilesystem::declared(filesystem, environment, &BTreeSet::new(), state).ok_or_else(|| hosted.refuse("is not declared at a supplier"))?;
    let (subnets, found) = tokio::join!(hosted.subnets(accounts), hosted.find(state));
    let (subnets, found) = (subnets?, found?);
    let reading = found.as_ref().filter(|_| hosted.takes_targets()).map(|found| hosted.supplier.mount_targets(found));
    let targets = OptionFuture::from(reading).await.transpose()?.unwrap_or_default();
    let observation = found.as_ref().map_or_else(|| hosted.absence(state), |found| hosted.observation(found, &work, state));
    let is_due = !matches!(observation.state, ObservedState::Current | ObservedState::Unread(_));
    let offer = OptionFuture::from(priced.filter(|_| !hosted.is_borrowed()).map(|at| offer(&*hosted.supplier, work.order(found.as_ref()), is_due, at))).await;
    let (estimate, quotas) = offer.map(|Offer { estimate, quotas }| (estimate, quotas)).unzip();
    let quotas = quotas.filter(|quotas| is_due && (found.is_none() || !quotas.is_empty()));
    let loses_backups = found.as_ref().is_some_and(|found| found.observed.automatic_backups == Some(true)) && matches!(work.service, Service::Efs { automatic_backups: Some(false), .. });
    let parts = iter::once((hosted.address.clone(), observation)).chain(hosted.target_observations(&targets, state)).collect();
    Ok(Reviewed { observed: Observed { found, subnets, targets, supplier: hosted.supplier }, estimate, quotas, loses_backups, parts })
}

pub(crate) async fn target_offers(connectivity: &Connectivity<'_>, observed: &BTreeMap<Address, Observed>, at: Timestamp) -> Vec<(Address, Offer)> {
    let Connectivity { environment, state, .. } = *connectivity;
    let orders = environment.shared_filesystems.iter().filter_map(|filesystem| {
        let (address, clients) = (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id));
        let observed = observed.get(&address)?;
        let targets = targets(filesystem, environment, &clients, Some(observed), state);
        Some(targets.into_iter().map(move |(range, target)| (address.child(Segment::Subnet(range)), target, observed)))
    });
    let reading = stream::iter(orders.flatten().collect_vec()).then(async |(address, target, observed)| {
        let subnet = match &target.subnet {
            SubnetReference::Existing(subnet) => Some(&**subnet),
            SubnetReference::Declared { network, cidr } => state.object(&Address::from(network).child(Segment::Subnet(*cidr))).map(|object| object.identity.id.as_str()),
        };
        let order = Order::MountTarget { subnet, filesystem: observed.found.as_ref() };
        let offer = offer(&*observed.supplier, order, state.object(&address).is_none(), at).await;
        (address, offer)
    });
    reading.collect().await
}

pub(crate) fn open_targets(connectivity: &Connectivity<'_>, observed: &BTreeMap<Address, Observed>) -> Vec<(Address, Address)> {
    let Connectivity { environment, state, .. } = *connectivity;
    let targets = environment.shared_filesystems.iter().flat_map(|filesystem| {
        let address = Address::from(&filesystem.id);
        let targets = targets(filesystem, environment, &connectivity.mounting(&filesystem.id), observed.get(&address), state);
        targets.into_iter().map(move |(range, target)| (address.child(Segment::Subnet(range)), target))
    });
    let open = targets.filter_map(|(address, target)| match target {
        MountTarget { subnet: SubnetReference::Declared { network, .. }, security_groups: None, .. } => Some((address, Address::from(&network))),
        _ => None,
    });
    open.filter(|(address, _)| state.object(address).is_none()).collect()
}

pub(crate) async fn estimate(address: &Address, environment: &Environment, accounts: &Accounts, state: &Snapshot, at: Timestamp) -> Result<Estimate, DeploymentError> {
    let hosted = Hosted::open(address, environment, accounts).await?;
    let work = HostedFilesystem::declared(hosted.filesystem, environment, &BTreeSet::new(), state).ok_or_else(|| hosted.refuse("is not declared at a supplier"))?;
    let found = hosted.find(state).await?;
    let order = match address.segments() {
        [_, Segment::Subnet(_)] => Order::MountTarget { subnet: None, filesystem: found.as_ref() },
        _ => work.order(found.as_ref()),
    };
    Ok(hosted.supplier.estimate(order, at).await?)
}

async fn offer(supplier: &dyn Offers, order: Order<'_>, is_due: bool, at: Timestamp) -> Offer {
    if is_due { supplier.offer(order, at).await } else { Offer { estimate: supplier.estimate(order, at).await.unwrap_or_else(|error| Estimate::unknown(&error)), quotas: Vec::new() } }
}

// --- [STEPS]

pub(crate) async fn perform(connections: &Connections<'_>, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let Connections { environment, operator, .. } = *connections;
    let (address, accounts) = (step.change.address.clone(), operator.supplier_accounts().await?);
    if step.change.action == Action::Remove {
        let (object, supplier) = (state.removable(&address).ok_or_else(|| refused(&address, "has no recorded native identity"))?, recorded(&address, state, accounts).await?);
        match address.segments() {
            [_, Segment::Subnet(_)] => step.remove::<filesystems::MountTarget>(&*supplier, object).await?,
            _ => step.remove::<filesystems::SharedFilesystem>(&*supplier, object).await?,
        }
        return Ok(Outputs::default());
    }
    let hosted = Hosted::open(&address, environment, accounts).await?;
    match address.segments() {
        [_, Segment::Subnet(_)] => hosted.acquire_target(state, step).await,
        _ => hosted.acquire(state, step).await,
    }
}

// --- [REMOVAL]

pub(crate) async fn recorded(address: &Address, state: &Snapshot, accounts: &Accounts) -> Result<Arc<dyn Offers>, DeploymentError> {
    let filesystem = Address::from(address.root().clone());
    let work =
        state.work(&filesystem).or_else(|| Some(&state.lone_order(&filesystem)?.work)).and_then(HostedFilesystem::work).ok_or_else(|| refused(&filesystem, "has no recorded order at a supplier"))?;
    Ok(accounts.recorded_filesystems(work, address).await?)
}

pub(crate) async fn describe(supplier: &dyn Offers, object: Option<&ObjectReference>) -> Result<Option<String>, DeploymentError> {
    let filesystems: &dyn Supplier<filesystems::SharedFilesystem> = supplier;
    let Some(found) = OptionFuture::from(object.map(|object| filesystems.recorded(object))).await.transpose()?.flatten() else { return Ok(None) };
    let snapshots = supplier.snapshots(&found).await?;
    let snapshots = (!snapshots.is_empty()).then(|| format!(" with its snapshots {}", snapshots.iter().map(|snapshot| &snapshot.identity.id).sorted().format(", ")));
    let backups = (found.observed.automatic_backups == Some(true)).then_some(", whose daily backups AWS keeps for up to 35 days after this and charges for");
    Ok(Some(format!("{}{}{}", found.identity.id, snapshots.unwrap_or_default(), backups.unwrap_or_default())))
}

pub(crate) async fn others(filesystem: &Address, state: &Snapshot, accounts: &Accounts) -> Result<BTreeSet<String>, DeploymentError> {
    let supplier = recorded(filesystem, state, accounts).await?;
    let filesystems: &dyn Supplier<filesystems::SharedFilesystem> = &*supplier;
    let object = state.object(filesystem).filter(|_| filesystems.capabilities().mount_targets != MountTargets::Included);
    let Some(found) = OptionFuture::from(object.map(|object| filesystems.recorded(object))).await.transpose()?.flatten() else { return Ok(BTreeSet::new()) };
    let ours = recorded_targets(filesystem, state).filter_map(|target| state.object(target)).map(|object| object.identity.id.as_str()).collect::<BTreeSet<_>>();
    let targets = supplier.mount_targets(&found).await?;
    Ok(targets.iter().filter(|target| !ours.contains(target.identity.id.as_str())).map(|target| format!("mount target {}", target.identity.id)).collect())
}
