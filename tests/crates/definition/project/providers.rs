use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::InvalidValue;
use zirbana::machine::{Capacity, ProviderLocation};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana::reference::{Origin, ZoneId};
use zirbana_project_tests::{assert_refused, checked, decode};

use crate::assert_refused_at;

// --- [FIXTURES] ------------------------------------------------------------------------

fn backend(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

fn production(fields: &str) -> String { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

fn served(field: &str, value: impl Into<Value>) -> Value { json!({"target":"app:site/process:web",(field):value.into()}) }

fn gateway(operators: &[&str], routes: &[Value], tls: bool) -> String {
    let capacity = json!({"digitalocean.droplet":{"region":"sfo3","size":"s-1vcpu-1gb"}});
    let machine = |name, port, private| json!({"id":format!("machine:{name}"),"capacity":capacity,"existing":name,"connection":{"port":port,"private":private}});
    let machines = json!([machine("web", 2222, false), machine("admin", 80, false), machine("ops", 443, false), machine("other", 443, false), machine("private", 80, true)]);
    let provider = json!({"digitalocean.vpc":{"region":"sfo3"}});
    let networks = json!([
        {"id":"network:separate","provider":provider,"blocks":["10.30.0.0/16"],"operators":["192.0.2.0/24"],"subnets":[{"cidr":"10.30.0.0/24","machines":["machine:other"]}]},
        {"id":"network:main","provider":provider,"blocks":["10.20.0.0/16"],"operators":operators,"subnets":[
            {"cidr":"10.20.0.0/24","machines":["machine:web","machine:private"]},
            {"cidr":"10.20.1.0/24","machines":["machine:admin","machine:ops"]}
        ]}
    ]);
    let ingress = json!({"machine":"machine:web","certificates":tls.then(|| json!({"email":"ops@example.org"}))});
    backend(&format!(
        r#""apps":[{{"id":"app:site","source":{{"files":{{"folder":"public"}}}}}}],
        "environments":[{{"id":"environment:production","zone":{{"cloudflare.zone":{{"id":"zone:example.org"}}}},
            "machines":{machines},"networks":{networks},"ingress":{ingress},"routes":{}}}]"#,
        json!(routes)
    ))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OPERATOR_ACCESS]

#[test]
fn each_created_network_with_public_ssh_requires_its_own_ranges() -> Result<(), DocumentError> {
    let capacity = json!({"aws.ec2":{"region":"us-west-2","instanceType":"t3.small"}});
    let launched = |name, public| {
        let launch = json!({"aws.ec2":{"region":"us-west-2","instanceType":"t3.small","ami":"ami-0123456789abcdef0","publicIp":public}});
        json!({"id":format!("machine:{name}"),"capacity":launch,"connection":{"user":"ubuntu"}})
    };
    let retained = |name, id| json!({"id":format!("machine:{name}"),"capacity":capacity,"existing":id,"connection":{"port":2022}});
    let machines = json!([
        {"id":"machine:quote","capacity":capacity},
        launched("internal", false),
        launched("public", true),
        retained("admin", "i-0123456789abcdef0"),
        retained("external", "i-0123456789abcdef1"),
        retained("local", "i-0123456789abcdef2")
    ]);
    let created = json!({"aws.vpc":{"region":"us-west-2"}});
    let blocks = ["10.10.0.0/16"];
    let subnets = |members: &[&str]| json!([{"cidr":"10.10.0.0/24","machines":members}]);
    let networks = json!([
        {"id":"network:internal","provider":created,"blocks":blocks,"subnets":subnets(&["machine:quote", "machine:internal"])},
        {"id":"network:edge","provider":created,"blocks":blocks,"subnets":subnets(&["machine:public"])},
        {"id":"network:admin","provider":created,"blocks":blocks,"subnets":subnets(&["machine:admin"]),"operators":[]},
        {"id":"network:adopted","provider":created,"adopt":"vpc-0123456789abcdef0","blocks":blocks,"subnets":subnets(&["machine:external"])},
        {"id":"network:local","blocks":blocks,"subnets":subnets(&["machine:local"])}
    ]);
    let text = production(&format!(r#""machines":{machines},"networks":{networks}"#));
    let want = &["`environment:production` networks[1].operators", "`environment:production` networks[2].operators"];
    assert_refused(checked(&text)?, want, "`edge` omits operators and `admin` declares an empty list");
    Ok(())
}

#[test]
fn adopted_and_unmanaged_networks_refuse_operator_ranges() -> Result<(), DocumentError> {
    let text = production(
        r#""networks":[
        {"id":"network:adopted","blocks":["10.10.0.0/16"],"operators":["203.0.113.0/24"],"provider":{"digitalocean.vpc":{"region":"sfo3"}},"adopt":"5a4981aa-9653-4bd1-bef5-d6bff52042e4"},
        {"id":"network:local","blocks":["10.20.0.0/16"],"operators":["2001:db8::/48"]}
    ]"#,
    );
    let want = &["`environment:production` networks[0].operators", "`environment:production` networks[1].operators"];
    assert_refused(checked(&text)?, want, "operator ranges require ownership even before any machine joins");
    Ok(())
}

#[rstest]
#[case::inferred_route_past_half_of_ipv4(&["0.0.0.0/1", "::/0"], &[], false, &["`machine:admin` connection.port"])]
#[case::every_source_with_ipv4_in_two_halves(&["::/0", "128.0.0.0/1", "0.0.0.0/1"], &[], true, &[])]
#[case::public_subdomain_past_an_ipv6_prefix(
    &["0.0.0.0/0", "2001:db8::/48"],
    &[served("visibility", "private"), served("subdomain", "www")],
    true,
    &["`machine:admin` connection.port", "`machine:ops` connection.port"]
)]
#[case::private_apex(&["0.0.0.0/0", "2001:db8::/48"], &[served("visibility", "private")], true, &[])]
#[case::tunneled_apex(&["0.0.0.0/0", "2001:db8::/48"], &[served("edge", json!({"cloudflare.tunnel":{}}))], true, &[])]
fn public_ingress_cannot_widen_ssh_access_on_its_network(#[case] operators: &[&str], #[case] routes: &[Value], #[case] tls: bool, #[case] want: &[&str]) -> Result<(), DocumentError> {
    assert_refused(checked(&gateway(operators, routes, tls))?, want, &format!("operators {operators:?}, certificates: {tls}, routes {}", json!(routes)));
    Ok(())
}

#[test]
fn each_network_opens_its_own_public_ssh_and_gateway_ports() -> Result<(), Box<dyn core::error::Error>> {
    let document = decode(&gateway(&["0.0.0.0/0", "::/0"], &[], true))?;
    let environment = document.environment(&Name::try_new("production")?).ok_or("production")?;
    let ports = environment.networks.iter().map(|network| {
        let ssh = environment.public_ssh_ports(network).map(NonZero::get).collect::<BTreeSet<_>>();
        (network.id.name().as_ref(), (ssh, network.ingress_ports(environment.ingress.as_ref()).collect::<BTreeSet<_>>()))
    });
    let want = [("main", (BTreeSet::from([80, 443, 2222]), BTreeSet::from([80, 443]))), ("separate", (BTreeSet::from([443]), BTreeSet::new()))];
    assert_eq!(ports.collect::<BTreeMap<_, _>>(), BTreeMap::from(want), "SSH ports, then gateway ports, for each network");
    Ok(())
}

// --- [DECLARATIONS]

#[rstest]
#[case::bucket_as_a_backend_form(backend, "hosted", "backblaze.b2", "hosted[0]")]
#[case::tailnet_as_a_form(backend, "hosted", "tailscale.tailnet", "hosted[0]")]
#[case::self_hosted_service_as_hosted(production, "hosted", "rustfs", "environments[0].hosted[0]")]
#[case::hosted_service_as_self_hosted(production, "selfHosted", "cloudflare.objectStorage", "environments[0].selfHosted[0]")]
fn provider_kind_is_rejected_in_an_unrelated_slot(#[case] scope: fn(&str) -> String, #[case] field: &str, #[case] tag: &str, #[case] path: &str) {
    let document = scope(&format!(r#""{field}":["{tag}"]"#));
    assert_refused_at(&document, path, &format!("unknown variant `{tag}`"));
}

#[rstest]
#[case::zone_without_its_identity(&production(r#""zone":{"cloudflare.zone":{}}"#), "environments[0].zone.cloudflare.zone", "missing field `id`")]
#[case::server_without_its_size(
    &production(r#""machines":[{"id":"machine:web","capacity":{"digitalocean.droplet":{"region":"<region>"}}}]"#),
    "environments[0].machines[0].capacity.digitalocean.droplet",
    "missing field `size`"
)]
#[case::server_naming_itself(
    &production(r#""machines":[{"id":"machine:web","capacity":{"digitalocean.droplet":{"size":"<plan>","name":"web"}}}]"#),
    "environments[0].machines[0].capacity.digitalocean.droplet.name",
    "unknown field `name`"
)]
#[case::r2_bucket_without_its_name(&production(r#""backup":{"store":{"cloudflare.r2":{}}}"#), "environments[0].backup.store.cloudflare.r2", "missing field `bucket`")]
#[case::b2_bucket_naming_a_region(
    &production(r#""backup":{"store":{"backblaze.b2":{"bucket":"studio-backup","region":"us-west-004"}}}"#),
    "environments[0].backup.store.backblaze.b2.region",
    "unknown field `region`"
)]
#[case::backup_as_a_form_word(&production(r#""backup":{"store":"cloudflare.r2"}"#), "environments[0].backup.store.cloudflare.r2", "invalid type: unit variant")]
#[case::tailnet_without_a_selector(&backend(r#""network":{"tailscale.tailnet":{}}"#), "network.tailscale.tailnet", "missing field `tailnet`")]
fn malformed_provider_declaration_reports_its_tag_and_cause(#[case] document: &str, #[case] path: &str, #[case] reason: &str) { assert_refused_at(document, path, reason); }

#[rstest]
#[case::domain_without_its_kind("example.com")]
#[case::kind_of_a_machine("machine:example.com")]
#[case::domain_refused("zone:Example.com")]
fn zone_identity_refuses_an_invalid_kind_or_domain(#[case] zone: &str) {
    assert_matches!(zone.parse::<ZoneId>(), Err(InvalidValue { found, .. }) if found == zone, "zone: {zone:?}");
}

#[test]
fn backups_require_their_own_destination_even_when_apps_use_object_storage() -> Result<(), DocumentError> {
    let text = backend(
        r#"
        "hosted":[{"cloudflare.objectStorage":{}}],
        "apps":[{"id":"app:photos","source":{"node":{"path":"apps/photos"}},"resources":{"uploads":{"bucket":{"name":"receipts"}}}}],
        "state":{"s3Compatible":{"bucket":"receipts","endpoint":"https://objects.example.com","region":"region-a","credential":"STATE"}},
        "environments":[
            {"id":"environment:same",
             "backup":{"store":{"s3Compatible":{"bucket":"receipts","endpoint":"https://objects.example.com/","region":"region-a","credential":"RECOVERY"}},"schedule":{"every":"PT8H","keep":3}}},
            {"id":"environment:other",
             "backup":{"store":{"s3Compatible":{"bucket":"receipts","endpoint":"https://archive.example.com","region":"region-b","credential":"ARCHIVE"}},"schedule":{"every":"PT12H","keep":5}}}
        ]
    "#,
    );
    let want = &["`environment:same` backup.store <- the backend state"];
    assert_refused(checked(&text)?, want, "one bucket at the state endpoint, and the same name at a separate endpoint");
    Ok(())
}

#[test]
fn a_provider_offer_an_existing_server_and_a_purchase_have_distinct_operations() -> Result<(), Box<dyn core::error::Error>> {
    let declaration = production(
        r#""machines":[
        {"id":"machine:quote","capacity":{"digitalocean.droplet":{"size":"s-2vcpu-4gb","credential":"CATALOG"}}},
        {"id":"machine:find","capacity":{"digitalocean.droplet":{"size":"s-2vcpu-4gb","region":"nyc3","credential":"OWNED"}},
         "adopt":"57259","connection":{"user":"deployer","port":2222,"private":true}},
        {"id":"machine:buy","capacity":{"digitalocean.droplet":{"size":"s-2vcpu-4gb","region":"sfo3","credential":"PURCHASE","image":"ubuntu-26-04-x64","ipv6":true}}}
    ]"#,
    );
    let document = decode(&declaration)?;
    let environment = document.environment(&Name::try_new("production")?).ok_or("production")?;
    let got = environment
        .machines
        .iter()
        .map(|machine| {
            let provider = machine.capacity.provider_scope().map(|scope| (scope.location, scope.credential.map(AsRef::as_ref)));
            let purchase = match &machine.capacity {
                Capacity::Digitalocean(droplet) => droplet.image.as_deref().map(|image| (image, droplet.ipv6)),
                _ => None,
            };
            let connection = machine.server_connection().map(|ssh| (ssh.user.to_string(), ssh.port.get(), ssh.private));
            (machine.id.name().as_ref(), provider, &machine.origin, purchase, connection, machine.uses_ssh())
        })
        .collect_vec();
    let account = |region, credential| Some((ProviderLocation::Digitalocean { region }, Some(credential)));
    assert_eq!(
        got,
        [
            ("quote", account(None, "CATALOG"), &Origin::Create, None, None, false),
            ("find", account(Some("nyc3"), "OWNED"), &Origin::Adopt("57259".to_owned()), None, Some(("deployer".to_owned(), 2222, true)), true),
            ("buy", account(Some("sfo3"), "PURCHASE"), &Origin::Create, Some(("ubuntu-26-04-x64", true)), Some(("root".to_owned(), 22, false)), true),
        ],
        "account, provisioning and SSH settings must follow the selected operation"
    );
    Ok(())
}

#[test]
fn a_region_is_optional_for_an_offer_and_required_for_purchase() -> Result<(), DocumentError> {
    let text = production(
        r#""machines":[
        {"id":"machine:quote","capacity":{"digitalocean.droplet":{"size":"s-2vcpu-4gb"}}},
        {"id":"machine:buy","capacity":{"digitalocean.droplet":{"size":"s-2vcpu-4gb","image":"ubuntu-26-04-x64"}}}
    ]"#,
    );
    assert_refused(checked(&text)?, &["`environment:production` machines[1].capacity"], "the two machines request the same offer");
    Ok(())
}
