use core::assert_matches;
use core::time::Duration;
use std::io;

use jiff::Timestamp;
use jiff::civil::Date;
use secrecy::SecretString;
use serde_json::json;
use tokio::time::timeout;
use zirbana::machine::Capacity;
use zirbana::provider::DnsZone;
use zirbana::provider::aws::{Ec2, Route53Zone};
use zirbana::reference::ZoneId;
use zirbana_deployment::accounts::credentials::Secret;
use zirbana_deployment::accounts::{AccountError, Accounts, BillingScope};

#[tokio::test]
async fn a_cached_aws_identity_cannot_supply_another_accounts_capacity_billing_or_dns() -> Result<(), Box<dyn core::error::Error>> {
    const DEADLINE: Duration = Duration::from_secs(10);
    let accounts = Accounts::new(
        &[("AWS_ACCESS_KEY_ID", "default-id"), ("AWS_SECRET_ACCESS_KEY", "default-key"), ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id"), ("DNS_AWS_SECRET_ACCESS_KEY", "dns-key")]
            .map(|(name, value)| (name.into(), SecretString::from(value)))
            .into(),
        true,
    );
    let region = "us-east-1";
    let machine = Capacity::Aws(Ec2 { instance_type: "c8g.large".into(), region: region.into(), zone: Some("us-east-1b".into()), credential: Some("CAPACITY".parse()?) });
    let scope = BillingScope::of(&machine).ok_or_else(|| io::Error::other("EC2 has no billing account"))?;
    assert_eq!(serde_json::to_value(scope)?, json!({"provider": "aws", "credential": "CAPACITY", "region": "us-east-1"}), "Cost Explorer uses the capacity credential as its billing scope");
    let zone = DnsZone::Aws(Route53Zone { id: "zone:reports.example.com".parse::<ZoneId>()?, hosted_zone: "Z0987654321".into(), region: Some(region.into()), credential: Some("DNS".parse()?) });
    let start = "2026-02-01".parse::<Date>()?;
    let end = "2026-02-02".parse::<Date>()?;
    let (quote, bill, authority) =
        timeout(DEADLINE, async { tokio::join!(accounts.offer(&machine, Timestamp::UNIX_EPOCH), accounts.statement(scope, start..end), accounts.zone_client(&zone)) }).await?;
    for (observed, target, variables) in [
        (quote.map(drop), "AWS EC2 c8g.large in us-east-1b", ["CAPACITY_AWS_ACCESS_KEY_ID", "CAPACITY_AWS_SECRET_ACCESS_KEY"]),
        (bill.map(drop), "AWS", ["CAPACITY_AWS_ACCESS_KEY_ID", "CAPACITY_AWS_SECRET_ACCESS_KEY"]),
        (authority.map(drop), "zone:reports.example.com", ["DNS_AWS_ACCESS_KEY_ID", "DNS_AWS_SECRET_ACCESS_KEY"]),
    ] {
        assert_matches!(observed, Err(AccountError::MissingCredential { target: found, credential: credential @ Secret::Credential { .. } })
            if found == target && credential.variables().map(|name| name.into_owned()).collect::<Vec<_>>() == variables, "{target}");
    }
    Ok(())
}
