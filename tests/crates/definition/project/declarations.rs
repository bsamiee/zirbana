use itertools::Itertools;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::Site;
use zirbana::machine::ProviderLocation::{Aws, Azure, Digitalocean, Google, Incus};
use zirbana::machine::{ProviderLocation, ProviderScope, Reach, ServerConnection};
use zirbana::provider::incus::Endpoint;
use zirbana::reference::Address;
use zirbana::{App, Environment};
use zirbana_project_tests::decode;
use zirbana_project_tests::places::Places;

type Failure = Box<dyn core::error::Error>;

// --- [VALUES] --------------------------------------------------------------------------

const ENTRANCE: &str = r#""machines":[{"id":"machine:web","capacity":{"ssh":{"host":"web.internal"}}}],"ingress":{"machine":"machine:web","addresses":["203.0.113.7"]}"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn studio(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#) }

fn production(fields: &str) -> String { studio(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

#[expect(clippy::expect_used, reason = "Each path is a literal of a case")]
fn socket(path: &str) -> Endpoint { Endpoint::Unix(path.parse().expect("the path of a socket")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_route_answers_at_its_subdomain_under_the_label_of_its_environment() -> Result<(), Failure> {
    let stated = r#""zone":{"externalZone":{"id":"zone:example.com"}},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700}],
        "routes":[{"target":"container:search"},{"target":"container:search","subdomain":"www"},{"target":"identity"},
            {"target":"identity","subdomain":"login","zone":{"externalZone":{"id":"zone:example.net"}}}]"#;
    let entrance = |host| format!(r#""machines":[{{"id":"machine:{host}","capacity":{{"ssh":{{"host":"{host}.internal"}}}}}}],"ingress":{{"machine":"machine:{host}","addresses":["203.0.113.7"]}}"#);
    let environments = [("production", ""), ("staging", r#""label":"next","#)].map(|(name, label)| format!(r#"{{"id":"environment:{name}",{label}{},{stated}}}"#, entrance(name)));
    let document = decode(&studio(&format!(r#""environments":[{}]"#, environments.join(","))))?;
    let addresses = document.environments.iter().flat_map(|environment| environment.routes.iter().map(|route| environment.route_address(route))).collect::<Result<Vec<_>, _>>()?;
    let hosts = addresses.iter().flatten().map(|address| address.fqdn.to_string()).collect_vec();
    let unlabelled = ["example.com", "www.example.com", "auth.example.com", "login.example.net"];
    assert_eq!(hosts, [unlabelled, ["next.example.com", "next-www.example.com", "next-auth.example.com", "next-login.example.net"]].concat());
    Ok(())
}

#[rstest]
#[case::no_route("", "zone:example.com")]
#[case::one_of_two_routes_is_public(r#"{"target":"identity"},{"target":"identity","visibility":"private"}"#, "zone:example.com")]
#[case::the_public_route_is_in_another_zone(r#"{"target":"identity","visibility":"private"},{"target":"identity","zone":{"externalZone":{"id":"zone:example.net"}}}"#, "zone:example.net")]
fn a_zone_is_served_unless_every_route_in_it_is_private(#[case] routes: &str, #[case] want: &str) -> Result<(), Failure> {
    let document = decode(&production(&format!(r#""zone":{{"externalZone":{{"id":"zone:example.com"}}}},{ENTRANCE},"routes":[{routes}]"#)))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (addressed, _) = environment.addressed_routes(&document.apps);
    let served = environment.served_zones(addressed.iter().map(|(_, route)| route)).into_iter().map(|zone| zone.id().to_string()).collect_vec();
    assert_eq!(served, [want]);
    Ok(())
}

#[rstest]
#[case::reached_over_ssh(r#""capacity":{"ssh":{"host":"a.internal"}}"#, "direct root:22 None")]
#[case::priced(r#""capacity":{"digitalocean.droplet":{"size":"s"}}"#, "priced")]
#[case::bought(r#""capacity":{"digitalocean.droplet":{"size":"s","region":"r","launch":{"image":"i"}}},"connection":{"user":"deploy"}"#, "created deploy:22 Some(false)")]
#[case::found(r#""existing":"1","capacity":{"digitalocean.droplet":{"size":"s"}},"connection":{"user":"deploy","port":2222,"private":true}"#, "found deploy:2222 Some(true)")]
#[case::bought_at_google(
    r#""capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m","launch":{"image":"i","subnetwork":"n"}}},"connection":{"user":"deploy"}"#,
    "created deploy:22 Some(true)"
)]
#[case::bought_at_google_with_a_public_address(
    r#""capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m","launch":{"image":"i","subnetwork":"n","externalIp":true}}},"connection":{"user":"deploy"}"#,
    "created deploy:22 Some(false)"
)]
#[case::made_in_incus(r#""capacity":{"incus.machine":{"endpoint":{"unix":"/run/incus"},"project":"p","launch":{"image":"i"}}}"#, "created root:22 Some(true)")]
#[case::found_in_incus(r#""existing":"1","capacity":{"incus.machine":{"endpoint":{"unix":"/run/incus"},"project":"p"}}"#, "found root:22 None")]
fn a_server_is_reached_as_its_offering_and_origin_say(#[case] stated: &str, #[case] want: &str) -> Result<(), Failure> {
    let document = decode(&production(&format!(r#""machines":[{{"id":"machine:web",{stated}}}]"#)))?;
    let machine = document.environments.iter().flat_map(|environment| &environment.machines).next().ok_or("the machine")?;
    let login = |ServerConnection { user, port, private }| format!("{user}:{port} {private:?}");
    let reached = match machine.reach() {
        Reach::Direct(_, held) => format!("direct {}", login(held)),
        Reach::Created(held) => format!("created {}", login(held)),
        Reach::Found(held) => format!("found {}", login(held)),
        Reach::Priced => "priced".to_owned(),
    };
    assert_eq!(reached, want);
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
#[case::incus_servers(Incus { endpoint: &socket("/run/a"), project: "p" }, Incus { endpoint: &socket("/run/b"), project: "p" }, [false, false])]
#[case::incus_projects(Incus { endpoint: &socket("/run/a"), project: "p" }, Incus { endpoint: &socket("/run/a"), project: "q" }, [false, false])]
fn a_disk_moves_within_its_zone_and_a_snapshot_within_its_region(#[case] from: ProviderLocation<'_>, #[case] to: ProviderLocation<'_>, #[case] want: [bool; 2]) -> Result<(), Failure> {
    let document = decode(&production(
        r#""machines":[{"id":"machine:web","capacity":{"digitalocean.droplet":{"size":"s"}}}],
        "disks":[{"id":"disk:data","on":"machine:web","size":"1GB"}],"snapshots":[{"id":"snapshot:copy","source":"disk:data"}]"#,
    ))?;
    let [from, to] = [from, to].map(|location| ProviderScope { credential: None, location });
    let moves = document.environments.iter().flat_map(Environment::assets).map(|asset| [asset.compatible_with(from, to), asset.compatible_with(to, from)]);
    assert_eq!(moves.collect_vec(), want.map(|allowed| [allowed; 2]), "a disk, then a snapshot, in both directions");
    Ok(())
}

#[rstest]
#[case::by_the_network(json!([]), &[22], &[80])]
#[case::by_its_own_groups(json!(["sg-1"]), &[], &[])]
fn a_network_opens_ports_for_the_machines_its_rules_reach(#[case] groups: Value, #[case] logins: &[u16], #[case] public: &[u16]) -> Result<(), Failure> {
    let web = json!({ "id": "machine:web", "capacity": { "aws.ec2": { "region": "us-east-1", "instanceType": "t3.small", "launch": { "ami": "ami-1", "securityGroups": groups } } },
        "connection": { "user": "ubuntu" } });
    let network = json!({ "id": "network:main", "provider": { "aws.vpc": { "region": "us-east-1" } }, "blocks": ["10.0.0.0/16"], "operators": ["203.0.113.7/32"],
        "subnets": [{ "cidr": "10.0.0.0/24", "location": "us-east-1a", "machines": ["machine:web"] }] });
    let document = decode(&production(&format!(r#""machines":[{web}],"networks":[{network}],"ingress":{{"machine":"machine:web"}}"#)))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let vpc = environment.networks.first().ok_or("the network")?;
    let opened = environment.public_ssh(vpc).map(|(_, port)| port.get()).collect_vec();
    assert_eq!((opened.as_slice(), environment.ingress_ports(vpc, environment.ingress.as_ref()).collect_vec().as_slice()), (logins, public));
    Ok(())
}

#[test]
fn a_message_is_published_from_the_database_it_names_or_the_only_one() -> Result<(), Failure> {
    let document = decode(&studio(
        r#""apps":[
        {"id":"app:one","source":{"node":{"path":"one"}},"resources":{"db":{"postgres":{}},"sent":{"queue":{"name":"jobs"}},"log":{"stream":{}}}},
        {"id":"app:two","source":{"node":{"path":"two"}},"resources":{"db":{"postgres":{}},"other":{"postgres":{}},
            "got":{"receive":{"queue":{"name":"jobs"},"database":"other"}},"log":{"stream":{}},"kept":{"stream":{"database":"other"}}}}]"#,
    ))?;
    let requests = document.apps.iter().flat_map(|app| app.resources.keys().map(move |key| (app, key)));
    let published = requests.filter_map(|(app, key)| Some(format!("{}.{key} <- {}", app.id.name(), app.publishing_database(key)?)));
    assert_eq!(published.collect_vec(), ["one.log <- db", "one.sent <- db", "two.got <- other", "two.kept <- other"]);
    Ok(())
}

#[test]
fn a_file_server_is_given_no_credential_of_what_it_requests() -> Result<(), Failure> {
    let document = decode(&studio(
        r#""apps":[{"id":"app:site","source":{"files":{"folder":"site"}},"resources":{"db":{"postgres":{}},"files":{"bucket":{}},"cache":{"cache":{}},"kv":{"kv":{}},
            "log":{"stream":{}},"jobs":{"queue":{}},"login":{"identity":{"callback":"/login"}},"api":{"identity":{}}}}]"#,
    ))?;
    let given = document.apps.iter().flat_map(App::connections).flat_map(|(_, connection)| connection.fields).map(|field| field.variable.to_string());
    let suspect = given.filter(|name| ["PASSWORD", "SECRET", "_URL"].iter().any(|word| name.contains(word))).collect_vec();
    let public = ["ZIRBANA_API_DISCOVERY_URL", "ZIRBANA_API_JWKS_URL", "ZIRBANA_LOGIN_DISCOVERY_URL", "ZIRBANA_LOGIN_JWKS_URL"];
    assert_eq!(suspect, public, "the addresses an identity provider publishes, and no other");
    Ok(())
}

#[test]
fn a_recorded_address_leads_to_the_declaration_that_took_its_place() -> Result<(), Failure> {
    let document = decode(&studio(
        r#""apps":[{"id":"app:shop","source":{"node":{"path":"shop"}},"aliases":["app:store"],
        "resources":{"db":{"postgres":{"aliases":["app:shop/database:main"]}},"views":{"cache":{"aliases":["app:store/cache:pages"]}}}}]"#,
    ))?;
    let recorded = json!({"app:store/database:main": {"reads": ["app:store/cache:pages", "app:store-2/database:main", "store"], "aliases": ["app:store"]}});
    let current = json!({"app:shop/database:db": {"reads": ["app:shop/cache:views", "app:store-2/database:main", "store"], "aliases": ["app:store"]}});
    assert_eq!(document.renames(None).rewritten(recorded), current);
    Ok(())
}

#[rstest]
#[case::on_this_computer(None, ["local.containers[0]", ""])]
#[case::in_an_environment(Some("production"), ["environments[0].containers[0]", "environments[0]"])]
fn a_fault_found_after_decoding_stands_at_its_declaration_or_at_its_scope(#[case] within: Option<&str>, #[case] want: [&str; 2]) -> Result<(), Failure> {
    let search = r#""containers":[{"id":"container:search","image":"busybox:1.37.0"}]"#;
    let document = decode(&studio(&format!(r#""local":{{{search}}},"environments":[{{"id":"environment:production",{search}}}]"#)))?;
    let (_, places) = Places::of(&json!(document));
    let scope = document.environments.iter().find(|environment| within == Some(environment.id.name().as_ref()));
    let refused = |subject: &str| subject.parse::<Address>().map(|address| Site::from(address).refuse("is refused"));
    let located = places.map()?.locate(&document, scope, nev![refused("container:search")?, refused("instance:main-app-shop-db")?]);
    assert_eq!(located.iter().filter_map(|found| places.found(found.position.as_ref())).map(ToString::to_string).collect_vec(), want);
    Ok(())
}
