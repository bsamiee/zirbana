use core::assert_matches;
use core::time::Duration;
use std::io;

use aws_sdk_s3::config::ProvideCredentials;
use jiff::Timestamp;
use jiff::civil::Date;
use secrecy::SecretString;
use serde_json::json;
use tokio::time::timeout;
use zirbana_document::dns::{Route53Zone, Zone};
use zirbana_document::identity::ZoneId;
use zirbana_document::machine::Capacity;
use zirbana_document::provider::aws::Ec2;
use zirbana_document::secret::Secret;
use zirbana_vendors::account::Accounts;
use zirbana_vendors::billing::Scope;
use zirbana_vendors::VendorsError;
use zirbana_vendors::{capacity, dns};

#[tokio::test]
async fn a_cached_aws_identity_cannot_supply_another_accounts_capacity_billing_or_dns() -> Result<(), Box<dyn core::error::Error>> {
    const DEADLINE: Duration = Duration::from_secs(10);
    let accounts = Accounts::new(
        &[
            ("AWS_ACCESS_KEY_ID", "default-id"),
            ("AWS_SECRET_ACCESS_KEY", "default-key"),
            ("OPERATIONS_AWS_ACCESS_KEY_ID", "operations-id"),
            ("OPERATIONS_AWS_SECRET_ACCESS_KEY", "operations-key"),
            ("OPERATIONS_AWS_SESSION_TOKEN", "operations-session"),
            ("CAPACITY_AWS_ACCESS_KEY_ID", "capacity-id"),
            ("DNS_AWS_SECRET_ACCESS_KEY", "dns-key"),
        ]
        .map(|(name, value)| (name.into(), SecretString::from(value)))
        .into(),
        true,
    );
    let operations = "OPERATIONS".parse()?;
    let region = "us-east-1";
    for (account, region, id, key, session) in [
        (None, region, "default-id", "default-key", None),
        (Some(&operations), region, "operations-id", "operations-key", Some("operations-session")),
        (Some(&operations), "us-west-2", "operations-id", "operations-key", Some("operations-session")),
    ] {
        let scoped = accounts.scope(account);
        let (config, identity) = timeout(DEADLINE, async {
            let config = scoped.aws(region, region).await?;
            let identity = config.credentials_provider().ok_or_else(|| io::Error::other("AWS did not retain the selected credential provider"))?.provide_credentials().await?;
            Ok::<_, Box<dyn core::error::Error>>((config, identity))
        })
        .await??;
        assert_eq!(
            (identity.access_key_id(), identity.session_token(), config.region().map(AsRef::as_ref)),
            (id, session, Some(region)),
            "the native AWS SDK identity for {account:?} in {region}"
        );
        assert!(identity.secret_access_key() == key, "the native AWS SDK key for {account:?} in {region}");
    }

    let machine = Capacity::Aws(Ec2 { instance_type: "c8g.large".into(), region: region.into(), zone: Some("us-east-1b".into()), credential: Some("CAPACITY".parse()?) });
    let scope = Scope::of(&machine).ok_or_else(|| io::Error::other("EC2 has no billing account"))?;
    assert_eq!(serde_json::to_value(scope)?, json!({"provider": "aws", "credential": "CAPACITY"}), "Cost Explorer uses the capacity credential as its billing scope");
    let zone = Zone::Aws(Route53Zone {
        id: "zone:reports.example.com".parse::<ZoneId>()?,
        hosted_zone: "Z0987654321".into(),
        region: Some(region.into()),
        credential: Some("DNS".parse()?),
    });
    let start = "2026-02-01".parse::<Date>()?;
    let end = "2026-02-02".parse::<Date>()?;
    let (quote, bill, authority) = timeout(DEADLINE, async {
        tokio::join!(capacity::observe(&machine, &accounts, Timestamp::UNIX_EPOCH), scope.read(&accounts, start..end), dns::observe(&zone, &accounts))
    })
    .await?;
    for (observed, target, variables) in [
        (quote.map(drop), "AWS EC2 c8g.large in us-east-1b", ["CAPACITY_AWS_ACCESS_KEY_ID", "CAPACITY_AWS_SECRET_ACCESS_KEY"]),
        (bill.map(drop), "AWS", ["CAPACITY_AWS_ACCESS_KEY_ID", "CAPACITY_AWS_SECRET_ACCESS_KEY"]),
        (authority.map(drop), "zone:reports.example.com", ["DNS_AWS_ACCESS_KEY_ID", "DNS_AWS_SECRET_ACCESS_KEY"]),
    ] {
        assert_matches!(observed, Err(VendorsError::MissingCredential { target: found, credential: credential @ Secret::Credential { .. } })
            if found == target && credential.variables().map(|name| name.into_owned()).collect::<Vec<_>>() == variables, "{target}");
    }
    Ok(())
}
