use core::error::Error;

use itertools::Itertools;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::decoding;
use zirbana::errors::Site;
use zirbana::machine::ProviderLocation::{Aws, Azure, Digitalocean, Google, Incus};
use zirbana::machine::{ProviderLocation, ProviderScope, Reach, ServerConnection};
use zirbana::project::Rename;
use zirbana::{App, Document, Environment, project::DocumentError, provider::incus::Endpoint, reference::Address};
use zirbana_project_tests::{decode, places::Places};

// --- [FIXTURES] ------------------------------------------------------------------------

fn backend(fields: &str) -> Result<Document, DocumentError> { decode(&format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#)) }

fn production(fields: &str) -> Result<Document, DocumentError> { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

fn ingress(host: &str) -> String {
    format!(r#""machines":[{{"id":"machine:{host}","capacity":{{"ssh":{{"host":"{host}.internal"}}}}}}],"ingress":{{"machine":"machine:{host}","addresses":["203.0.113.7"]}}"#)
}

fn connection(user: &str, port: u16, private: Option<bool>) -> Result<ServerConnection, Box<dyn Error>> { Ok(ServerConnection { user: user.parse()?, port: port.try_into()?, private }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[test]
fn route_hostnames_combine_environment_labels_and_subdomains() -> Result<(), Box<dyn Error>> {
    let stated = r#""zone":{"externalZone":{"id":"zone:example.com"}},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700}],
        "routes":[{"target":"container:search"},{"target":"container:search","subdomain":"www"},{"target":"identity"},
            {"target":"identity","subdomain":"login","zone":{"externalZone":{"id":"zone:example.net"}}}]"#;
    let environments = [("production", ""), ("staging", r#""label":"next","#)].map(|(name, label)| format!(r#"{{"id":"environment:{name}",{label}{},{stated}}}"#, ingress(name)));
    let document = backend(&format!(r#""environments":[{}]"#, environments.join(",")))?;
    let addresses = document.environments.iter().flat_map(|environment| environment.routes.iter().filter_map(move |route| environment.route_address(route).transpose()));
    let hosts = addresses.map_ok(|address| address.fqdn.to_string()).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(hosts, ["example.com", "www.example.com", "auth.example.com", "login.example.net", "next.example.com", "next-www.example.com", "next-auth.example.com", "next-login.example.net"]);
    Ok(())
}

#[rstest]
#[case::no_route("", "zone:example.com")]
#[case::one_of_two_routes_is_public(r#"{"target":"identity"},{"target":"identity","visibility":"private"}"#, "zone:example.com")]
#[case::the_public_route_is_in_another_zone(r#"{"target":"identity","visibility":"private"},{"target":"identity","zone":{"externalZone":{"id":"zone:example.net"}}}"#, "zone:example.net")]
fn served_zones_exclude_zones_with_only_private_routes(#[case] routes: &str, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let document = production(&format!(r#""zone":{{"externalZone":{{"id":"zone:example.com"}}}},{},"routes":[{routes}]"#, ingress("web")))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (addressed, _) = environment.addressed_routes(&document.apps);
    let served = environment.served_zones(addressed.iter().map(|(_, route)| route)).into_iter().map(|zone| zone.id().to_string()).collect_vec();
    assert_eq!(served, [want]);
    Ok(())
}

// --- [MACHINES]

#[rstest]
#[case::reached_over_ssh(r#""capacity":{"ssh":{"host":"a.internal"}}"#, Reach::Direct(&"a.internal".parse()?, connection("root", 22, None)?))]
#[case::priced(r#""capacity":{"digitalocean.droplet":{"size":"s"}}"#, Reach::Priced)]
#[case::bought(r#""capacity":{"digitalocean.droplet":{"size":"s","region":"r","launch":{"image":"i"}}},"connection":{"user":"deploy"}"#, Reach::Created(connection("deploy", 22, Some(false))?))]
#[case::found(r#""existing":"1","capacity":{"digitalocean.droplet":{"size":"s"}},"connection":{"user":"deploy","port":2222,"private":true}"#, Reach::Found(connection("deploy", 2222, Some(true))?))]
#[case::bought_at_google(
    r#""capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m","launch":{"image":"i","subnetwork":"n"}}},"connection":{"user":"deploy"}"#,
    Reach::Created(connection("deploy", 22, Some(true))?)
)]
#[case::bought_at_google_with_a_public_address(
    r#""capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m","launch":{"image":"i","subnetwork":"n","externalIp":true}}},"connection":{"user":"deploy"}"#,
    Reach::Created(connection("deploy", 22, Some(false))?)
)]
#[case::made_in_incus(r#""capacity":{"incus.machine":{"endpoint":{"unix":"/run/incus"},"project":"p","launch":{"image":"i"}}}"#, Reach::Created(connection("root", 22, Some(true))?))]
#[case::found_in_incus(r#""existing":"1","capacity":{"incus.machine":{"endpoint":{"unix":"/run/incus"},"project":"p"}}"#, Reach::Found(connection("root", 22, None)?))]
fn machine_origin_and_capacity_determine_ssh_access(#[case] stated: &str, #[case] expected: Reach<'_>) -> Result<(), Box<dyn Error>> {
    let document = production(&format!(r#""machines":[{{"id":"machine:web",{stated}}}]"#))?;
    let machine = document.environments.first().and_then(|environment| environment.machines.first()).ok_or("missing machine")?;
    assert_eq!(machine.reach(), expected, "{stated}");
    Ok(())
}

#[rstest]
#[case::aws_zones(Aws { region: "us-east-1", zone: Some("us-east-1a") }, Aws { region: "us-east-1", zone: Some("us-east-1b") }, [false, true])]
#[case::aws_zone_by_name_and_by_id(Aws { region: "us-east-1", zone: Some("us-east-1a") }, Aws { region: "us-east-1", zone: Some("use1-az4") }, [true, true])]
#[case::aws_unstated_zone(Aws { region: "us-east-1", zone: None }, Aws { region: "us-east-1", zone: Some("us-east-1b") }, [true, true])]
#[case::aws_regions(Aws { region: "us-east-1", zone: None }, Aws { region: "us-west-2", zone: None }, [false, false])]
#[case::azure_zones(Azure { subscription: "ABC", region: "WestUS2", zone: Some("1") }, Azure { subscription: "abc", region: "westus2", zone: Some("2") }, [false, true])]
#[case::azure_spelling(Azure { subscription: "ABC", region: "WestUS2", zone: None }, Azure { subscription: "abc", region: "westus2", zone: None }, [true, true])]
#[case::azure_regions(Azure { subscription: "a", region: "westus2", zone: None }, Azure { subscription: "a", region: "eastus2", zone: None }, [false, false])]
#[case::azure_subscriptions(Azure { subscription: "a", region: "westus2", zone: None }, Azure { subscription: "b", region: "westus2", zone: None }, [false, false])]
#[case::google_zones(Google { project: "p", zone: Some("us-east1-b") }, Google { project: "p", zone: Some("us-east1-c") }, [false, true])]
#[case::google_projects(Google { project: "p", zone: Some("us-east1-b") }, Google { project: "q", zone: Some("us-east1-b") }, [false, false])]
#[case::digitalocean_regions(Digitalocean { region: Some("fra1") }, Digitalocean { region: Some("sfo3") }, [false, false])]
#[case::digitalocean_unstated_region(Digitalocean { region: Some("fra1") }, Digitalocean { region: None }, [true, true])]
#[case::incus_servers(Incus { endpoint: &Endpoint::Unix("/run/a".parse()?), project: "p" }, Incus { endpoint: &Endpoint::Unix("/run/b".parse()?), project: "p" }, [false, false])]
#[case::incus_projects(Incus { endpoint: &Endpoint::Unix("/run/a".parse()?), project: "p" }, Incus { endpoint: &Endpoint::Unix("/run/a".parse()?), project: "q" }, [false, false])]
fn disk_and_snapshot_moves_respect_zones_and_regions(#[case] from: ProviderLocation<'_>, #[case] to: ProviderLocation<'_>, #[case] want: [bool; 2]) -> Result<(), Box<dyn Error>> {
    let document = production(
        r#""machines":[{"id":"machine:web","capacity":{"digitalocean.droplet":{"size":"s"}}}],
        "disks":[{"id":"disk:data","on":"machine:web","size":"1GB"}],"snapshots":[{"id":"snapshot:copy","source":"disk:data"}]"#,
    )?;
    let [from, to] = [from, to].map(|location| ProviderScope { credential: None, location });
    let moves = document.environments.iter().flat_map(Environment::assets).map(|asset| [asset.compatible_with(from, to), asset.compatible_with(to, from)]);
    assert_eq!(moves.collect_vec(), want.map(|allowed| [allowed; 2]), "a disk, then a snapshot, in both directions");
    Ok(())
}

#[rstest]
#[case::by_the_network(json!([]), &[22], &[80])]
#[case::by_its_own_groups(json!(["sg-1"]), &[], &[])]
fn network_rules_open_ports_for_machines_without_security_groups(#[case] groups: Value, #[case] logins: &[u16], #[case] public: &[u16]) -> Result<(), Box<dyn Error>> {
    let web = json!({ "id": "machine:web", "capacity": { "aws.ec2": { "region": "us-east-1", "instanceType": "t3.small", "launch": { "ami": "ami-1", "securityGroups": groups } } },
        "connection": { "user": "ubuntu" } });
    let network = json!({ "id": "network:main", "provider": { "aws.vpc": { "region": "us-east-1" } }, "blocks": ["10.0.0.0/16"], "operators": ["203.0.113.7/32"],
        "subnets": [{ "cidr": "10.0.0.0/24", "location": "us-east-1a", "machines": ["machine:web"] }] });
    let document = production(&format!(r#""machines":[{web}],"networks":[{network}],"ingress":{{"machine":"machine:web"}}"#))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let vpc = environment.networks.first().ok_or("the network")?;
    let ssh = environment.public_ssh(vpc).map(|(_, port)| port.get()).collect_vec();
    let ports = environment.ingress_ports(vpc, environment.ingress.as_ref()).collect_vec();
    assert_eq!((ssh.as_slice(), ports.as_slice()), (logins, public));
    Ok(())
}

// --- [APP_RESOURCES]

#[test]
fn messages_use_the_named_database_or_the_only_database() -> Result<(), DocumentError> {
    let document = backend(
        r#""apps":[
        {"id":"app:one","source":{"node":{"path":"one"}},"resources":{"db":{"postgres":{}},"sent":{"queue":{"name":"jobs"}},"log":{"stream":{}}}},
        {"id":"app:two","source":{"node":{"path":"two"}},"resources":{"db":{"postgres":{}},"other":{"postgres":{}},
            "got":{"receive":{"queue":{"name":"jobs"},"database":"other"}},"log":{"stream":{}},"kept":{"stream":{"database":"other"}}}}]"#,
    )?;
    let published = document.apps.iter().flat_map(|app| app.resources.keys().filter_map(move |key| Some((app.id.name().as_ref(), key.as_ref(), app.publishing_database(key)?.as_ref()))));
    assert_eq!(published.collect_vec(), [("one", "log", "db"), ("one", "sent", "db"), ("two", "got", "other"), ("two", "kept", "other")]);
    Ok(())
}

#[test]
fn file_servers_receive_only_public_identity_urls() -> Result<(), DocumentError> {
    let document = backend(
        r#""apps":[{"id":"app:site","source":{"files":{"folder":"site"}},"resources":{"db":{"postgres":{}},"files":{"bucket":{}},"cache":{"cache":{}},"kv":{"kv":{}},
            "log":{"stream":{}},"jobs":{"queue":{}},"login":{"identity":{"callback":"/login"}},"api":{"identity":{}}}}]"#,
    )?;
    let variables = document.apps.iter().flat_map(App::connections).flat_map(|(_, connection)| connection.fields).map(|field| field.variable.to_string());
    let sensitive = variables.filter(|name| ["PASSWORD", "SECRET", "_URL"].iter().any(|word| name.contains(word))).collect_vec();
    let public = ["ZIRBANA_API_DISCOVERY_URL", "ZIRBANA_API_JWKS_URL", "ZIRBANA_LOGIN_DISCOVERY_URL", "ZIRBANA_LOGIN_JWKS_URL"];
    assert_eq!(sensitive, public);
    Ok(())
}

// --- [ADDRESSES]

#[test]
fn renames_rewrite_recorded_app_and_resource_addresses() -> Result<(), Box<dyn Error>> {
    let document = backend(
        r#""apps":[{"id":"app:shop","source":{"node":{"path":"shop","env":{"LABEL":{"output":{"from":"app:shop/setting:label","field":"value"}}}}},
        "aliases":["app:store"],"settings":{"label":"app:store"},"resources":{"db":{"postgres":{"aliases":["app:shop/database:main"]}},"views":{"cache":{"aliases":["app:store/cache:pages"]}}}}]"#,
    )?;
    let renames = document.renames(None);
    let current = document.apps.into_iter().next().ok_or("shop")?;
    let source = br#"{"node":{"path":"shop","env":{"LABEL":{"output":{"from":"app:store/setting:label","field":"value"}}}}}"#;
    let recorded = App { id: "app:store".parse()?, source: decoding::read(source)?, ..current.clone() };
    assert_eq!(recorded.renamed(&renames), current);
    let addresses = ["app:store/database:main", "app:store/cache:pages", "app:store-2/database:main"].into_iter().map(str::parse::<Address>).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(addresses.renamed(&renames), ["app:shop/database:db".parse()?, "app:shop/cache:views".parse()?, "app:store-2/database:main".parse()?]);
    Ok(())
}

#[rstest]
#[case::on_this_computer(None, ["local.containers[0]", ""])]
#[case::in_an_environment(Some("production"), ["environments[0].containers[0]", "environments[0]"])]
fn diagnostics_point_to_the_declaration_or_its_enclosing_scope(#[case] within: Option<&str>, #[case] want: [&str; 2]) -> Result<(), Box<dyn Error>> {
    let search = r#""containers":[{"id":"container:search","image":"busybox:1.37.0"}]"#;
    let document = backend(&format!(r#""local":{{{search}}},"environments":[{{"id":"environment:production",{search}}}]"#))?;
    let (_, places) = Places::of(&json!(document));
    let scope = document.environments.iter().find(|environment| within == Some(environment.id.name().as_ref()));
    let refused = |subject: &str| subject.parse::<Address>().map(|address| Site::from(address).refuse("is refused"));
    let located = places.map()?.locate(&document, scope, nev![refused("container:search")?, refused("instance:main-app-shop-db")?]);
    assert_eq!(located.iter().filter_map(|found| places.found(found.position.as_ref())).map(ToString::to_string).collect_vec(), want);
    Ok(())
}
