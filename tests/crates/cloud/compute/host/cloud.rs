use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::process::Command;
use std::{io, thread};

use aws_sdk_ec2::types::Placement;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::{Location, Lookup, Observation, Recorded, Resource, Supplier};
use zirbana_compute::disks::{Disk, Snapshot};
use zirbana_compute::machines::Machine;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Outcome<T> = Result<T, Box<dyn Error>>;

const IMAGE: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const REGION: &str = "us-west-2";
const ZONE: &str = "us-west-2a";
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

pub(crate) const SIZE: &str = "t3.micro";
pub(crate) const GIBIBYTE: NonZero<u64> = NonZero::new(1 << 30).unwrap();

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) { drop(docker(&["rm", "--force", "--volumes", &self.0])); }
}

pub(crate) struct Cloud {
    _container: Container,
    image: String,
    account: Account,
    client: aws_sdk_ec2::Client,
}

impl Cloud {
    pub(crate) async fn start() -> Outcome<Self> {
        let container = Container(format!("zirbana-compute-{}", Uuid::new_v4().simple()));
        docker(&["run", "--detach", "--name", &container.0, "--publish", "127.0.0.1::5000", IMAGE])?;
        let answers = || docker(&["exec", &container.0, "python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:5000/moto-api/')"]).is_ok();
        let mut attempts = iter::repeat_with(answers).take(ATTEMPTS).inspect(|ready| {
            if !ready {
                thread::sleep(PAUSE);
            }
        });
        attempts.any(|ready| ready).ok_or("the cloud did not start")?;
        let address = docker(&["port", &container.0, "5000/tcp"])?;
        let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some(REGION)).await;
        let config = config.into_builder().endpoint_url(format!("http://{address}")).build();
        let client = aws_sdk_ec2::Client::new(&config);
        let images = client.describe_images().send().await?;
        let image = images.images().iter().filter(|image| image.root_device_type().is_some_and(|kind| kind.as_str() == "ebs")).find_map(|image| image.image_id());
        Ok(Self {
            _container: container,
            image: image.ok_or("the cloud has no image")?.to_owned(),
            account: Account::new(&config, Location { region: Some(REGION.to_owned()), zone: Some(ZONE.to_owned()) }),
            client,
        })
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

fn docker(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).output()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()).ok_or_else(|| io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()))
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
