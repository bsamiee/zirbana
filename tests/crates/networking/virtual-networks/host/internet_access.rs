use core::error::Error;
use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::process::{self, Command};
use std::{io, thread};

use aws_sdk_ec2::types::{IpPermission, IpRange};
use uuid::Uuid;
use zirbana_accounts::aws::{AccessKey, connect};
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::networks::{Lookup, Network, NetworkSpec, Networks, SubnetSpec, aws};

// --- [FIXTURES] ------------------------------------------------------------------------

const IMAGE: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const OWNER: &str = "shop";
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

struct Cloud {
    name: String,
}

impl Drop for Cloud {
    fn drop(&mut self) { drop(docker(&["rm", "--force", &self.name])); }
}

impl Cloud {
    fn start() -> io::Result<(Self, String)> {
        let cloud = Self { name: format!("zirbana-virtual-networks-{}", process::id()) };
        docker(&["run", "--detach", "--name", &cloud.name, "--publish", "127.0.0.1::5000", IMAGE])?;
        let address = docker(&["port", &cloud.name, "5000/tcp"])?;
        let answers = || docker(&["exec", &cloud.name, "python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:5000/moto-api/')"]).is_ok();
        let is_ready = iter::repeat_with(answers)
            .take(ATTEMPTS)
            .inspect(|ready| {
                if !ready {
                    thread::sleep(PAUSE)
                }
            })
            .any(|ready| ready);
        is_ready.then(|| (cloud, format!("http://{address}"))).ok_or_else(|| io::Error::other("the cloud did not start"))
    }
}

fn docker(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).output()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()).ok_or_else(|| io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()))
}

fn created(outcome: Outcome<Network>) -> io::Result<Network> {
    match outcome {
        Outcome::Ready(network) => Ok(network),
        Outcome::Pending { operation, .. } => Err(io::Error::other(format!("{operation} is still running"))),
    }
}

fn rule(port: u16, source: &str) -> Result<IngressRule, ipnet::AddrParseError> { Ok(IngressRule { protocol: Protocol::Tcp, port, source: source.parse()? }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_created_network_admits_the_stated_rules_and_keeps_those_of_another_owner() -> Result<(), Box<dyn Error>> {
    let (_cloud, endpoint) = Cloud::start()?;
    let config = connect(Some(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-west-2")).await.into_builder().endpoint_url(endpoint).build();
    let client = aws_sdk_ec2::Client::new(&config);
    let networks = Networks::from(aws::Networks::new(config));
    let spec = NetworkSpec { prefixes: vec!["10.20.0.0/16".parse()?], subnets: vec!["10.20.1.0/24".parse()?] };
    let network = created(networks.create(&spec, OWNER, Uuid::new_v4()).await?)?;
    let subnet_spec = SubnetSpec { parent: &network, prefix: "10.20.1.0/24".parse()?, location: Some("us-west-2a") };
    let subnet = created(networks.create_subnet(&subnet_spec, "shop-1", Uuid::new_v4()).await?)?;
    let access = async || networks.internet_access(Some(&network), &spec, OWNER).await.map(Option::unwrap_or_default);
    let open = async |ingress: &BTreeSet<IngressRule>| networks.enable_internet_access(&network, &spec, ingress, OWNER, Uuid::new_v4()).await;

    let first = BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?]);
    assert!(!access().await?.matches(&first), "a new network refuses the internet");
    open(&first).await?;
    assert!(access().await?.matches(&first), "every stated rule is admitted");

    let by_hand = rule(5432, "198.51.100.0/24")?;
    let groups = client.describe_security_groups().send().await?;
    let group = groups.security_groups().iter().find(|group| group.vpc_id() == Some(&network.id)).and_then(|group| group.group_id());
    let permission = IpPermission::builder().ip_protocol("tcp").from_port(5432).to_port(5432).ip_ranges(IpRange::builder().cidr_ip(by_hand.source.to_string()).build()).build();
    client.authorize_security_group_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(permission).send().await?;
    let moved = BTreeSet::from([rule(22, "203.0.113.9/32")?]);
    open(&moved).await?;
    let changed = access().await?;
    assert_eq!((&changed.ingress, &changed.unmanaged), (&moved, &BTreeSet::from([by_hand])), "rules without a reason close, and another owner's stay");

    networks.delete_subnet(&subnet_spec, &subnet, "shop-1", Uuid::new_v4()).await?;
    networks.delete(&network, OWNER, Uuid::new_v4()).await?;
    assert_eq!(networks.read(Lookup::Owner(OWNER)).await?, None, "the network leaves with its gateway");
    Ok(())
}
