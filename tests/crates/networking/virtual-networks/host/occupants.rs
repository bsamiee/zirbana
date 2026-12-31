use itertools::Itertools;
use zirbana_accounts_tests::Outcome;
use zirbana_virtual_networks::topology::Part;

use super::{WITHIN, ZONE, in_zone, moto, on_aws};
use crate::fixtures::{key, spec, topology, with_subnet};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_subnet_names_the_machines_and_the_interfaces_of_others_in_it() -> Outcome {
    on_aws(moto()?, async |_, client, networks| {
        let ranges = ["10.40.1.0/24", "10.40.2.0/24"];
        let shop = ranges.iter().try_fold(spec("10.40.0.0/16", &[])?, |shop, range| with_subnet(&shop, range, in_zone(ZONE)))?;
        let observed = topology(networks, [("shop", shop)])?.reconcile(None, WITHIN).await?;
        let made = |part| observed.get(&key(part)).map(|found| found.identity.id.as_str()).ok_or("a part of the network is missing");
        let [used, free] = ranges.map(|range| range.parse().map(Part::Subnet));
        let (network, used, free) = (made(Part::Network)?, made(used?)?, made(free?)?);

        let image = client.describe_images().send().await?.images().first().and_then(|image| image.image_id()).ok_or("the cloud has no image")?.to_owned();
        let launched = client.run_instances().image_id(image).instance_type("t3.micro".into()).subnet_id(used).min_count(1).max_count(1).send().await?;
        let machine = launched.instances().first().and_then(|instance| instance.instance_id()).ok_or("no machine started")?;
        let share = client.create_network_interface().subnet_id(used).description("a share of files").send().await?;
        let interface = share.network_interface().and_then(|interface| interface.network_interface_id()).ok_or("no interface was made")?;

        let inside = networks.occupants(network, used).await?.into_iter().map(|found| found.to_string()).sorted().collect_vec();
        assert_eq!(inside, [format!("{interface} (a share of files)"), format!("machine {machine}")]);
        assert_eq!(networks.occupants(network, free).await?, [], "the subnet beside it");
        Ok(())
    })
}
