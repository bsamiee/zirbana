use core::{iter, net::Ipv4Addr};
use std::collections::BTreeSet;
use std::error::Report;
use std::io::ErrorKind;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use aws_sdk_ec2::{Client, types::DomainType, types::Subnet};
use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{StatusCode, Url, header::CONTENT_LENGTH};
use zirbana_accounts::{Refusal, aws, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Bytes, Cloud, Loss, Moto, Outcome, Reply, Request, accounts, converges, keeps_the_contract, online, reply, swept};
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault};
use zirbana_virtual_networks::resources::{IngressRule, Ipv6Access, NatGateway, NatGatewayRequest, NextHop, Protocol};
use zirbana_virtual_networks::topology::{Goal, NatSpec, NetworkSpec, Observed, Part, SubnetSpec, Topology};

use super::{REGION, WITHIN, ZONE, in_zone, on_aws};
use crate::fixtures::{key, opening, spec, topology, with_subnet};
use crate::groups::{Records, advance};

// --- [FIXTURES] ------------------------------------------------------------------------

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
        let login = AccessKey { id: "testing", secret: "testing", session_token: None };
        let config = aws::connect(aws::Credential::Key(login), Some(REGION)).await.into_builder().endpoint_url(&self.address).build();
        let subnets = Client::new(&config).describe_subnets().send().await?;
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

fn ways_out(observed: &Observed, subnet: IpNet) -> Vec<(String, bool)> {
    let gateway = observed.get(&key(Part::NatGateway(subnet))).map(|found| NextHop::NatGateway(found.identity.id.clone()));
    let table = observed.get(&key(Part::RouteTable(subnet))).and_then(|found| found.observed.try_as_route_table_ref());
    table.into_iter().flat_map(|table| &table.routes).map(|route| (route.destination.to_string(), route.next_hop.is_some() && route.next_hop == gateway)).collect()
}

async fn allocations(client: &Client) -> Outcome<Vec<String>> {
    let held = client.describe_addresses().send().await?;
    Ok(held.addresses().iter().filter_map(|address| address.allocation_id().map(str::to_owned)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_nat_gateway_keeps_the_contract_and_leaves_with_the_elastic_ip_reserved_for_it_alone() -> Outcome {
    online(Regional::new()?, async |internet| {
        let account = accounts::aws(internet, REGION).await;
        let client = Client::new(account.config());
        for (is_stated, is_zonal) in [(false, false), (true, false), (false, true)] {
            let beside_another = async || {
                let network = client.create_vpc().cidr_block("10.20.0.0/16").send().await?.vpc.and_then(|vpc| vpc.vpc_id).ok_or("the network has no ID")?;
                let subnet = client.create_subnet().vpc_id(&network).cidr_block("10.20.0.0/24").availability_zone(ZONE).send().await?;
                let subnet = subnet.subnet.and_then(|subnet| subnet.subnet_id).ok_or("the subnet has no ID")?;
                let ((other, _), (_, stated)) = (reserved(&client).await?, reserved(&client).await?);
                client.create_nat_gateway().subnet_id(&subnet).allocation_id(other).send().await?;
                Outcome::Ok((network, subnet, is_stated.then_some(stated).into_iter().collect::<BTreeSet<_>>()))
            };
            keeps_the_contract::<NatGateway, _>(internet, &account, beside_another, |(network, subnet, addresses)| NatGatewayRequest {
                network,
                subnet,
                zone: Some(ZONE),
                uplink: is_zonal.then_some(subnet.as_str()),
                addresses,
                ..
            })
            .await?;
            assert_eq!(allocations(&client).await?.len(), 2, "addresses of others stay, with a stated one: {is_stated}, in a subnet: {is_zonal}");
        }
        Ok(())
    })
}

#[test]
fn a_network_without_a_public_subnet_reaches_out_and_takes_ipv6_ranges_across_a_cut_at_any_write() -> Outcome {
    on_aws(Regional::new()?, async |internet, client, networks| {
        let ranges = ["10.20.0.0/24", "10.20.1.0/24"];
        let subnet = SubnetSpec { ipv6: Some(Ipv6Access::External), nat: Some(NatSpec::default()), ..in_zone(ZONE) };
        let https = IngressRule { protocol: Protocol::Tcp(443.into()), source: "::/0".parse()? };
        let network = NetworkSpec { ipv6: true, ..opening(&spec("10.20.0.0/16", &[])?, &[https]) };
        let shop = ranges.iter().try_fold(network, |shop, range| with_subnet(&shop, range, subnet.clone()))?;
        let declared = topology(networks, [("shop", shop)])?;
        let left = async |(): &()| {
            let observed = declared.observe(declared.keys()).await?;
            let numbered = observed.values().filter_map(|found| found.observed.try_as_subnet_ref()).map(|held| {
                let numbers = held.prefixes.iter().filter_map(|range| if let IpNet::V6(range) = range { Some((range.addr().segments()[3] % 256, range.prefix_len())) } else { None });
                numbers.collect_vec()
            });
            assert_eq!(numbered.collect_vec(), [[(0, 64)], [(1, 64)]], "each subnet has a range of its own");
            for range in ranges {
                assert_eq!(ways_out(&observed, range.parse()?), [("0.0.0.0/0".to_owned(), true)], "{range} leads out through a gateway of its own");
            }
            let firewall = observed.get(&key(Part::Firewall)).and_then(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
            assert!(firewall.internet_gateway.is_some(), "the gateways need an internet gateway: {firewall:?}");
            assert_eq!((declared.changes("shop", &observed)?, allocations(client).await?.len()), (Vec::new(), 2));
            Ok(())
        };
        converges(internet, async || Ok(()), async |()| Ok(declared.reconcile(None, WITHIN).await.map(drop)?), left).await?;
        let part_by_part = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            let records = Records::default();
            let cut = internet.losing_writes(point, Loss::Closed, advance(&declared, Goal::Declared, &records)).await.map_err(|error| error.to_string());
            advance(&declared, Goal::Declared, &records).await.map_err(|error| format!("{point} retry after {cut:?} failed with {error}"))?;
            left(&()).await
        };
        swept(Fault::LostReply, part_by_part).await?;
        let gone = async |(): &()| {
            assert_eq!((declared.observe(declared.keys()).await?, allocations(client).await?), (Observed::default(), Vec::new()), "the gateways leave with their Elastic IPs");
            Ok(())
        };
        let built = async || Ok(declared.reconcile(None, WITHIN).await.map(drop)?);
        converges(internet, built, async |()| Ok(Topology::default().reconcile(Some(&declared), WITHIN).await.map(drop)?), gone).await
    })
}

#[test]
fn a_gateway_on_a_stated_address_is_made_again_after_its_removal() -> Outcome {
    on_aws(Regional::new()?, async |_, client, networks| {
        let (private, (allocation, stated)) = ("10.20.1.0/24", reserved(client).await?);
        let shop = opening(&spec("10.20.0.0/16", &[])?, &[]);
        let declared = |nat| Outcome::Ok(topology(networks, [("shop", with_subnet(&shop, private, SubnetSpec { nat, ..in_zone(ZONE) })?)])?);
        let (outward, without) = (declared(Some(NatSpec { addresses: BTreeSet::from([stated]), ..NatSpec::default() }))?, declared(None)?);
        outward.reconcile(None, WITHIN).await?;
        without.reconcile(Some(&outward), WITHIN).await?;
        let attached = client.describe_addresses().allocation_ids(allocation).send().await?.addresses.into_iter().flatten().find_map(|address| address.association_id);
        client.disassociate_address().set_association_id(attached).send().await?;
        let observed = outward.reconcile(Some(&without), WITHIN).await?;
        assert_eq!(ways_out(&observed, private.parse()?), [("0.0.0.0/0".to_owned(), true)], "AWS makes nothing for the client token of the removed gateway");
        Ok(())
    })
}

#[test]
fn a_subnet_in_a_constrained_zone_reaches_out_through_a_gateway_in_another_one() -> Outcome {
    on_aws(Regional::new()?, async |internet, client, networks| {
        let [public, private, other] = ["10.20.0.0/24", "10.20.1.0/24", "10.20.2.0/24"];
        let shop = [public, other].into_iter().try_fold(opening(&spec("10.20.0.0/16", &[])?, &[]), |shop, range| with_subnet(&shop, range, in_zone(ZONE)))?;
        let declared = |nat| Outcome::Ok(topology(networks, [("shop", with_subnet(&shop, private, SubnetSpec { nat, ..in_zone(CONSTRAINED_ZONE) })?)])?);
        let through = |uplink: &str| declared(Some(NatSpec { uplink: Some(uplink.parse()?), ..NatSpec::default() }));
        let regional = declared(Some(NatSpec::default()))?;
        for fault in [Fault::LostReply, Fault::LostRequest] {
            let refused = async |point: &Arc<Failpoint>| {
                internet.reset().await?;
                let cut = internet.losing_writes(point, Loss::Closed, regional.reconcile(None, WITHIN)).await.err().ok_or("a gateway stands in a constrained zone")?;
                let (text, left) = (Report::new(cut).to_string(), allocations(client).await?);
                assert!(left.iter().all(|address| text.contains(address)), "{point} left {left:?} and said {text}");
                Ok(())
            };
            swept(fault, refused).await?;
        }

        let outward = through(public)?;
        let left = async |(): &()| {
            let observed = outward.observe(outward.keys()).await?;
            let gateway = observed.get(&key(Part::NatGateway(private.parse()?))).and_then(|found| found.observed.try_as_nat_gateway_ref()).ok_or("no gateway was made")?;
            let subnet = observed.get(&key(Part::Subnet(public.parse()?))).map(|found| &found.identity.id);
            assert_eq!(
                (gateway.uplink.as_ref(), ways_out(&observed, private.parse()?)),
                (subnet, vec![("0.0.0.0/0".to_owned(), true)]),
                "the private subnet leads out through a gateway in the public one"
            );
            assert_eq!((outward.changes("shop", &observed)?, allocations(client).await?.len()), (Vec::new(), 1));
            Ok(())
        };
        converges(internet, async || Ok(()), async |()| Ok(outward.reconcile(None, WITHIN).await.map(drop)?), left).await?;

        internet.reset().await?;
        outward.reconcile(None, WITHIN).await?;
        internet.written();
        let refusal = through(other)?.reconcile(Some(&outward), WITHIN).await.err().and_then(|error| error.refusal());
        assert_eq!((refusal.map(Refusal::kind), internet.written()), (Some(ErrorKind::Unsupported), 0), "a gateway never moves by itself");
        let without = declared(None)?;
        without.reconcile(Some(&outward), WITHIN).await?;
        assert_eq!(allocations(client).await?, Vec::<String>::new(), "a gateway leaves with its address");
        outward.reconcile(Some(&without), WITHIN).await?;
        left(&()).await
    })
}
