use core::{error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_ec2::Client;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::topology::{NetworkSpec, Part, ResourceKey, Source, SubnetSpec, Topology};

use super::ec2::account;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_subnet_names_the_machines_and_the_interfaces_of_others_in_it() -> Result<(), Box<dyn Error>> {
    let account = account().await?;
    let (client, networks) = (Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
    let subnet = || SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() };
    let spec = NetworkSpec {
        owner: Uuid::new_v4(),
        source: Source::Create,
        prefixes: BTreeSet::from(["10.40.0.0/16".parse()?]),
        ipv6: false,
        subnets: BTreeMap::from([("10.40.1.0/24".parse()?, subnet()), ("10.40.2.0/24".parse()?, subnet())]),
        peers: BTreeSet::new(),
        ingress: None,
    };
    let observed = Topology::new([("office".to_owned(), Arc::clone(&networks), spec)], BTreeMap::new())?.reconcile(None, Duration::from_secs(30)).await?;
    let made = |part| observed.get(&ResourceKey { part, network: "office".to_owned() }).map(|found| found.identity.id.clone()).ok_or("a part of the network is missing");
    let (network, used, free) = (made(Part::Network)?, made(Part::Subnet("10.40.1.0/24".parse()?))?, made(Part::Subnet("10.40.2.0/24".parse()?))?);

    let image = client.describe_images().send().await?.images().first().and_then(|image| image.image_id()).ok_or("the cloud has no image")?.to_owned();
    let launched = client.run_instances().image_id(image).instance_type("t3.micro".into()).subnet_id(&used).min_count(1).max_count(1).send().await?;
    let machine = launched.instances().first().and_then(|instance| instance.instance_id()).ok_or("no machine started")?;
    let share = client.create_network_interface().subnet_id(&used).description("a share of files").send().await?;
    let interface = share.network_interface().and_then(|interface| interface.network_interface_id()).ok_or("no interface was made")?;

    let inside = async |held: &str| Ok::<_, Box<dyn Error>>(networks.occupants(&network, held).await?.into_iter().map(|found| found.to_string()).sorted().collect::<Vec<_>>());
    assert_eq!(inside(&used).await?, [format!("{interface} (a share of files)"), format!("machine {machine}")]);
    assert_eq!(inside(&free).await?, Vec::<String>::new(), "the subnet beside it");
    Ok(())
}
