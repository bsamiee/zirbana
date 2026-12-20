use rstest::rstest;
use zirbana_document::error::{By, Field, Refusal, Rule, Subject};
use zirbana_document::identity::{Kind, ZoneId};

use crate::document::{assert_refusals, assert_refused_at, checked, thing};

fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

fn production(fields: &str) -> String { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

// --- [REFUSED]

#[rstest]
#[case::bucket_as_a_backend_form(&backend(r#""forms":["backblaze.b2"]"#), "forms[0]", "unknown variant `backblaze.b2`")]
#[case::tailnet_as_a_form(&backend(r#""forms":["tailscale.tailnet"]"#), "forms[0]", "unknown variant `tailscale.tailnet`")]
#[case::member_as_a_form(&production(r#""forms":["rustfs"]"#), "environments[0].forms[0]", "unknown variant `rustfs`")]
#[case::form_as_a_member(&production(r#""members":["cloudflare.r2"]"#), "environments[0].members[0]", "unknown variant `cloudflare.r2`")]
fn provider_kind_is_rejected_in_an_unrelated_slot(#[case] document: &str, #[case] path: &str, #[case] reason: &str) { assert_refused_at(document, path, reason); }

#[rstest]
#[case::zone_without_its_identity(&production(r#""zone":{"cloudflare.zone":{}}"#), "environments[0].zone.cloudflare.zone", "missing field `id`")]
#[case::server_without_its_size(
    &production(r#""machines":[{"id":"machine:web","capacity":{"digitalocean.server":{"region":"<region>"}}}]"#),
    "environments[0].machines[0].capacity.digitalocean.server",
    "missing field `size`"
)]
#[case::server_naming_itself(
    &production(r#""machines":[{"id":"machine:web","capacity":{"digitalocean.server":{"size":"<plan>","name":"web"}}}]"#),
    "environments[0].machines[0].capacity.digitalocean.server.name",
    "unknown field `name`"
)]
#[case::r2_bucket_without_its_name(&production(r#""backup":{"cloudflare.r2":{}}"#), "environments[0].backup.cloudflare.r2", "missing field `bucket`")]
#[case::b2_bucket_naming_a_region(
    &production(r#""backup":{"backblaze.b2":{"bucket":"studio-backup","region":"us-west-004"}}"#),
    "environments[0].backup.backblaze.b2.region",
    "unknown field `region`"
)]
#[case::backup_as_a_form_word(&production(r#""backup":"cloudflare.r2""#), "environments[0].backup.cloudflare.r2", "invalid type: unit variant")]
#[case::tailnet_without_a_selector(&backend(r#""network":{"tailscale.tailnet":{}}"#), "network.tailscale.tailnet", "missing field `tailnet`")]
fn malformed_provider_declaration_reports_its_tag_and_cause(#[case] document: &str, #[case] path: &str, #[case] reason: &str) { assert_refused_at(document, path, reason); }

#[rstest]
#[case::domain_without_its_kind("example.com")]
#[case::kind_of_a_machine("machine:example.com")]
#[case::domain_refused("zone:Example.com")]
fn zone_identity_not_written_zone_and_a_domain_is_refused_whole(#[case] zone: &str) {
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.to_owned() }), "zone: {zone:?}");
}

#[test]
fn backups_require_their_own_destination_even_when_apps_use_object_storage() -> Result<(), Refusal> {
    let text = backend(
        r#"
        "forms":["cloudflare.r2"],
        "apps":[{"id":"app:photos","source":{"node":{"folder":"apps/photos"}},"needs":{"uploads":{"bucket":{"name":"receipts"}}}}],
        "state":{"s3.compatible":{"bucket":"receipts","endpoint":"https://objects.example.com","region":"region-a","credential":"STATE"}},
        "environments":[
            {"id":"environment:same",
             "backup":{"s3.compatible":{"bucket":"receipts","endpoint":"https://objects.example.com/","region":"region-a","credential":"RECOVERY"}},
             "backupPolicy":{"every":"PT8H","keep":3}},
            {"id":"environment:other",
             "backup":{"s3.compatible":{"bucket":"receipts","endpoint":"https://archive.example.com","region":"region-b","credential":"ARCHIVE"}},
             "backupPolicy":{"every":"PT12H","keep":5}},
            {"id":"environment:missing","backupPolicy":{"every":"PT3H","keep":7}}
        ]
    "#,
    );
    let want = [
        Refusal::Unhonored { subject: Box::new(thing(Kind::Environment, "same")?), field: Field::Backup, by: By::Backup, within: Box::new(Subject::Backend) },
        Refusal::Unhonored { subject: Box::new(thing(Kind::Environment, "missing")?), field: Field::BackupPolicy, by: By::BackupDestination, within: Box::new(Subject::Backend) },
    ];
    assert_refusals(&text, checked, &want, "one bucket at the state endpoint, the same name at a separate endpoint, and a schedule without a destination");
    Ok(())
}
