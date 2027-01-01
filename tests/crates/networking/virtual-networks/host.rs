use core::time::Duration;
use std::sync::Arc;

use aws_sdk_ec2::Client;
use zirbana_accounts_tests::{Cloud, Internet, Moto, Outcome, accounts, online};
use zirbana_docker_tests::Service;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::topology::SubnetSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod internet_access;
mod machines;
mod nat_gateways;
mod peerings;

// --- [VALUES] --------------------------------------------------------------------------

const REGION: &str = "us-west-2";
const ZONE: &str = "us-west-2a";
const WITHIN: Duration = Duration::from_secs(30);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn in_zone(zone: &str) -> SubnetSpec { SubnetSpec { location: Some(zone.to_owned()), ..SubnetSpec::default() } }
fn moto() -> Outcome<Moto> { Ok(Moto::ec2(Service::moto()?.url())) }

fn on_aws(cloud: impl Cloud + 'static, test: impl AsyncFnOnce(&Internet, &Client, &Arc<dyn Networks>) -> Outcome) -> Outcome {
    online(cloud, async |internet| {
        let account = accounts::aws(internet, REGION).await;
        let client = Client::new(account.config());
        let networks: Arc<dyn Networks> = Arc::new(account);
        test(internet, &client, &networks).await
    })
}
