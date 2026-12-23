use rstest::rstest;
use zirbana::errors::{By, Field, Refusal, Rule, Subject};
use zirbana::machine::{ExistingPolicy, ProviderLocation, Server};
use zirbana::names::Name;
use zirbana::reference::{Kind, ZoneId};

use crate::assert_refused_at;
use crate::fixtures::{project, thing};
use crate::refusals::{assert_refusals, checked};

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
fn zone_identity_refuses_an_invalid_kind_or_domain(#[case] zone: &str) {
    assert_eq!(zone.parse::<ZoneId>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: zone.to_owned() }), "zone: {zone:?}");
}

#[rstest]
#[case::adopted(r#"{"aws.vpc":{"region":"us-west-2","existing":"vpc-0a1b2c3d"}}"#)]
#[case::without_a_firewall(r#"{"digitalocean.vpc":{"region":"sfo3"}}"#)]
fn operators_are_refused_on_a_network_the_engine_does_not_filter(#[case] provider: &str) -> Result<(), Refusal> {
    let text = production(&format!(r#""networks":[{{"name":"main","blocks":["10.20.0.0/16"],"operators":["203.0.113.0/24"],"provider":{provider}}}]"#));
    let network = Subject::Network(Name::try_new("main")?);
    let want = [Refusal::Unhonored { subject: Box::new(network), field: Field::Operators, by: By::Unfiltered, within: Box::new(thing(Kind::Environment, "production")?) }];
    assert_refusals(&text, checked, &want, "SSH ranges nothing would apply");
    Ok(())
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

#[test]
fn a_provider_offer_an_existing_server_and_a_purchase_have_distinct_operations() -> Result<(), Box<dyn core::error::Error>> {
    let declaration = production(
        r#""machines":[
        {"id":"machine:quote","capacity":{"digitalocean.server":{"size":"s-2vcpu-4gb","credential":"CATALOG"}}},
        {"id":"machine:find","capacity":{"digitalocean.server":{"size":"s-2vcpu-4gb","region":"nyc3","credential":"OWNED"}},
         "server":{"existing":{"id":"57259","user":"deployer","port":2222,"private":true,"policy":"adopt"}}},
        {"id":"machine:buy","capacity":{"digitalocean.server":{"size":"s-2vcpu-4gb","region":"sfo3","credential":"PURCHASE"}},
         "server":{"digitalocean.droplet":{"image":"ubuntu-26-04-x64","ipv6":true}}}
    ]"#,
    );
    let project = project(&declaration)?;
    let environment = project.environment(&Name::try_new("production")?).ok_or("production")?;
    let got = environment
        .machines
        .iter()
        .map(|machine| {
            let provider = machine.capacity.provider_scope().map(|scope| (scope.location, scope.credential.map(AsRef::as_ref)));
            let existing = match machine.server.as_ref() {
                Some(Server::Existing { id, policy, .. }) => Some((id.as_str(), *policy)),
                _ => None,
            };
            let purchase = match machine.provisioning() {
                Some(Server::Droplet { image, ipv6, .. }) => Some((image.as_str(), *ipv6)),
                _ => None,
            };
            let connection = machine.server_connection().map(|ssh| (ssh.user.as_ref().to_string(), ssh.port.get(), ssh.private));
            (machine.id.name().as_ref(), provider, existing, purchase, connection, machine.uses_ssh())
        })
        .collect::<Vec<_>>();
    let account = |region, credential| Some((ProviderLocation::Digitalocean { region }, Some(credential)));
    assert_eq!(
        got,
        [
            ("quote", account(None, "CATALOG"), None, None, None, false),
            ("find", account(Some("nyc3"), "OWNED"), Some(("57259", ExistingPolicy::Adopt)), None, Some(("deployer".to_owned(), 2222, true)), true),
            ("buy", account(Some("sfo3"), "PURCHASE"), None, Some(("ubuntu-26-04-x64", true)), Some(("root".to_owned(), 22, false)), true),
        ]
    );
    let mismatched = declaration.replace(r#""region":"sfo3","#, "");
    assert_refusals(
        &mismatched,
        checked,
        &[Refusal::Unhonored { subject: Box::new(thing(Kind::Machine, "buy")?), field: Field::Server, by: By::Region, within: Box::new(thing(Kind::Environment, "production")?) }],
        "the catalog can search all regions and a purchase requires one",
    );
    Ok(())
}
