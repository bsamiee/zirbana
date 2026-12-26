#![cfg(target_os = "linux")]

use serde_json::json;
use zirbana_accounts::Location;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts_tests::{Moto, Outcome, keeps_the_contract, online};
use zirbana_docker_tests::cloud;
use zirbana_managed_databases::servers::Server;

use crate::scenarios::{Order, REMOVAL, resizes_and_replaces_firewall_rules, retains_a_restorable_backup};

// --- [MODULES] -------------------------------------------------------------------------

mod scenarios;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn rds_keeps_the_contract() -> Outcome {
    const REGION: &str = "us-west-2";
    const SIZE: &str = "db.m7g.large";
    online(Moto::enveloped(cloud()?), async |internet| {
        let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some(REGION)).await.into_builder().endpoint_url(&internet.address).build();
        let (client, account) = (aws_sdk_rds::Client::new(&config), &Account::new(&config, Location { region: Some(REGION.to_owned()), zone: None }));
        let stage = async || {
            let other = client.create_db_instance().db_instance_identifier("other").engine("postgres").engine_version("18").db_instance_class(SIZE).multi_az(true).allocated_storage(100);
            Outcome::Ok(other.vpc_security_group_ids("sg-1").vpc_security_group_ids("sg-2").master_username("deploy").manage_master_user_password(true).send().await.map(drop)?)
        };
        let order = &Order::new(SIZE, None);
        let opened = async || {
            stage().await?;
            Ok(order.clone())
        };
        keeps_the_contract::<Server, _>(internet, account, opened, Order::request).await?;
        let sources = [json!([[{ "securityGroup": "sg-2" }, { "securityGroup": "sg-3" }]]), json!([[], [{ "network": "10.0.0.0/16" }]])];
        resizes_and_replaces_firewall_rules(internet, account, order, "db.m7g.xlarge", stage, sources).await?;
        retains_a_restorable_backup(internet, account, order, &format!("final-{}", REMOVAL.simple())).await
    })
}
