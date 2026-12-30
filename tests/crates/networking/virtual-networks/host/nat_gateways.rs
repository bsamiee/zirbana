use core::{iter, mem::discriminant, net::Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use aws_sdk_ec2::{Client, types::DomainType, types::Subnet};
use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{StatusCode, Url, header::CONTENT_LENGTH};
use uuid::Uuid;
use zirbana_accounts::Refusal;
use zirbana_accounts_tests::{Bytes, Cloud, Loss, Moto, Outcome, Reply, Request, converges, keeps_the_contract, online, reply, swept};
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, Ipv6Access, NatGateway, NatGatewayRequest, NextHop, Protocol, TimeoutSeconds};
use zirbana_virtual_networks::topology::{Goal, NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec, Topology};

use super::{RECONCILE_TIMEOUT, ec2::account_at};
use crate::groups::{Records, advance};

// --- [FIXTURES] ------------------------------------------------------------------------

const ZONE: &str = "us-west-2a";

const CONSTRAINED_ZONE: &str = "us-west-2d";

const NOT_AVAILABLE: &str = "<Response><Errors><Error><Code>NotAvailableInZone</Code><Message>Nat Gateway is not available in this availability zone</Message></Error></Errors></Response>";

#[derive(Debug)]
struct Regional {
    moto: Moto,
    address: String,
    gateways: Mutex<BTreeSet<String>>,
}

impl Regional {
    fn new() -> Outcome<Self> {
        let address = Service::moto()?.url();
        Ok(Self { moto: Moto::ec2(address.clone()), address, gateways: Mutex::default() })
    }

    async fn placed(&self, form: &str) -> Outcome<(Bytes, bool)> {
        let mut url = Url::parse(&format!("http://moto/?{form}"))?;
        let stated = url.query_pairs().into_owned().collect_vec();
        let value = |name: &str| stated.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).ok_or_else(|| format!("the order states no {name}"));
        stated
            .iter()
            .all(|(key, _)| !["AvailabilityZoneAddress.2.", "AvailabilityZoneAddress.1.AllocationId.2", "SecondaryAllocationId."].iter().any(|other| key.starts_with(other)))
            .ok_or("this stand-in holds one address in one zone")?;
        let is_regional = value("AvailabilityMode").is_ok_and(|mode| mode == "regional");
        let zone = value("AvailabilityZoneAddress.1.AvailabilityZone").or_else(|_| value("AvailabilityZoneAddress.1.AvailabilityZoneId"));
        let (network, subnet) = (value("VpcId"), value("SubnetId"));
        let is_there = |held: &&Subnet| match &subnet {
            Ok(subnet) => held.subnet_id() == Some(subnet.as_str()),
            Err(_) => held.vpc_id() == network.as_deref().ok() && [held.availability_zone(), held.availability_zone_id()].contains(&zone.as_deref().ok()),
        };
        let subnets = Client::new(account_at(&self.address).await.config()).describe_subnets().send().await?;
        let held = subnets.subnets().iter().find(is_there).ok_or_else(|| format!("no subnet holds a gateway of {form}"))?;
        (held.availability_zone() != Some(CONSTRAINED_ZONE)).ok_or(NOT_AVAILABLE)?;
        let subnet = held.subnet_id().ok_or("the subnet has no ID")?.to_owned();
        let address = value("AllocationId").or_else(|_| value("AvailabilityZoneAddress.1.AllocationId.1"))?;
        let is_place = |key: &str| ["AllocationId", "AvailabilityMode", "SubnetId", "VpcId"].contains(&key) || key.starts_with("AvailabilityZoneAddress.");
        let kept = stated.iter().filter(|(key, _)| !is_place(key)).cloned().chain([("SubnetId".to_owned(), subnet), ("AllocationId".to_owned(), address)]);
        url.query_pairs_mut().clear().extend_pairs(kept);
        Ok((url.query().unwrap_or_default().to_owned().into(), is_regional))
    }

    fn shown(&self, xml: &str) -> String {
        let regional = self.gateways.lock();
        let (mut parts, gateways) = (xml.split("<subnetId>"), gateway_ids(xml));
        let head = parts.next().unwrap_or_default().to_owned();
        let shown = parts.zip(gateways).map(|(part, gateway)| match part.split_once("</subnetId>") {
            Some((_, rest)) if regional.contains(gateway) => rest.to_owned(),
            _ => format!("<subnetId>{part}"),
        });
        iter::once(head).chain(shown).collect()
    }
}

fn gateway_ids(xml: &str) -> impl Iterator<Item = &str> { xml.split("<natGatewayId>").skip(1).filter_map(|rest| rest.split('<').next()) }

#[async_trait]
impl Cloud for Regional {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (mut head, body) = request.into_parts();
        let action = |name: &str| str::from_utf8(&body).ok().filter(|form| form.strip_prefix("Action=").and_then(|form| form.strip_prefix(name)).is_some_and(|rest| rest.starts_with('&')));
        let (creation, listing) = (action("CreateNatGateway"), action("DescribeNatGateways"));
        let (is_about_gateways, placed) = (creation.or(listing).is_some(), OptionFuture::from(creation.map(|form| self.placed(form))).await.transpose().map_err(|error| error.to_string()));
        let (body, is_regional) = match placed {
            Ok(placed) => placed.unwrap_or((body, false)),
            Err(error) => return reply(StatusCode::BAD_REQUEST, error),
        };
        head.headers.insert(CONTENT_LENGTH, body.len().into());
        let answer = self.moto.answer(Request::from_parts(head, body)).await;
        let Some(xml) = str::from_utf8(answer.body()).ok().filter(|_| is_about_gateways) else { return answer };
        self.gateways.lock().extend(gateway_ids(xml).filter(|_| is_regional).map(str::to_owned));
        reply(answer.status(), self.shown(xml))
    }

    async fn reset(&self) -> Outcome {
        self.gateways.lock().clear();
        self.moto.reset().await
    }

    fn is_near(&self) -> bool { self.moto.is_near() }

    fn refusal(&self, status: StatusCode) -> Reply { self.moto.refusal(status) }

    fn writes(&self, request: &Request<Bytes>) -> bool { self.moto.writes(request) }
}

async fn reserved(client: &Client) -> Outcome<(String, Ipv4Addr)> {
    let address = client.allocate_address().domain(DomainType::Vpc).send().await?;
    Ok((address.allocation_id.ok_or("the address has no ID")?, address.public_ip.ok_or("the address is missing")?.parse()?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_nat_gateway_keeps_the_contract_and_leaves_with_the_elastic_ip_reserved_for_it_alone() -> Outcome {
    online(Regional::new()?, async |internet| {
        let account = account_at(&internet.address).await;
        let client = Client::new(account.config());
        let beside_another = async || {
            let network = client.create_vpc().cidr_block("10.20.0.0/16").send().await?.vpc.and_then(|vpc| vpc.vpc_id).ok_or("the network has no ID")?;
            let subnet =
                client.create_subnet().vpc_id(&network).cidr_block("10.20.0.0/24").availability_zone(ZONE).send().await?.subnet.and_then(|subnet| subnet.subnet_id).ok_or("the subnet has no ID")?;
            let ((other, _), (_, stated)) = (reserved(&client).await?, reserved(&client).await?);
            client.create_nat_gateway().subnet_id(&subnet).allocation_id(other).send().await?;
            Outcome::Ok((network, subnet, BTreeSet::from([stated])))
        };
        for (is_stated, is_zonal) in [(false, false), (true, false), (false, true)] {
            keeps_the_contract::<NatGateway, _>(internet, &account, &beside_another, |(network, subnet, stated)| NatGatewayRequest {
                network,
                subnet,
                zone: Some(ZONE),
                uplink: is_zonal.then_some(subnet.as_str()),
                size: None,
                addresses: if is_stated { stated } else { const { &BTreeSet::new() } },
                timeouts: TimeoutSeconds::default(),
            })
            .await?;
            assert_eq!(client.describe_addresses().send().await?.addresses().len(), 2, "addresses of others stay, with a stated one: {is_stated}, in a subnet: {is_zonal}");
        }
        Ok(())
    })
}

#[test]
fn a_network_without_a_public_subnet_reaches_out_and_takes_ipv6_ranges_across_a_cut_at_any_write() -> Outcome {
    online(Regional::new()?, async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let (first, second) = ("10.20.0.0/24".parse::<IpNet>()?, "10.20.1.0/24".parse::<IpNet>()?);
        let subnet = SubnetSpec { location: Some(ZONE.to_owned()), ipv6: Some(Ipv6Access::External), nat: Some(NatSpec::default()), ..SubnetSpec::default() };
        let spec = NetworkSpec {
            owner: Uuid::from_u128(4),
            source: Source::Create,
            prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
            ipv6: true,
            subnets: BTreeMap::from([(first, subnet.clone()), (second, subnet)]),
            peers: BTreeSet::new(),
            ingress: Some(BTreeSet::from([IngressRule { protocol: Protocol::Tcp(443.into()), source: "::/0".parse()? }])),
        };
        let declared = Topology::new([("shop".to_owned(), Arc::clone(&networks), spec)], BTreeMap::new())?;
        let left = async |(): &()| {
            let observed = declared.observe(declared.keys()).await?;
            let subnets = observed.values().filter_map(|found| found.observed.try_as_subnet_ref()).map(|held| {
                let numbers = held.prefixes.iter().filter_map(|range| if let IpNet::V6(range) = range { Some((range.addr().segments()[3] % 256, range.prefix_len())) } else { None });
                numbers.collect_vec()
            });
            let held = |part| observed.get(&ResourceKey { part, network: "shop".to_owned() });
            let routes = [first, second].map(|prefix| {
                let gateway = held(Part::NatGateway(prefix)).map(|found| NextHop::NatGateway(found.identity.id.clone()));
                let table = held(Part::RouteTable(prefix)).and_then(|found| found.observed.try_as_route_table_ref());
                table.into_iter().flat_map(|table| &table.routes).map(|route| (route.destination.to_string(), route.next_hop.is_some() && route.next_hop == gateway)).collect_vec()
            });
            let is_attached = held(Part::Firewall).and_then(|found| found.observed.try_as_firewall_ref()).is_some_and(|firewall| firewall.internet_gateway.is_some());
            let world = (declared.changes("shop", &observed)?, subnets.collect_vec(), routes, is_attached, client.describe_addresses().send().await?.addresses().len());
            let outward = || vec![("0.0.0.0/0".to_owned(), true)];
            assert_eq!(
                world,
                (Vec::new(), vec![vec![(0, 64)], vec![(1, 64)]], [outward(), outward()], true, 2),
                "each subnet leads out through a gateway of its own, for which the network has an internet gateway"
            );
            Ok(world)
        };
        converges(internet, async || Ok(()), async |()| Ok(declared.reconcile(None, RECONCILE_TIMEOUT).await.map(drop)?), left).await?;
        let part_by_part = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            let records = Records::default();
            let cut = internet.losing_writes(point, Loss::Closed, advance(&declared, Goal::Declared, &records)).await.map_err(|error| error.to_string());
            advance(&declared, Goal::Declared, &records).await.map_err(|error| format!("{point} retry after {cut:?} failed with {error}"))?;
            left(&()).await.map(drop)
        };
        swept(Fault::LostReply, part_by_part).await?;
        let built = async || Ok(declared.reconcile(None, RECONCILE_TIMEOUT).await.map(drop)?);
        let nothing = Topology::new([], BTreeMap::new())?;
        let gone = async |(): &()| {
            let world = (declared.observe(declared.keys()).await?, client.describe_addresses().send().await?.addresses().len());
            assert_eq!(world, (Observed::default(), 0), "the gateways leave with their Elastic IPs");
            Ok(world)
        };
        converges(internet, built, async |()| Ok(nothing.reconcile(Some(&declared), RECONCILE_TIMEOUT).await.map(drop)?), gone).await
    })
}

#[test]
fn a_subnet_in_a_constrained_zone_reaches_out_through_a_gateway_in_another_one() -> Outcome {
    online(Regional::new()?, async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let (public, private, other) = ("10.20.0.0/24".parse::<IpNet>()?, "10.20.1.0/24".parse::<IpNet>()?, "10.20.2.0/24".parse::<IpNet>()?);
        let in_zone = |zone: &str| SubnetSpec { location: Some(zone.to_owned()), ..SubnetSpec::default() };
        let declared = |nat: Option<NatSpec>| {
            let spec = NetworkSpec {
                owner: Uuid::from_u128(4),
                source: Source::Create,
                prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
                ipv6: false,
                subnets: BTreeMap::from([(public, in_zone(ZONE)), (private, SubnetSpec { nat, ..in_zone(CONSTRAINED_ZONE) }), (other, in_zone(ZONE))]),
                peers: BTreeSet::new(),
                ingress: Some(BTreeSet::new()),
            };
            Outcome::Ok(Topology::new([("shop".to_owned(), Arc::clone(&networks), spec)], BTreeMap::new())?)
        };
        let through = |uplink: IpNet| declared(Some(NatSpec { uplink: Some(uplink), ..NatSpec::default() }));
        let reserved = async || {
            let held = client.describe_addresses().send().await?;
            Outcome::Ok(held.addresses().iter().filter_map(|address| address.allocation_id().map(str::to_owned)).collect_vec())
        };
        let regional = declared(Some(NatSpec::default()))?;
        for fault in [Fault::LostReply, Fault::LostRequest] {
            let refused = async |point: &Arc<Failpoint>| {
                internet.reset().await?;
                let cut = internet.losing_writes(point, Loss::Closed, regional.reconcile(None, RECONCILE_TIMEOUT)).await.err().ok_or("a gateway stands in a constrained zone")?;
                let (text, left) = (Report::new(cut).to_string(), reserved().await?);
                assert!(left.iter().all(|address| text.contains(address)), "{point} left {left:?} and said {text}");
                Ok(())
            };
            swept(fault, refused).await?;
        }

        let outward = through(public)?;
        let left = async |(): &()| {
            let observed = outward.observe(outward.keys()).await?;
            let held = |part| observed.get(&ResourceKey { part, network: "shop".to_owned() });
            let gateway = held(Part::NatGateway(private)).ok_or("no gateway was made")?;
            let uplink = gateway.observed.try_as_nat_gateway_ref().and_then(|gateway| gateway.uplink.as_ref()) == held(Part::Subnet(public)).map(|subnet| &subnet.identity.id);
            let table = held(Part::RouteTable(private)).and_then(|found| found.observed.try_as_route_table_ref());
            let hops = table.into_iter().flat_map(|table| &table.routes).filter_map(|route| route.next_hop.clone()).collect_vec();
            let world = (outward.changes("shop", &observed)?, uplink, hops == [NextHop::NatGateway(gateway.identity.id.clone())], reserved().await?.len());
            assert_eq!(world, (Vec::new(), true, true, 1), "the private subnet leads out through a gateway in the public one");
            Ok(world)
        };
        converges(internet, async || Ok(()), async |()| Ok(outward.reconcile(None, RECONCILE_TIMEOUT).await.map(drop)?), left).await?;

        internet.reset().await?;
        outward.reconcile(None, RECONCILE_TIMEOUT).await?;
        internet.written();
        let moved = through(other)?;
        let refusal = moved.reconcile(Some(&outward), RECONCILE_TIMEOUT).await.err().and_then(|error| error.refusal());
        assert_eq!((refusal.map(|refusal| discriminant(&refusal)), internet.written()), (Some(discriminant(&Refusal::Unsupported(""))), 0), "a gateway never moves by itself");
        let without = declared(None)?;
        without.reconcile(Some(&outward), RECONCILE_TIMEOUT).await?;
        assert_eq!(reserved().await?, Vec::<String>::new(), "a gateway leaves with its address");
        outward.reconcile(Some(&without), RECONCILE_TIMEOUT).await?;
        left(&()).await.map(drop)
    })
}
