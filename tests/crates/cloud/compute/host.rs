use core::num::NonZero;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{DomainType, Placement, RequestSpotLaunchSpecification, SpotInstanceState, SpotInstanceType};
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{Location, Lookup, ObjectReference, ProviderError, Refusal, Submission, Supplier};
use zirbana_accounts_tests::{Internet, Moto, Outcome, bought, census, converges, keeps_the_contract, online, orders_once};
use zirbana_compute::addresses::{self, Address, AddressFamily};
use zirbana_compute::attachments;
use zirbana_compute::disks::{self, Disk, Exclusivity, Snapshot};
use zirbana_compute::fencing::{Ending, Evidence, fence};
use zirbana_compute::machines::{self, BootDisk, Change, DiskDisposition, DiskRetention, Machine, Power, Size, aws};
use zirbana_docker_tests::Service;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Kind {
    Machine,
    Disk,
    Snapshot,
    Address,
}

const REGION: &str = "us-west-2";
const ZONE: &str = "us-west-2a";
const GIBIBYTE: NonZero<u64> = NonZero::new(1 << 30).unwrap();
const DISK: disks::Request<'static> = disks::Request { bytes: GIBIBYTE, kind: None, snapshot: None };

async fn opened(internet: &Internet) -> Outcome<(Account, Client, String)> {
    let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some(REGION)).await.into_builder().endpoint_url(&internet.address).build();
    let (account, client) = (Account::new(&config, Location { region: Some(REGION.to_owned()), zone: Some(ZONE.to_owned()) }), Client::new(&config));
    let images = client.describe_images().send().await?;
    let image = images.images().iter().filter(|image| image.root_device_type().is_some_and(|device| device.as_str() == "ebs")).find_map(|image| image.image_id());
    let image = image.ok_or("the cloud has no image")?.to_owned();
    Ok((account, client, image))
}

async fn server(client: &Client, image: &str) -> Outcome<(aws::Launch, Size)> {
    let subnets = client.describe_subnets().send().await?;
    let subnet = subnets.subnets().iter().find(|subnet| subnet.availability_zone() == Some(ZONE)).and_then(|subnet| subnet.subnet_id()).map(str::to_owned);
    let launch = aws::Launch { image: image.to_owned(), subnet, security_groups: Vec::new(), ssh_key: None, public_ip: None, user: "deploy".to_owned() };
    Ok((launch, Size::Named("t3.micro".to_owned())))
}

const fn ordered((launch, size): &(aws::Launch, Size)) -> machines::Request<'_> {
    let boot = BootDisk { bytes: Some(const { GIBIBYTE.saturating_mul(NonZero::new(8).unwrap()) }), kind: None };
    machines::Request { name: "web", size, boot, network: None, public_key: "ssh-ed25519 AAAA web", port: NonZero::new(2222), launch }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn aws_keeps_the_contract(#[values(Kind::Machine, Kind::Disk, Kind::Snapshot, Kind::Address)] kind: Kind) -> Outcome {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let (account, client, image) = &opened(internet).await?;
        let beside_another = async || {
            let placement = Placement::builder().availability_zone(ZONE).build();
            client.run_instances().image_id(image).instance_type("t3.micro".into()).placement(placement).min_count(1).max_count(1).send().await?;
            server(client, image).await
        };
        match kind {
            Kind::Machine => orders_once::<Machine, _>(internet, account, beside_another, ordered).await,
            Kind::Disk => keeps_the_contract::<Disk, _>(internet, account, async || Ok(client.create_volume().availability_zone(ZONE).size(1).send().await.map(drop)?), |()| DISK).await,
            Kind::Snapshot => orders_once::<Snapshot, _>(internet, account, async || bought::<Disk>(account, DISK, Uuid::new_v4()).await, |disk| disk).await,
            Kind::Address => {
                let stage = async || Ok(client.allocate_address().domain(DomainType::Vpc).send().await.map(drop)?);
                keeps_the_contract::<Address, _>(internet, account, stage, |()| addresses::Request { family: AddressFamily::Ipv4, machine: None }).await
            }
        }
    })
}

#[test]
fn a_machine_and_its_disk_are_changed_and_retired_across_a_cut_at_any_write() -> Outcome {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let (account, client, image) = &opened(internet).await?;
        let (machines, disks): (&dyn Supplier<Machine>, &dyn Supplier<Disk>) = (account, account);
        let (larger, doubled) = (Size::Named("t3.small".to_owned()), const { GIBIBYTE.saturating_mul(NonZero::new(2).unwrap()) });
        let kept = DiskDisposition { boot: DiskRetention::Delete, data: DiskRetention::Retain };
        let is_refused = |answer: Result<Submission, ProviderError>| answer.is_err_and(|error| matches!(error.refusal(), Some(Refusal::State(_))));
        let launched = async || {
            let (server, owner) = (server(client, image).await?, Uuid::new_v4());
            let machine = ObjectReference::new::<Machine>(bought(machines, ordered(&server), owner).await?.identity, Some(owner));
            let disk = ObjectReference::new::<Disk>(bought(disks, DISK, owner).await?.identity, Some(owner));
            Ok((machine, disk))
        };
        let retired = async |(machine, disk): &(ObjectReference, ObjectReference)| {
            let Some(server) = machines.read(Lookup::Id(&machine.identity.id)).await? else { return Outcome::Ok(()) };
            for change in [Change::Power(Power::Off), Change::Resize(&larger), Change::Retain(kept)] {
                machines.change(machine, &change, Uuid::new_v4()).await?;
            }
            let place = attachments::Placement { machine: &server, interface: None };
            disks.change(disk, &disks::Change::Attach(place), Uuid::new_v4()).await?;
            disks.change(disk, &disks::Change::Grow(doubled), Uuid::new_v4()).await?;
            assert!(is_refused(disks.remove(disk, Uuid::new_v4()).await), "an attached disk stays");
            assert_eq!(machines.require(machine).await?.observed.size.as_deref(), Some("t3.small"));
            disks.change(disk, &disks::Change::Detach(place), Uuid::new_v4()).await?;
            machines.remove(machine, Uuid::new_v4()).await?;
            Ok(())
        };
        let left = async |(machine, disk): &(ObjectReference, ObjectReference)| {
            let remaining = census(disks).await?.into_iter().map(|volume| (volume.identity == disk.identity, volume.observed.bytes, volume.observed.attached)).collect::<Vec<_>>();
            assert_eq!((machines.read(Lookup::Id(&machine.identity.id)).await?, &remaining), (None, &vec![(true, Some(doubled.get()), Vec::new())]), "the boot disk goes with its machine");
            Ok(remaining)
        };
        converges(internet, launched, retired, left).await
    })
}

#[test]
fn a_disk_is_free_for_the_next_writer_once_it_is_taken_from_its_halted_machine() -> Outcome {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let (account, client, image) = &opened(internet).await?;
        let (machines, disks): (&dyn Supplier<Machine>, &dyn Supplier<Disk>) = (account, account);
        let (server, owner) = (server(client, image).await?, Uuid::new_v4());
        let machine = bought(machines, ordered(&server), owner).await?;
        let disk = ObjectReference::new::<Disk>(bought(disks, DISK, owner).await?.identity, Some(owner));
        let place = attachments::Placement { machine: &machine, interface: None };
        disks.settle(&disk, &disks::Change::Attach(place), Uuid::new_v4(), disks.limits().step).await?;
        let halted = fence(machines, &ObjectReference::new::<Machine>(machine.identity.clone(), Some(owner)), Ending::Cut, Uuid::new_v4(), machines.limits().step).await?;
        let shared = Exclusivity::read(disks, &disk, None).await?;
        disks.settle(&disk, &disks::Change::ForceDetach(&halted), Uuid::new_v4(), disks.limits().step).await?;
        let freed = Exclusivity::read(disks, &disk, None).await?;
        assert_eq!((halted.evidence(), shared.is_some(), freed.is_some()), (Evidence::Off, false, true), "{halted}");
        Ok(())
    })
}

#[test]
fn a_spot_machine_is_removed_as_it_runs_and_its_order_buys_no_other() -> Outcome {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let (account, client, image) = &opened(internet).await?;
        let (machines, owner): (&dyn Supplier<Machine>, _) = (account, Uuid::new_v4());
        let launch = RequestSpotLaunchSpecification::builder().image_id(image).instance_type("t3.micro".into()).build();
        client.request_spot_instances().r#type(SpotInstanceType::Persistent).launch_specification(launch).send().await?;
        let open = async || {
            let orders = client.describe_spot_instance_requests().send().await?.spot_instance_requests.unwrap_or_default();
            Outcome::Ok(orders.into_iter().filter(|order| order.state != Some(SpotInstanceState::Cancelled)).filter_map(|order| order.instance_id).collect::<Vec<_>>())
        };
        let id = open().await?.pop().ok_or("the order launched nothing")?;
        let machine = ObjectReference::new::<Machine>(machines.read(Lookup::Id(&id)).await?.ok_or("the instance is gone")?.identity, Some(owner));
        machines.adopt(&machine, None).await?;
        machines.remove(&machine, Uuid::new_v4()).await?;
        assert_eq!((machines.read(Lookup::Id(&id)).await?, open().await?), (None, Vec::new()), "the running machine and the request that would replace it");
        Ok(())
    })
}
