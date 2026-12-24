use core::assert_matches;

use rstest::rstest;
use zirbana::errors::InvalidValue;
use zirbana::machine::{ExistingPolicy, ProviderLocation, Server};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::reference::ZoneId;
use zirbana_project_tests::{assert_refused, checked, project};

use crate::assert_refused_at;

fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

fn production(fields: &str) -> String { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

const CREATED: &str = r#"{"digitalocean.vpc":{"region":"sfo3"}}"#;
const ADOPTED: &str = r#"{"digitalocean.vpc":{"region":"sfo3","existing":"5a4981aa-9653-4bd1-bef5-d6bff52042e4"}}"#;
const UNMANAGED: &str = "null";
const RANGES: &str = r#"["203.0.113.0/24"]"#;
const OPERATORS: &str = "`environment:production` networks[0].operators";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::bucket_as_a_backend_form(&backend(r#""hosted":["backblaze.b2"]"#), "hosted[0]", "unknown variant `backblaze.b2`")]
#[case::tailnet_as_a_form(&backend(r#""hosted":["tailscale.tailnet"]"#), "hosted[0]", "unknown variant `tailscale.tailnet`")]
#[case::self_hosted_service_as_hosted(&production(r#""hosted":["rustfs"]"#), "environments[0].hosted[0]", "unknown variant `rustfs`")]
#[case::hosted_service_as_self_hosted(&production(r#""selfHosted":["cloudflare.r2"]"#), "environments[0].selfHosted[0]", "unknown variant `cloudflare.r2`")]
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
    assert_matches!(zone.parse::<ZoneId>(), Err(InvalidValue { found, .. }) if found == zone, "zone: {zone:?}");
}

#[rstest]
#[case::created_with_public_ssh_and_ranges(CREATED, RANGES, false, true, &[])]
#[case::created_with_public_ssh_and_no_ranges(CREATED, "[]", false, true, &[OPERATORS])]
#[case::created_with_private_ssh_alone(CREATED, "[]", true, true, &[])]
#[case::created_beside_a_public_machine_outside_it(CREATED, "[]", false, false, &[])]
#[case::adopted_with_public_ssh(ADOPTED, "[]", false, true, &[])]
#[case::adopted_with_ranges(ADOPTED, RANGES, false, true, &[OPERATORS])]
#[case::without_a_provider(UNMANAGED, "[]", false, true, &[])]
#[case::without_a_provider_and_with_ranges(UNMANAGED, RANGES, false, true, &[OPERATORS])]
fn operator_ranges_accompany_public_ssh_on_a_created_network(
    #[case] provider: &str,
    #[case] operators: &str,
    #[case] is_private: bool,
    #[case] is_member: bool,
    #[case] want: &[&str],
) -> Result<(), Box<dyn core::error::Error>> {
    let members = if is_member { r#""machine:web""# } else { "" };
    let text = production(&format!(
        r#""machines":[{{"id":"machine:web","capacity":{{"digitalocean.server":{{"size":"s-1vcpu-1gb","region":"sfo3"}}}},"server":{{"existing":{{"id":"57259","private":{is_private}}}}}}}],
        "networks":[{{"name":"main","blocks":["10.20.0.0/16"],"subnets":[{{"cidr":"10.20.1.0/24","machines":[{members}]}}],"operators":{operators},"provider":{provider}}}]"#
    ));
    assert_refused(checked(&text)?, want, &format!("private SSH: {is_private}, member: {is_member}, operators {operators} at {provider}"));
    Ok(())
}

#[test]
fn backups_require_their_own_destination_even_when_apps_use_object_storage() -> Result<(), DocumentError> {
    let text = backend(
        r#"
        "hosted":["cloudflare.r2"],
        "apps":[{"id":"app:photos","source":{"node":{"folder":"apps/photos"}},"resources":{"uploads":{"bucket":{"name":"receipts"}}}}],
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
    let want = &["`environment:same` backup <- the backend state", "`environment:missing` backupPolicy"];
    assert_refused(checked(&text)?, want, "one bucket at the state endpoint, the same name at a separate endpoint, and a schedule without a destination");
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
    let environment = project.document().environment(&Name::try_new("production")?).ok_or("production")?;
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
    assert_refused(checked(&mismatched)?, &["`machine:buy` server"], "the catalog can search all regions and a purchase requires one");
    Ok(())
}
