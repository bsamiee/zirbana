use core::error::Error;
use core::num::NonZero;
use core::time::Duration;

use aws_sdk_ec2::types::Placement;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::{Location, Lookup, Observation, Recorded, Resource, Supplier};
use zirbana_compute::disks::{Disk, Snapshot};
use zirbana_compute::machines::Machine;
use zirbana_docker_tests::cloud;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Outcome<T> = Result<T, Box<dyn Error>>;

const REGION: &str = "us-west-2";
const ZONE: &str = "us-west-2a";
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

pub(crate) const SIZE: &str = "t3.micro";
pub(crate) const GIBIBYTE: NonZero<u64> = NonZero::new(1 << 30).unwrap();

pub(crate) struct Cloud {
    image: String,
    account: Account,
    client: aws_sdk_ec2::Client,
}

impl Cloud {
    pub(crate) async fn start() -> Outcome<Self> {
        let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some(REGION)).await;
        let config = config.into_builder().endpoint_url(cloud()?).build();
        let client = aws_sdk_ec2::Client::new(&config);
        let images = client.describe_images().send().await?;
        let image = images.images().iter().filter(|image| image.root_device_type().is_some_and(|kind| kind.as_str() == "ebs")).find_map(|image| image.image_id());
        Ok(Self { image: image.ok_or("the cloud has no image")?.to_owned(), account: Account::new(&config, Location { region: Some(REGION.to_owned()), zone: Some(ZONE.to_owned()) }), client })
    }

    pub(crate) fn machines(&self) -> &dyn Supplier<Machine> { &self.account }

    pub(crate) fn disks(&self) -> &dyn Supplier<Disk> { &self.account }

    pub(crate) fn snapshots(&self) -> &dyn Supplier<Snapshot> { &self.account }

    pub(crate) async fn launched(&self) -> Outcome<Observation<Machine>> {
        let launch = self.client.run_instances().image_id(&self.image).instance_type(SIZE.into()).placement(Placement::builder().availability_zone(ZONE).build()).min_count(1).max_count(1);
        let launch = launch.send().await?;
        let id = launch.instances().first().and_then(|instance| instance.instance_id()).ok_or("the cloud launched nothing")?;
        settled(self.machines(), id, |machine| machine.ready).await
    }

    pub(crate) async fn adopted(&self, owner: Uuid) -> Outcome<Recorded> {
        let held = Recorded { identity: self.launched().await?.identity, owner: Some(owner) };
        self.machines().adopt(&held).await?;
        Ok(held)
    }
}

pub(crate) async fn settled<T: Resource>(supplier: &dyn Supplier<T>, id: &str, is_settled: impl Fn(&Observation<T>) -> bool) -> Outcome<Observation<T>> {
    for _ in 0..ATTEMPTS {
        if let Some(found) = supplier.read(Lookup::Id(id)).await?.filter(&is_settled) {
            return Ok(found);
        }
        tokio::time::sleep(PAUSE).await;
    }
    Err(format!("{id} did not settle").into())
}
