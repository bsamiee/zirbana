use std::collections::BTreeSet;

use zirbana_accounts::Supplier;
use zirbana_accounts_tests::{Moto, Outcome, accounts, keeps_the_contract, online};
use zirbana_docker_tests::Service;
use zirbana_managed_databases::servers::{Server, Source};

use crate::scenarios::{EMPTY, REMOVAL, capacity, order, range, resizes_and_replaces_firewall_rules, retains_a_restorable_backup};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn rds_keeps_the_contract() -> Outcome {
    const SIZE: &str = "db.m7g.large";
    online(Moto::enveloped(Service::moto()?.url()), async |internet| {
        let account = &accounts::aws(internet, "us-west-2").await;
        let (client, servers): (_, &dyn Supplier<Server>) = (aws_sdk_rds::Client::new(account.config()), account);
        let stage = async || {
            let other = client.create_db_instance().db_instance_identifier("other").engine("postgres").engine_version("18").db_instance_class(SIZE).multi_az(true).allocated_storage(100);
            Outcome::Ok(other.vpc_security_group_ids("sg-1").vpc_security_group_ids("sg-2").master_username("deploy").manage_master_user_password(true).send().await.map(drop)?)
        };
        let opened = async || {
            stage().await?;
            Ok(capacity(SIZE, Some(2), Some(100)))
        };
        keeps_the_contract::<Server, _>(internet, servers, opened, |capacity| order("orders", EMPTY, capacity)).await?;
        let [group, other] = ["sg-2", "sg-3"].map(|id| Source::SecurityGroup(id.to_owned()));
        let (size, sources) = (capacity(SIZE, Some(2), Some(100)), [vec![[group, other].into()], vec![BTreeSet::new(), [range("10.0.0.0/16")].into()]]);
        let request = &order("orders", EMPTY, &size);
        resizes_and_replaces_firewall_rules(internet, servers, request, "db.m7g.xlarge", stage, sources).await?;
        retains_a_restorable_backup(internet, account, request, &format!("final-{}", REMOVAL.simple())).await
    })
}
