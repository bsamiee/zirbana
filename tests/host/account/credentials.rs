use core::assert_matches;
use core::time::Duration;
use std::io;

use jiff::Timestamp;
use jiff::civil::Date;
use secrecy::SecretString;
use serde_json::json;
use tokio::time::timeout;
use zirbana::machine::Capacity;
use zirbana::provider::aws::Ec2;
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::accounts::{AccountError, Accounts, BillingScope};

#[tokio::test]
async fn a_cached_aws_identity_cannot_supply_another_accounts_billing() -> Result<(), Box<dyn core::error::Error>> {
    const DEADLINE: Duration = Duration::from_secs(10);
    let accounts = Accounts::new(
        &[("AWS_ACCESS_KEY_ID", "default-id"), ("AWS_SECRET_ACCESS_KEY", "default-key"), ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id")]
            .map(|(name, value)| (name.into(), SecretString::from(value)))
            .into(),
        true,
    );
    let region = "us-east-1";
    let machine = Capacity::Aws(Ec2 {
        instance_type: "c8g.large".into(),
        region: region.into(),
        zone: Some("us-east-1b".into()),
        ami: None,
        subnet: None,
        security_groups: Vec::new(),
        ssh_key: None,
        public_ip: None,
        credential: Some("CAPACITY".parse()?),
    });
    let scope = BillingScope::of(&machine).ok_or_else(|| io::Error::other("EC2 has no billing account"))?;
    assert_eq!(serde_json::to_value(scope)?, json!({"provider": "aws", "credential": "CAPACITY", "region": "us-east-1"}), "Cost Explorer uses the capacity credential as its billing scope");
    let start = "2026-02-01".parse::<Date>()?;
    let end = "2026-02-02".parse::<Date>()?;
    let bill = timeout(DEADLINE, accounts.statement(scope, start..end, Timestamp::constant(1_770_000_000, 0))).await?;
    assert_matches!(bill.map(drop), Err(AccountError::MissingCredential { target, credential: credential @ Secret::Credential { .. } })
        if target == "AWS" && credential.variables().eq(["ACCESS_KEY_ID", "SECRET_ACCESS_KEY", "ROLE_ARN", "WEB_IDENTITY_TOKEN_FILE"].map(|name| format!("CAPACITY_AWS_{name}"))));
    Ok(())
}
