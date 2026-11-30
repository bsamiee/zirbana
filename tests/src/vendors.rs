use rstest::rstest;
use zirbana_document::{Refusal, Rule, ZoneId};

use crate::document::{assert_refused_at, decode};

fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

fn production(fields: &str) -> String { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

// --- [REFUSED]

#[rstest]
#[case::bucket_as_a_backend_form(&backend(r#""forms":["backblaze.b2"]"#), "forms[0]")]
#[case::tailnet_as_a_form(&backend(r#""forms":["tailscale.tailnet"]"#), "forms[0]")]
#[case::member_as_a_form(&production(r#""forms":["rustfs"]"#), "environments[0].forms[0]")]
#[case::form_as_a_member(&production(r#""members":["cloudflare.r2"]"#), "environments[0].members[0]")]
fn value_of_another_slot_is_refused_at_its_slot(#[case] document: &str, #[case] path: &str) {
    assert_refused_at(document, decode, path, "each slot is a closed set of its forms, and B2 is a backup bucket's form alone");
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
    assert_refused_at(document, decode, path, "a required field, no other field, and a word alone where a form takes none");
}

#[rstest]
#[case::domain_without_its_kind("example.com")]
#[case::kind_of_a_machine("machine:example.com")]
#[case::domain_refused("zone:Example.com")]
fn zone_identity_not_written_zone_and_a_domain_is_refused_whole(#[case] zone: &str) {
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.to_owned() }), "zone: {zone:?}");
}
