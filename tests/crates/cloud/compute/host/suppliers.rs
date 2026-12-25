use core::num::NonZero;

use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::Location;
use zirbana_accounts_tests::{Moto, Outcome, bought, keeps_the_contract, online, orders_once};
use zirbana_compute::addresses::{self, Address, AddressFamily};
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::machines::{BootDisk, Launch, Machine, Request, Size, aws};
use zirbana_docker_tests::cloud;

use crate::cloud::{GIBIBYTE, REGION, SIZE, ZONE};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Kind {
    Machine,
    Disk,
    Snapshot,
    Address,
}

const DISK: disks::Request<'static> = disks::Request { bytes: GIBIBYTE, kind: None, snapshot: None };

const fn ordered((launch, size): &(Launch, Size)) -> Request<'_> {
    let boot = BootDisk { bytes: Some(const { GIBIBYTE.saturating_mul(NonZero::new(8).unwrap()) }), kind: None };
    Request { name: "web", size, boot, network: None, public_key: "ssh-ed25519 AAAA web", launch }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn aws_keeps_the_contract(#[values(Kind::Machine, Kind::Disk, Kind::Snapshot, Kind::Address)] kind: Kind) -> Outcome {
    online(Moto::ec2(cloud()?), async |internet| {
        let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some(REGION)).await.into_builder().endpoint_url(&internet.address).build();
        let (client, account) = (aws_sdk_ec2::Client::new(&config), &Account::new(&config, Location { region: Some(REGION.to_owned()), zone: Some(ZONE.to_owned()) }));
        let images = client.describe_images().send().await?;
        let image = images.images().iter().filter(|image| image.root_device_type().is_some_and(|device| device.as_str() == "ebs")).find_map(|image| image.image_id()).ok_or("the cloud has no image")?;
        let opened = async || {
            let subnets = client.describe_subnets().send().await?;
            let subnet = subnets.subnets().iter().find(|subnet| subnet.availability_zone() == Some(ZONE)).and_then(|subnet| subnet.subnet_id()).map(str::to_owned);
            let launch = aws::Launch { image: image.to_owned(), subnet, security_groups: Vec::new(), ssh_key: None, public_ip: None, user: "deploy".to_owned() };
            Outcome::Ok((Launch::from(launch), Size::Named(SIZE.to_owned())))
        };
        match kind {
            Kind::Machine => orders_once::<Machine, _>(internet, account, opened, ordered).await,
            Kind::Disk => keeps_the_contract::<Disk, _>(internet, account, async || Ok(()), |()| DISK).await,
            Kind::Snapshot => orders_once::<Snapshot, _>(internet, account, async || bought::<Disk>(account, DISK, Uuid::new_v4()).await, |held| held).await,
            Kind::Address => keeps_the_contract::<Address, _>(internet, account, async || Ok(()), |()| addresses::Request { family: AddressFamily::Ipv4, machine: None }).await,
        }
    })
}
