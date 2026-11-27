use rstest::rstest;
use zirbana_document::{Bucket, Capacity, Document, Environment, Machine, Member, Network, Schema, Zone};
use zirbana_providers::{backblaze, cloudflare, digitalocean};
use zirbana_types::{Name, Refusal, Rule, Vendor, ZoneId};

use crate::document::{assert_refused_at, golden};

fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

fn production(fields: &str) -> String { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

// --- [GOLDEN]

#[test]
fn vendor_values_of_their_required_fields_alone_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        network: Some(Network::Tailscale),
        forms: vec![Vendor::Cloudflare],
        environments: vec![Environment {
            id: "environment:production".parse()?,
            machines: vec![Machine { id: "machine:web".parse()?, capacity: Capacity::Digitalocean(digitalocean::Server { size: "<plan>".to_owned(), region: None }) }],
            members: vec![Member::Rustfs],
            backup: Some(Bucket::Backblaze(backblaze::B2 { bucket: "studio-backup".to_owned() })),
            ..
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/vendors-bare/document.json"))?, want, "each vendor value with its required fields alone");
    Ok(())
}

#[test]
fn vendor_values_with_every_field_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        network: Some(Network::Tailscale),
        forms: vec![Vendor::Cloudflare, Vendor::Doppler],
        environments: vec![Environment {
            id: "environment:production".parse()?,
            zone: Some(Zone::Cloudflare(cloudflare::Zone { id: "zone:example.com".parse()? })),
            machines: vec![Machine { id: "machine:web".parse()?, capacity: Capacity::Digitalocean(digitalocean::Server { size: "<plan>".to_owned(), region: Some("<region>".to_owned()) }) }],
            members: vec![Member::Rustfs],
            backup: Some(Bucket::Cloudflare(cloudflare::R2 { bucket: "studio-backup".to_owned() })),
            ..
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/vendors-full/document.json"))?, want, "each vendor value with every field");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::bucket_as_a_backend_form(&backend(r#""forms":["backblaze.b2"]"#), "forms[0]")]
#[case::tailnet_as_a_form(&backend(r#""forms":["tailscale.tailnet"]"#), "forms[0]")]
#[case::member_as_a_form(&production(r#""forms":["rustfs"]"#), "environments[0].forms[0]")]
#[case::form_as_a_member(&production(r#""members":["cloudflare.r2"]"#), "environments[0].members[0]")]
fn value_of_another_slot_is_refused_at_its_slot(#[case] document: &str, #[case] path: &str) {
    assert_refused_at(document, golden, path, "each slot is a closed set of its forms, and B2 is a backup bucket's form alone");
}

#[rstest]
#[case::zone_without_its_identity(&production(r#""zone":{"cloudflare.zone":{}}"#), "environments[0].zone.cloudflare.zone")]
#[case::zone_naming_an_account(&production(r#""zone":{"cloudflare.zone":{"id":"zone:example.com","account":"<account>"}}"#), "environments[0].zone.cloudflare.zone.account")]
#[case::server_without_its_size(
    &production(r#""machines":[{"id":"machine:web","capacity":{"digitalocean.server":{"region":"<region>"}}}]"#),
    "environments[0].machines[0].capacity.digitalocean.server"
)]
#[case::server_naming_itself(
    &production(r#""machines":[{"id":"machine:web","capacity":{"digitalocean.server":{"size":"<plan>","name":"web"}}}]"#),
    "environments[0].machines[0].capacity.digitalocean.server.name"
)]
#[case::r2_bucket_without_its_name(&production(r#""backup":{"cloudflare.r2":{}}"#), "environments[0].backup.cloudflare.r2")]
#[case::b2_bucket_naming_a_region(&production(r#""backup":{"backblaze.b2":{"bucket":"studio-backup","region":"us-west-004"}}"#), "environments[0].backup.backblaze.b2.region")]
#[case::backup_as_a_form_word(&production(r#""backup":"cloudflare.r2""#), "environments[0].backup.cloudflare.r2")]
#[case::tailnet_holding_a_field(&backend(r#""network":{"tailscale.tailnet":{}}"#), "network.tailscale.tailnet")]
fn refused_form_is_named_one_segment_past_its_slot(#[case] document: &str, #[case] path: &str) {
    assert_refused_at(document, golden, path, "a required field, no other field, and a word alone where a form takes none");
}

#[rstest]
#[case::domain_without_its_kind("example.com")]
#[case::kind_of_a_machine("machine:example.com")]
#[case::domain_refused("zone:Example.com")]
fn zone_identity_not_written_zone_and_a_domain_is_refused_whole(#[case] zone: &str) {
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.to_owned() }), "zone: {zone:?}");
}
