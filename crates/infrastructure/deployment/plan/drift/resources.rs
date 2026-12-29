use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use zirbana::machine::{Capacity, assets::Asset};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana::{environment::Environment, names::Name};
use zirbana_accounts::{ObjectReference, Observation, Provider, is_same};
use zirbana_compute::machines::{PowerState, Size};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::ShareKind;
use zirbana_reverse_proxy::traefik::{Proxy, Routes};
use zirbana_virtual_networks::resources::{Network, NetworkRanges, Resource, State};
use zirbana_virtual_networks::topology::{Part, ResourceKey};

use super::workloads;
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::accounts::compute::size;
use crate::changes::comparison::{Difference, Field, Reading, fields};
use crate::changes::{ObservedState, machine_address};
use crate::machines::storage::attachments::{Attached, interface};
use crate::machines::{configuration, storage};
use crate::network::connectivity::openings;
use crate::network::ingress::{declared_routes, dns, edge, recorded_publications, retained_proxy};
use crate::plan::Planner;
use crate::plan::inventory::{Inventory, Reached, each};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

type Evidence = Result<Option<Difference>, DeploymentError>;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(
    planner: &Planner<'_>,
    intent: &Intent,
    (placement, reached): (Option<&Placement>, &Selection),
    inventory: &Inventory,
    machines: &BTreeMap<Name, Reached>,
    state: &Snapshot,
) -> Vec<Evidence> {
    let (named, accounts, project) = (planner.named, &planner.operator.accounts, &planner.operator.project);
    let stated_routes = placement.map_or(intent.routes.as_slice(), |placed| placed.routes.as_slice());
    let whole = planner.is_whole();
    let concerns = |address: &Address| whole || crate::plan::resources::includes_subject(reached, placement.is_some(), (named, stated_routes), &address.clone().into());
    let selected = |route: &&Addressed| whole || route.route.target.declared().is_some_and(|target| reached.role(target) == Some(Role::Included));
    let public =
        stated_routes.iter().filter(selected).filter(|stated| stated.route.visibility == Visibility::Public).map(|stated| (Address::from(Segment::Route(stated.address.fqdn.clone())), Some(stated)));
    let retained_routes = state.standing().filter(|address| whole && address.kind() == Kind::Route).cloned().map(|address| (address, None));
    let routes = retained_routes.chain(public).collect::<BTreeMap<_, _>>();
    let dns_reads = each(routes, planner.bound, async |(address, route)| {
        let Some(host) = address.root().try_as_route_ref() else { return vec![Err(crate::errors::refused(&address, "has no DNS hostname"))] };
        let entrance = route.and_then(|route| match &route.route.edge {
            Some(_) => inventory.tunnels.get(&edge::tunnel_of(&route.address.zone))?.as_ref().map(|tunnel| dns::Entrance::Tunnel(&tunnel.observed.hostname)),
            None => inventory.exposure.as_ref().map(|exposure| dns::Entrance::Addresses(&exposure.public)),
        });
        match dns::observe(named, accounts, state, &address, host, route, entrance).await {
            Ok((difference, unread)) => core::iter::once(Ok(difference)).chain(unread.into_iter().map(|error| Err(DeploymentError::from(error).at(address.clone())))).collect(),
            Err(error) => vec![Err(error.at(address))],
        }
    });
    let proxies = async {
        let published = match recorded_publications(state) {
            Ok(published) => published,
            Err(error) => return vec![Err(error)],
        };
        let by_gateway = published.into_iter().filter(|(owner, publication)| !publication.is_empty() && concerns(owner)).into_group_map_by(|(_, publication)| publication.gateway.name().clone());
        each(by_gateway, planner.bound, async |(machine, publications)| {
            let ingress = machine_address(&machine, Some(Segment::Ingress));
            let Some(docker) = machines.get(&machine).and_then(|host| Some(&host.engine.as_ref()?.0)) else {
                return vec![Err(crate::errors::refused(&ingress, "its Docker engine could not be read"))];
            };
            let retained = match retained_proxy(docker, project).await {
                Ok(retained) => retained,
                Err(error) => return vec![Err(error.at(ingress))],
            };
            let running = retained.as_ref().filter(|(_, stopped)| !stopped).map(|(proxy, _)| proxy);
            let loaded = match OptionFuture::from(running.map(Proxy::loaded)).await.transpose() {
                Ok(loaded) => loaded,
                Err(error) => return vec![Err(DeploymentError::from(error).at(ingress))],
            };
            let desired = match declared_routes(named, state, placement, stated_routes, loaded.as_ref()) {
                Ok(desired) => desired,
                Err(error) => return vec![Err(error.at(ingress))],
            };
            each(publications, planner.bound, async |(owner, publication)| {
                let address = owner.child(Segment::Ingress);
                let release = if owner.kind() == Kind::App { owner.child(Segment::Release) } else { address.clone() };
                if state.record(&release).is_some_and(|record| record.open().is_some()) {
                    return Err(crate::errors::refused(&release, "the ingress handoff is still in progress"));
                }
                let (file, expected) = (&publication.switch.file, &publication.switch.routes);
                let (installed, current) = match running.zip(loaded.as_ref()) {
                    Some((proxy, active)) if proxy.is_current(file, expected, active).await.map_err(|error| DeploymentError::from(error).at(address.clone()))? => (Some(expected.clone()), true),
                    Some((proxy, _)) => (proxy.installed(file).await.map_err(|error| DeploymentError::from(error).at(address.clone()))?, false),
                    None => (None, false),
                };
                let declared = desired.get(&owner).map(serde_json::to_value).transpose()?;
                let baseline = serde_json::to_value(expected)?;
                let served_routes = loaded.as_ref().map(|loaded| loaded.routes(expected, installed.as_ref().unwrap_or(&Routes::default())));
                let active = served_routes.as_ref().map(serde_json::to_value).transpose()?;
                let configuration = |section: &str, live: Option<&Value>| {
                    fields(section, [declared.as_ref(), Some(&baseline), live])
                        .into_iter()
                        .filter_map(|Field { name, declared, recorded, observed }| {
                            let dynamic = name.ends_with(".service") || name.contains(".services.");
                            Field::compared(name, [if dynamic { Reading::Unknown } else { declared }, recorded, observed])
                        })
                        .collect::<Vec<_>>()
                };
                let mut evidence = configuration("configuration", active.as_ref());
                if running.is_some() && installed != served_routes && installed.as_ref() != Some(expected) {
                    evidence.extend(configuration("installed", installed.map(serde_json::to_value).transpose()?.as_ref()));
                }
                let identity = retained.as_ref().map(|(proxy, _)| json!(proxy.host.id));
                evidence.extend(Field::compared("proxy", [Reading::Unknown, json!(publication.proxy).into(), identity.into()]));
                evidence.extend(Field::compared("running", [json!(desired.contains_key(&owner)).into(), json!(true).into(), retained.as_ref().map(|(_, stopped)| json!(!stopped)).into()]));
                let served = loaded.as_ref().is_some_and(|loaded| loaded.serves(file, expected));
                evidence.extend(Field::compared("revisionLoaded", [Reading::Unknown, json!(true).into(), json!(served).into()]));
                evidence.extend(Field::compared("revisionInstalled", [Reading::Unknown, json!(true).into(), known(served.then_some(current))]));
                Ok(Difference::of(address, Some(format!("machine:{machine}/{file}")), evidence))
            })
            .await
        })
        .await
        .into_iter()
        .flatten()
        .collect()
    };
    let services = OptionFuture::from(placement.map(|placement| Box::pin(super::services::read(planner, placement, machines, state, concerns))));
    let upkeep = host_upkeep(planner, (placement, stated_routes), inventory, machines, state, concerns);
    let (answers, proxies, services, upkeep) = tokio::join!(dns_reads, proxies, services, upkeep);
    let evidence = inventory.evidence.iter().map(|(address, evidence)| Ok(Difference::of(address.clone(), None, evidence.iter().cloned())));
    let absent = inventory.absent.iter().filter(|address| standing(state, address).is_some()).map(|address| {
        let absent = Field::compared("resource", [json!(true).into(), json!(true).into(), Reading::Absent]);
        Ok(Difference::of(address.clone(), None, absent))
    });
    answers
        .into_iter()
        .flatten()
        .chain(proxies)
        .chain(services.into_iter().flatten())
        .chain(hosts(named, inventory, machines, state, concerns))
        .chain(upkeep)
        .chain(assets(named, inventory, state))
        .chain(networks(planner, stated_routes, inventory, state))
        .chain(entrances(planner, stated_routes.iter().filter(selected), inventory, state, concerns))
        .chain(evidence)
        .chain(absent)
        .chain(buckets(intent, inventory, state))
        .chain(live(inventory, state))
        .chain(workloads::read(planner, intent, placement, machines, state, concerns))
        .collect()
}

// --- [MACHINES]

fn hosts<'seen>(
    named: &'seen Environment,
    inventory: &'seen Inventory,
    machines: &'seen BTreeMap<Name, Reached>,
    state: &'seen Snapshot,
    concerns: impl Fn(&Address) -> bool,
) -> impl Iterator<Item = Evidence> {
    named.machines.iter().filter(move |machine| concerns(&(&machine.id).into())).flat_map(|machine| {
        let (name, address) = (machine.id.name(), Address::from(&machine.id));
        let report = || {
            let work = standing(state, &address);
            let recorded = work.and_then(|work| work.get("capacity")).map(serde_path_to_error::deserialize::<_, Capacity>).transpose()?;
            let size = |capacity: &Capacity| size(capacity);
            let [declared, recorded] = [size(&machine.capacity), recorded.as_ref().and_then(size)];
            let observed = inventory.machines.get(name).and_then(|reading| reading.server.as_ref());
            let capacities = |profile: Option<&Size>, field: &str| match (profile, field) {
                (Some(Size::Named(flavor)), "size") => json!(flavor.to_ascii_lowercase()).into(),
                (Some(Size::Limits { cpus, .. }), "cpus") => known(*cpus),
                (Some(Size::Limits { memory_bytes, .. }), "memoryBytes") => known(*memory_bytes),
                _ => Reading::Unknown,
            };
            let capacities = observed.into_iter().flat_map(|found| {
                let live = &found.observed;
                ["size", "cpus", "memoryBytes"]
                    .into_iter()
                    .zip([known(live.size.as_deref().filter(|size| !size.is_empty()).map(str::to_ascii_lowercase)), known(live.hardware.vcpus), known(live.hardware.memory_bytes)])
                    .filter_map(|(field, live)| Field::compared(field, [capacities(declared.as_ref(), field), capacities(recorded.as_ref(), field), live]))
            });
            let power = observed.and_then(|seen| {
                Field::compared("running", [
                    json!(true).into(),
                    work.map_or(Reading::Unknown, |_| json!(true).into()),
                    known((seen.observed.power != PowerState::Unknown).then_some(seen.observed.power == PowerState::Running)),
                ])
            });
            let identity = identity(state, &address, observed)?;
            Ok(Difference::of(address.clone(), None, capacities.chain(power).chain(identity)))
        };
        let runtime = || {
            let reached = machines.get(name);
            let seen = inventory.machines.get(name).and_then(|reading| reading.host.as_ref());
            let key = reached.and_then(|reached| reached.connection.host_key().to_openssh().ok());
            let host = Field::compared("hostKey", [Reading::Unknown, known(state.hosts.get(name)), known(key)]);
            let runtime = address.child(Segment::Runtime);
            let installed = state.output::<String>(&runtime, "engine")?;
            let recorded = installed.as_deref().or_else(|| standing(state, &runtime)?.get("engine")?.as_str());
            let engine = Field::compared("engine", [Reading::Unknown, known(recorded), known(seen.and_then(crate::plan::inventory::ssh::Observation::engine))]);
            Ok(Difference::of(runtime, None, host.into_iter().chain(engine)))
        };
        [report(), runtime()].map(|answer: Evidence| answer.map_err(|error| error.at(address.clone())))
    })
}

async fn host_upkeep(
    planner: &Planner<'_>,
    (placement, routes): (Option<&Placement>, &[Addressed]),
    inventory: &Inventory,
    machines: &BTreeMap<Name, Reached>,
    state: &Snapshot,
    concerns: impl Fn(&Address) -> bool,
) -> Vec<Evidence> {
    let named = planner.named;
    let owner = crate::host::ownership::owner(&planner.operator.project);
    let read = each(named.machines.iter().filter(|machine| concerns(&(&machine.id).into())), planner.bound, async |machine| {
        let name = machine.id.name();
        let address = machine_address(name, Some(Segment::Runtime));
        let baseline = standing(state, &address).and_then(|work| work.get("upkeep"));
        let managed = match configuration::managed(state, name) {
            Ok(managed) => managed,
            Err(error) => return vec![Err(error.at(address))],
        };
        let wanted = &machine.upkeep;
        if wanted.is_empty() && !managed.profile && !managed.tracks_firewall() {
            return Vec::new();
        }
        let (recorded, unread) = match baseline.map(serde_path_to_error::deserialize::<_, configuration::Recorded>).transpose() {
            Ok(recorded) => (recorded, None),
            Err(error) => (None, Some(Err(DeploymentError::from(error).at(address.clone())))),
        };
        let Some(connection) = machines.get(name).map(|reached| &reached.connection) else {
            let unavailable = (managed.profile || managed.tracks_firewall() || state.record(&address).is_some())
                .then(|| Err(crate::errors::refused(&address, "its upkeep configuration could not be read without an SSH connection")));
            return unread.into_iter().chain(unavailable).collect();
        };
        let wanted_recorded = configuration::Recorded::new(wanted, None);
        let facts = inventory.machines.get(name).and_then(|reading| reading.host.as_ref());
        let granted = placement.into_iter().flat_map(|placement| openings(placement, &machine.id, &inventory.consumers, &state.services));
        let desired_policy = wanted.firewall.then_some(connection.port()).and_then(|port| configuration::policy(named, machine, routes, granted, (port, facts, inventory)));
        let policy_unread = (wanted.firewall && desired_policy.is_none()).then(|| Err(crate::errors::refused(&address, "host addresses for the firewall policy could not be read")));
        let host = zirbana_machine::Machine::from(connection.clone());
        let (fields, failures) = configuration::observe(&host, owner, &wanted_recorded, recorded.as_ref(), managed, desired_policy).await;
        let failures = failures.into_iter().map(|error| Err(DeploymentError::from(error).at(address.clone())));
        core::iter::once(Ok(Difference::of(address.clone(), None, fields))).chain(unread).chain(policy_unread).chain(failures).collect()
    })
    .await;
    read.into_iter().flatten().collect()
}

fn assets<'seen>(named: &'seen Environment, inventory: &'seen Inventory, state: &'seen Snapshot) -> impl Iterator<Item = Evidence> {
    inventory.assets.iter().map(|(address, observed)| {
        let stated = named.assets().find(|asset| asset.address() == *address);
        let recorded = standing(state, address);
        let previous = storage::details(state, address)?;
        let identity = identity(state, address, observed.as_ref())?;
        let target = stated.and_then(Asset::attachment);
        let destination = target.map(|machine| state.held(&machine.into())).transpose()?.flatten();
        let attached = Attached::recorded(address, state)?;
        let attachments = observed.as_ref().filter(|found| matches!(found.observed, AssetDetails::Disk(_) | AssetDetails::Address(_))).and_then(|found| {
            let baseline = |machine: Option<&str>| json!(machine.into_iter().collect::<BTreeSet<_>>()).into();
            let declared = match (&destination, target) {
                (None, Some(_)) => Reading::Unknown,
                _ => baseline(destination.as_ref().map(|machine| machine.identity.id.as_str())),
            };
            let held = baseline(attached.as_ref().map(|held| held.object.identity.id.as_str()));
            let actual = found.observed.attachments().iter().map(|attachment| &attachment.machine).collect::<BTreeSet<_>>();
            Field::compared("attachedTo", [declared, held, json!(actual).into()])
        });
        let disk = match (stated, previous.as_ref(), observed.as_ref().map(|row| &row.observed)) {
            (Some(Asset::Disk(declared)), previous, Some(AssetDetails::Disk(observed))) => {
                let previous = previous.and_then(|held| match held {
                    AssetDetails::Disk(disk) => Some(disk),
                    _ => None,
                });
                let wanted = declared.kind.as_ref().map(crate::accounts::compute::kind);
                let kinds = [wanted.as_ref(), previous.and_then(|disk| disk.kind.as_ref()), observed.kind.as_ref()];
                let slot = match observed.attached.as_slice() {
                    [] => Reading::Absent,
                    [held] => known(held.interface.as_ref()),
                    _ => Reading::Unknown,
                };
                [
                    Field::compared("bytes", [known(declared.size.map(|size| size.0.get())), known(previous.and_then(|held| held.bytes)), known(observed.bytes)]),
                    Field::compared("kind", kinds.map(|kind| known(kind.map(|kind| &kind.name)))),
                    Field::compared("iops", kinds.map(|kind| known(kind.and_then(|kind| kind.iops)))),
                    Field::compared("throughput", kinds.map(|kind| known(kind.and_then(|kind| kind.throughput)))),
                    Field::compared("slot", [known(stated.filter(|_| target.is_some()).and_then(interface)), known(attached.and_then(|held| held.interface)), slot]),
                ]
            }
            _ => Default::default(),
        };
        let existence = observed.is_none().then(|| Field::compared("resource", [json!(true).into(), recorded.map_or(Reading::Absent, |_| json!(true).into()), Reading::Absent])).flatten();
        let native = previous.as_ref().zip(observed.as_ref()).filter(|(previous, _)| !matches!(previous, AssetDetails::Disk(_))).map_or_else(Vec::new, |(previous, observed)| {
            let [before, now] = [previous, &observed.observed].map(|details| {
                let mut value = json!(details);
                value.pointer_mut("/address/assigned").into_iter().for_each(|assigned| *assigned = Value::Null);
                value
            });
            fields("", [Some(&before), Some(&before), Some(&now)]).into_iter().map(|field| Field { declared: Reading::Unknown, ..field }).collect::<Vec<_>>()
        });
        Ok(Difference::of(address.clone(), None, identity.into_iter().chain(attachments).chain(disk.into_iter().flatten()).chain(existence).chain(native)))
    })
}

// --- [NETWORKS]

fn networks(planner: &Planner<'_>, routes: &[Addressed], inventory: &Inventory, state: &Snapshot) -> Vec<Evidence> {
    let topology = crate::network::Topology { ingress: planner.named.public_ingress(routes), ..planner.operator.topology(planner.named) };
    let parts = match topology.declared_parts() {
        Ok(parts) => parts,
        Err(error) => return vec![Err(error.into())],
    };
    parts
        .into_iter()
        .flat_map(|part| {
            topology.keys(&part.address).into_iter().filter_map(move |key| {
                let seen = inventory.connectivity.get(key.network.as_str())?;
                Some(network_part(planner.named, state, seen, &part, key).map_err(|error| error.at(part.address.clone())))
            })
        })
        .collect()
}

fn network_part(environment: &Environment, state: &Snapshot, seen: &crate::network::Network, part: &crate::network::Declared<'_>, key: ResourceKey) -> Evidence {
    let found = seen.observed.get(&key);
    let address = &part.address;
    let before = standing(state, address);
    let evidence: Vec<Field> = match found.map(|found| &found.observed) {
        Some(Resource::Network(network)) => address_space(network, seen.ranges, &part.work, before)?,
        Some(Resource::Subnet(subnet)) => {
            let ipv6 = Field::compared("ipv6", [known(part.work.get(1)), known(before.and_then(|work| work.get(1))), json!(subnet.assigns_ipv6).into()]);
            ipv6.into_iter().collect()
        }
        Some(Resource::Firewall(firewall)) => {
            let recorded = state.output(address, crate::network::INGRESS)?;
            let access = seen.internet_access.as_ref();
            let wanted = access.map(|access| &access.desired);
            let observed = access.map_or_else(|| json!(firewall.ingress), |access| json!(access.effective(recorded.as_ref())));
            Field::compared("ingress", [known(wanted), known(recorded), observed.into()]).into_iter().collect()
        }
        Some(Resource::NatGateway(gateway)) => {
            let nat_field = |field: &str, actual| {
                let stated = |work: Option<&Value>| known(work.and_then(|work| work.get(field)).filter(|value| !value.is_null() && value.as_array().is_none_or(|list| !list.is_empty())));
                Field::compared(field, [stated(Some(&part.work)), stated(before), actual])
            };
            [nat_field("size", known(gateway.size)), nat_field("addresses", json!(gateway.addresses).into())].into_iter().flatten().collect()
        }
        Some(Resource::RouteTable(table)) => {
            let destinations = table.routes.iter().chain(&table.inherited).filter(|route| route.owned && route.ready).map(|route| route.destination).collect::<BTreeSet<_>>();
            let table_fields = Field::compared("destinations", [part.work.clone().into(), known(before), json!(destinations).into()]);
            let hops = match key.part {
                Part::RouteTable(prefix) => route_hops(environment, state, seen, table, &key.network, prefix),
                _ => Vec::new(),
            };
            table_fields.into_iter().chain(hops).collect()
        }
        Some(Resource::Peering(peer)) => Field::compared("state", [json!(State::Active).into(), known(before.map(|_| State::Active)), json!(peer.state).into()]).into_iter().collect(),
        Some(Resource::IpForwarding(forwarding)) => Field::compared("enabled", [json!(true).into(), known(before.map(|_| true)), json!(forwarding.enabled).into()]).into_iter().collect(),
        None if matches!(key.part, Part::RouteTable(_)) && part.work.as_array().is_some_and(Vec::is_empty) => Vec::new(),
        None => Field::compared("resource", [json!(true).into(), before.map_or(Reading::Absent, |_| json!(true).into()), Reading::Absent]).into_iter().collect(),
    };
    let subject = matches!(key.part, Part::Peering(_) | Part::IpForwarding(_)).then_some(key.network);
    let identity = part.origin.map(|_| identity(state, address, found)).transpose()?.flatten();
    Ok(Difference::of(address.clone(), subject, evidence.into_iter().chain(identity)))
}

fn address_space(network: &Network, ranges: NetworkRanges, declared: &Value, recorded: Option<&Value>) -> Result<Vec<Field>, DeploymentError> {
    let read = |work| serde_path_to_error::deserialize::<_, (BTreeSet<IpNet>, bool, IgnoredAny, IgnoredAny)>(work);
    let wanted = read(declared)?;
    let held = recorded.map(read).transpose()?;
    let matching = held.iter().chain([&wanted]).find(|(prefixes, ipv6, ..)| network.covers(prefixes, *ipv6, ranges));
    let visible = ranges != NetworkRanges::OfSubnets || !network.prefixes.is_empty();
    let prefixes = matching.map_or(&network.prefixes, |(prefixes, ..)| prefixes);
    let ipv6 = matching.map_or_else(|| network.prefixes.iter().any(|prefix| prefix.addr().is_ipv6()), |(_, ipv6, ..)| *ipv6);
    let fields = [
        Field::compared("prefixes", [json!(wanted.0).into(), known(held.as_ref().map(|held| &held.0)), known(visible.then_some(prefixes))]),
        Field::compared("ipv6", [json!(wanted.1).into(), known(held.as_ref().map(|held| held.1)), known(visible.then_some(ipv6))]),
    ];
    Ok(fields.into_iter().flatten().collect())
}

fn route_hops(environment: &Environment, state: &Snapshot, network: &crate::network::Network, table: &zirbana_virtual_networks::resources::RouteTable, name: &str, prefix: IpNet) -> Vec<Field> {
    let routes = |definition: &Environment| {
        let subnet = definition.networks.iter().find(|declared| declared.id.name().as_ref() == name).and_then(|declared| declared.subnets.iter().find(|subnet| subnet.cidr == prefix));
        subnet.into_iter().flat_map(|subnet| &subnet.routes).map(|route| (route.to, route.via.clone())).collect::<BTreeMap<_, _>>()
    };
    let wanted = routes(environment);
    let recorded = state.declared.as_deref().map(routes);
    let marked = |hop: &zirbana_virtual_networks::resources::NextHop| {
        network.observed.iter().find_map(|(key, peer)| {
            let forwarding = peer.observed.try_as_ip_forwarding_ref()?;
            let machine = key.part.try_as_ip_forwarding_ref()?;
            (forwarding.enabled && forwarding.next_hops.contains(hop)).then(|| json!(format!("machine:{machine}")))
        })
    };
    wanted
        .keys()
        .chain(recorded.iter().flat_map(BTreeMap::keys))
        .unique()
        .filter_map(|&destination| {
            let actual = table.at(destination).or_else(|| table.inherited.iter().find(|route| route.destination == destination));
            let observed = actual.and_then(|route| route.next_hop.as_ref()).map(|hop| marked(hop).unwrap_or_else(|| json!(hop))).into();
            let declared = wanted.get(&destination).map(|via| json!(via)).into();
            let recorded = recorded.as_ref().map_or(Reading::Unknown, |recorded| recorded.get(&destination).map(|via| json!(via)).into());
            Field::compared(format!("routes.{destination}.nextHop"), [declared, recorded, observed])
        })
        .collect()
}

fn entrances<'seen>(
    planner: &'seen Planner<'_>,
    stated: impl Iterator<Item = &'seen Addressed>,
    inventory: &'seen Inventory,
    state: &'seen Snapshot,
    concerns: impl Fn(&Address) -> bool + Copy,
) -> impl Iterator<Item = Evidence> {
    let proxy = edge::proxy_origin(&planner.operator.project);
    let declared = stated.filter(|route| route.route.edge.is_some()).map(|route| (edge::tunnel_of(&route.address.zone), route.address.fqdn.to_string())).into_group_map();
    let before = state.declared.as_deref().into_iter().flat_map(|named| {
        named.routes.iter().filter(|route| route.edge.is_some()).filter_map(|route| {
            let held = named.route_address(route).ok().flatten()?;
            Some((edge::tunnel_of(&held.zone), held.fqdn.to_string()))
        })
    });
    let before = before.filter(|(tunnel, host)| planner.is_whole() || declared.get(tunnel).is_some_and(|routes| routes.contains(host))).into_group_map();
    let tunnels = inventory.tunnels.iter().filter(move |(address, _)| concerns(address)).map(move |(address, found)| {
        let identity = identity(state, address, found.as_ref())?;
        let existed = state.held(address)?.is_some();
        let believed = before.get(address).into_iter().flatten();
        let desired = declared.get(address).into_iter().flatten();
        let routes = believed.clone().chain(desired.clone()).unique();
        let observed = found.as_ref().and_then(|tunnel| tunnel.observed.routes.as_ref());
        let fields = routes.filter_map(|route| {
            let present = |entries: &Vec<String>| entries.contains(route).then(|| json!(&proxy));
            let now = observed.map_or(Reading::Unknown, |entries| entries.get(route).map(String::as_str).map(Value::from).into());
            Field::compared(format!("routes.{route}"), [declared.get(address).and_then(present).into(), before.get(address).and_then(present).into(), now])
        });
        let presence = Field::compared("resource", [json!(true).into(), existed.then_some(json!(true)).into(), found.as_ref().map(|_| json!(true)).into()]);
        let ready = found.as_ref().and_then(|found| Field::compared("ready", [json!(true).into(), existed.then_some(json!(true)).into(), json!(found.ready).into()]));
        Ok(Difference::of(address.clone(), None, identity.into_iter().chain(presence).chain(ready).chain(fields)))
    });
    let zones = dns::declared(planner.named).filter(move |(address, ..)| concerns(address)).map(|(address, zone, origin)| {
        let observed = inventory.zones.iter().find(|found| found.observed.serves(zone.id().domain().as_ref()));
        let recorded = zone_record(state, &address, origin, observed.and_then(|found| found.observed.provider))?;
        let identity = recorded
            .as_ref()
            .zip(observed)
            .into_iter()
            .flat_map(|(recorded, found)| {
                [
                    Field::compared("identity", [Reading::Unknown, json!(recorded.identity).into(), json!(found.identity).into()]),
                    Field::compared("account", [Reading::Unknown, known(recorded.account.as_ref()), known(found.observed.account.as_ref())]),
                    Field::compared("provider", [Reading::Unknown, known(recorded.scope.as_ref().map(|scope| &scope.provider)), known(found.observed.provider.map(|provider| provider.to_string()))]),
                ]
            })
            .flatten();
        let ready = observed.and_then(|found| Field::compared("ready", [json!(true).into(), known(recorded.as_ref().map(|_| true)), json!(found.ready).into()]));
        Ok(Difference::of(address, None, identity.into_iter().chain(ready)))
    });
    tunnels.chain(zones)
}

pub(super) fn zone_record(state: &Snapshot, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
    let identifies = |native: &str, id: &str| provider.map_or(native == id, |provider| is_same(provider, native, id));
    match (origin.id(), state.held(address)?) {
        (Some(id), Some(held)) if !identifies(&held.identity.id, id) && !identifies(&held.identity.immutable, id) => state.acquired(address, origin, provider),
        (_, held) => Ok(held),
    }
}

// --- [SERVICES]

fn buckets<'seen>(intent: &'seen Intent, inventory: &'seen Inventory, state: &'seen Snapshot) -> impl Iterator<Item = Evidence> {
    inventory.buckets.iter().map(|evidence| {
        let owner = &evidence.owner;
        let share = intent.resources.instances.iter().flat_map(|instance| &instance.shares).find(|share| &share.owner == owner);
        let policy = share.filter(|share| !matches!(share.origin, Origin::Existing(_))).and_then(|share| if let ShareKind::Bucket(policy) = &share.kind { Some(policy) } else { None });
        let declared = policy.map(serde_json::to_value).transpose()?;
        let recorded = standing(state, owner).and_then(|recorded| recorded.get("settings"));
        let values = |field: &str| [declared.as_ref(), recorded].map(|value| known(value.and_then(|value| value.get(field))));
        let pair = |field, observed| {
            let [wanted, prior] = values(field);
            Field::compared(field, [wanted, prior, observed])
        };
        let found = &evidence.bucket;
        let scope = [declared.as_ref(), recorded];
        let expiration = |work: &Value| {
            let days = work.get("expire").and_then(Value::as_str).and_then(|value| value.parse::<zirbana::quantities::Days>().ok()).map(|days| NonZero::<u32>::from(days.0));
            json!(days.into_iter().collect::<BTreeSet<_>>()).into()
        };
        let [stated, remembered] = scope.map(|scope| scope.map_or(Reading::Unknown, expiration));
        let fields = [
            pair("public", known(found.is_public())),
            pair("origins", known(found.cors.as_ref().ok().map(|_| found.origins()))),
            pair("lock", known(found.object_lock.as_ref().ok().map(Option::is_some))),
            Field::compared("expirationDays", [stated, remembered, known(found.lifecycle.as_ref().ok().map(|_| found.expiration_days()))]),
        ];
        Ok(Difference::of(owner.clone(), Some(evidence.name.clone()), fields.into_iter().flatten()))
    })
}

fn live<'seen>(inventory: &'seen Inventory, state: &'seen Snapshot) -> impl Iterator<Item = Evidence> {
    inventory.live.iter().map(|(address, reading)| {
        let recorded = standing(state, address);
        let fields: Vec<_> = match &reading.status {
            ObservedState::Absent => Field::compared("resource", [json!(true).into(), recorded.map_or(Reading::Absent, |_| json!(true).into()), Reading::Absent]).into_iter().collect(),
            ObservedState::Unread => return Err(crate::errors::refused(address, reading.shown.get("unresolved").and_then(Value::as_str).unwrap_or("could not be read"))),
            ObservedState::Differs(_) | ObservedState::Same => Vec::new(),
        };
        Ok(Difference::of(address.clone(), None, fields.into_iter().chain(reading.evidence.iter().cloned())))
    })
}

// --- [READINGS]

pub(super) fn standing<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Value> { Some(&state.record(address)?.current.as_ref()?.work) }

pub(super) fn known(value: Option<impl Serialize>) -> Reading { value.map_or(Reading::Unknown, |value| json!(value).into()) }

fn identity<T>(state: &Snapshot, address: &Address, live: Option<&Observation<T>>) -> Result<Option<Field>, DeploymentError> {
    let recorded = state.held(address)?;
    Ok(recorded.zip(live).and_then(|(recorded, observed)| Field::compared("identity", [Reading::Unknown, json!(recorded.identity).into(), json!(observed.identity).into()])))
}
