use core::error::Error;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::cluster::Cluster;
use zirbana::decoding;
use zirbana::errors::Site;
use zirbana::machine::{Reach, ServerConnection};
use zirbana::provider::ProviderLocation::{Aws, Azure, Digitalocean, Google, Incus};
use zirbana::provider::{ProviderLocation, ProviderScope};
use zirbana::reference::{Collision, Renames, Rewrite};
use zirbana::route::{Issuance, Unprovable};
use zirbana::values::View;
use zirbana::{App, Document, DocumentError, Environment, provider::incus::Endpoint, reference::Address};
use zirbana_project_tests::{decode, places::Places};

// --- [FIXTURES] ------------------------------------------------------------------------

const SEARCH: &str = r#"{"id":"container:search","image":"busybox:1.37.0","port":7700}"#;

const CUSTOMER: &str = r#","zone":{"externalZone":{"id":"zone:customer.example"}}"#;

const WEB: &str = r#""machine:web""#;

const SPARE: &str = r#""machine:spare""#;

const CLUSTER: &str = r#"{"id":"cluster:main","distribution":{"kubernetes":{}}}"#;

const GATEWAY: &str = r#"{"cluster":"cluster:main","name":"public","listener":"https"}"#;

const PRIVATE: &str = r#","visibility":"private""#;

fn backend(fields: &str) -> Result<Document, DocumentError> { decode(&format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#)) }

fn production(fields: &str) -> Result<Document, DocumentError> { backend(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

fn ingress(host: &str) -> String {
    format!(r#""machines":[{{"id":"machine:{host}","capacity":{{"ssh":{{"host":"{host}.internal"}}}}}}],"ingress":{{"entrances":{{"machine":"machine:{host}","addresses":["203.0.113.7"]}}}}"#)
}

fn connection(user: &str, port: u16, private: Option<bool>) -> Result<ServerConnection, Box<dyn Error>> { Ok(ServerConnection { user: user.parse()?, port: port.try_into()?, private }) }

fn renamed<T: Rewrite>(renames: &Renames, recorded: T) -> Result<(T, BTreeMap<Address, Address>), Collision> { renames.apply(|renaming| recorded.rewritten(renaming)) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEFAULTS]

#[test]
fn a_renamed_pool_keeps_its_members_when_its_definition_is_compiled_again() -> Result<(), Box<dyn Error>> {
    let launch = r#"{"digitalocean.droplet":{"size":"s-2vcpu-4gb","region":"fra1","launch":{"image":"ubuntu-26-04-x64"}}}"#;
    let once = production(&format!(r#""machinePools":[{{"id":"machine-pool:burst","capacity":{launch},"max":2,"site":"vienna","connection":{{"user":"deploy"}},"aliases":["machine-pool:spare"]}}]"#))?;
    let members = |document: &Document| {
        let machines = document.environments.iter().flat_map(|environment| &environment.machines);
        machines.map(|machine| [machine.id.to_string(), machine.options.aliases.iter().join(", "), machine.site.iter().join(", ")]).collect_vec()
    };
    assert_eq!(members(&once), [1, 2].map(|number| [format!("machine:burst-{number}"), format!("machine:spare-{number}"), "vienna".to_owned()]));
    assert_eq!(members(&once.clone().compile()?.into_document()), members(&once));
    Ok(())
}

#[test]
fn k3s_with_a_version_and_a_server_alone_gets_separate_ranges_for_pods_and_services() -> Result<(), Box<dyn Error>> {
    let cluster = r#"{"id":"cluster:main","distribution":{"k3s":{"version":"v1.37.4+k3s1","servers":["machine:web"]}}}"#;
    let document = production(&format!(r#""machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"web.internal"}}}}}}],"clusters":[{cluster}]"#))?;
    let ranges = document.environments.iter().flat_map(|environment| &environment.clusters).filter_map(Cluster::k3s).map(|k3s| [k3s.pods, k3s.services].map(|range| range.to_string()));
    assert_eq!(ranges.collect_vec(), [["10.42.0.0/16", "10.43.0.0/16"]]);
    Ok(())
}

// --- [OBSERVATION]

#[rstest]
#[case::without_a_reader(r#""overrides":[{"app":"app:shop","rollout":{"steps":[0.5]}}]"#, false)]
#[case::of_limits(r#""overrides":[{"app":"app:shop","rollout":{"bake":{"time":"10m","limits":{"errors":0.01}}}}]"#, true)]
#[case::of_a_range_by_use(r#""place":[{"workload":"app:shop","replicas":{"autoscale":{"min":1,"max":4,"targets":[{"cpu":0.7}]}}}]"#, true)]
#[case::of_a_range_by_waiting_work(r#""place":[{"workload":"app:shop","replicas":{"autoscale":{"min":1,"max":4,"targets":[{"queueAge":"30s"}]}}}]"#, false)]
#[case::of_an_objective_over_requests(r#""objectives":[{"name":"checkout","of":{"requests":{"to":"app:shop/process:web"}},"target":0.99,"window":"30d"}]"#, true)]
#[case::of_an_objective_over_a_probe(r#""objectives":[{"name":"shop","of":{"probe":{"endpoint":"https://shop.example.com","every":"1m"}},"target":0.99,"window":"30d"}]"#, false)]
fn an_environment_collects_once_something_reads_what_it_collects(#[case] fields: &str, #[case] is_observed: bool) -> Result<(), Box<dyn Error>> {
    let shop = r#"{"id":"app:shop","source":{"node":{"path":"shop"}},"resources":{"mail":{"receive":{"queue":{"name":"mail"}}}},"processes":{"web":{"port":3000,"cpus":1}}}"#;
    let routed = format!(r#"{},"zone":{{"externalZone":{{"id":"zone:example.com"}}}},"routes":[{{"target":"app:shop/process:web"}}]"#, ingress("web"));
    let document = backend(&format!(r#""apps":[{shop}],"environments":[{{"id":"environment:production",{routed},{fields}}}]"#))?;
    assert_eq!(document.environments.iter().map(Environment::is_observed).collect_vec(), [is_observed]);
    Ok(())
}

// --- [ROUTES]

#[test]
fn route_hostnames_combine_environment_labels_and_subdomains() -> Result<(), Box<dyn Error>> {
    let stated = r#""zone":{"externalZone":{"id":"zone:example.com"}},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700}],
        "routes":[{"target":"container:search"},{"target":"container:search","subdomain":"www"},{"target":"identity"},
            {"target":"identity","subdomain":"login","zone":{"externalZone":{"id":"zone:example.net"}}},
            {"target":"container:search","subdomain":"*"},{"target":"container:search","subdomain":"*.eu"}]"#;
    let environments = [("production", ""), ("staging", r#""label":"next","#)].map(|(name, label)| format!(r#"{{"id":"environment:{name}",{label}{},{stated}}}"#, ingress(name)));
    let document = backend(&format!(r#""environments":[{}]"#, environments.join(",")))?;
    let hostnames = document.environments.iter().flat_map(|environment| environment.routes.iter().filter_map(move |route| environment.hostname(route).transpose()));
    let hosts = hostnames.map_ok(|hostname| hostname.to_string()).collect::<Result<Vec<_>, _>>()?;
    let production = ["example.com", "www.example.com", "auth.example.com", "login.example.net", "*.example.com", "*.eu.example.com"];
    let staging = ["next.example.com", "next-www.example.com", "next-auth.example.com", "next-login.example.net", "*.next.example.com", "*.next-eu.example.com"];
    assert_eq!(hosts, [production, staging].concat());
    Ok(())
}

#[rstest]
#[case::no_route("externalZone", "", &["zone:example.com"])]
#[case::one_of_two_routes_is_public("externalZone", r#"{"target":"identity"},{"target":"identity","visibility":"private"}"#, &["zone:example.com"])]
#[case::a_private_hostname_in_a_zone_of_somebody_else("externalZone", r#"{"target":"container:search","visibility":"private"}"#, &[])]
#[case::a_private_hostname_has_its_records_at_the_provider(
    "cloudflare.zone",
    r#"{"target":"container:search","visibility":"private"},{"target":"container:search","zone":{"externalZone":{"id":"zone:example.net"}}}"#,
    &["zone:example.com", "zone:example.net"]
)]
fn served_zones_hold_a_public_hostname_or_the_records_of_a_private_one(#[case] provider: &str, #[case] routes: &str, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let document = production(&format!(
        r#""zone":{{"{provider}":{{"id":"zone:example.com"}}}},"machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"web.internal"}}}}}}],"containers":[{SEARCH}],"routes":[{routes}],
            "ingress":{{"entrances":"machine:web"}}"#
    ))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (addressed, _) = environment.addressed_routes(&document.apps);
    let served = environment.served_zones(addressed.iter().map(|(_, route)| route)).into_iter().map(|zone| zone.id().to_string()).sorted().collect_vec();
    assert_eq!(served, want);
    Ok(())
}

#[rstest]
#[case::a_name(&[WEB], Some(""), &[""], &[("example.com", "http")])]
#[case::a_name_beside_a_wildcard(&[WEB], Some(""), &["", r#","subdomain":"*""#], &[("*.example.com", "zone:example.com"), ("example.com", "zone:example.com")])]
#[case::a_name_beside_the_wildcard_of_a_tunnel(&[WEB], Some(""), &["", r#","subdomain":"*","edge":{"cloudflare.tunnel":{}}"#], &[("example.com", "http")])]
#[case::a_domain_of_a_customer_beside_a_wildcard(&[WEB], Some(""), &[r#","subdomain":"*""#, CUSTOMER], &[("*.example.com", "zone:example.com"), ("customer.example", "http")])]
#[case::several_entrances(&[WEB, SPARE], Some(""), &[""], &[("example.com", "zone:example.com")])]
#[case::a_gateway_beside_a_machine(&[WEB, GATEWAY], Some(""), &[""], &[("example.com", "zone:example.com")])]
#[case::stated(&[WEB], Some(r#","challenge":"dns""#), &[""], &[("example.com", "zone:example.com")])]
#[case::a_tunnel(&[WEB], Some(""), &[r#","subdomain":"*","edge":{"cloudflare.tunnel":{}}"#], &[])]
#[case::a_domain_of_a_customer(&[WEB, SPARE], Some(""), &[CUSTOMER], &[("customer.example", "zone:example.com")])]
#[case::a_stated_zone(
    &[WEB],
    Some(r#","challenge":{"cloudflare.zone":{"id":"zone:example.net"}}"#),
    &["", CUSTOMER],
    &[("customer.example", "zone:example.net"), ("example.com", "zone:example.com")]
)]
#[case::private_in_a_zone_of_the_team(&[WEB], Some(""), &[PRIVATE], &[("example.com", "zone:example.com")])]
#[case::private_in_any_other_zone(&[WEB], Some(""), &[r#","visibility":"private","zone":{"externalZone":{"id":"zone:customer.example"}}"#], &[("customer.example", "private")])]
#[case::private_without_records(&[WEB], Some(r#","challenge":"http""#), &[PRIVATE], &[("example.com", "private")])]
#[case::public_and_private_at_one_hostname(&[WEB], Some(""), &["", PRIVATE], &[("example.com", "http")])]
#[case::without_an_account(&[WEB], None, &["", PRIVATE, r#","subdomain":"open""#], &[("example.com", "private")])]
fn each_hostname_gets_its_certificate_in_one_way(#[case] entrances: &[&str], #[case] challenge: Option<&str>, #[case] routes: &[&str], #[case] want: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let machines = ["web", "spare"].map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"ssh":{{"host":"{name}.internal"}}}}}}"#)).join(",");
    let entrances = entrances.join(",");
    let certificates = challenge.map_or_default(|challenge| format!(r#","certificates":{{"email":"ops@example.com"{challenge}}}"#));
    let routes = routes.iter().map(|fields| format!(r#"{{"target":"container:search"{fields}}}"#)).join(",");
    let document = production(&format!(
        r#""zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},"machines":[{machines}],"clusters":[{CLUSTER}],"ingress":{{"entrances":[{entrances}]{certificates}}},"containers":[{SEARCH}],
            "routes":[{routes}]"#
    ))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (addressed, _) = environment.addressed_routes(&document.apps);
    let issued = environment.certificates(addressed.iter().map(|(_, route)| route)).into_iter().map(|(hostname, issuance)| {
        let way = match issuance? {
            Issuance::Http(_) => "http".to_owned(),
            Issuance::Dns(_, zone) => zone.id().to_string(),
            Issuance::Private => "private".to_owned(),
        };
        Ok((hostname.to_string(), way))
    });
    let issued = issued.collect::<Result<Vec<_>, Unprovable>>()?;
    assert_eq!(issued.iter().map(|(hostname, way)| (hostname.as_str(), way.as_str())).collect_vec(), want);
    Ok(())
}

// --- [PLACEMENT]

#[rstest]
#[case::process_under_the_rule_of_its_app("app:shop/process:web", Some("cluster:main"))]
#[case::process_with_a_rule_of_its_own("app:shop/process:work", Some("machine:web"))]
#[case::volume_of_one_process("volume:pages", Some("cluster:main"))]
#[case::volume_of_processes_that_run_apart("volume:shared", None)]
#[case::process_without_a_rule("app:docs/process:web", None)]
fn workloads_run_where_their_own_rule_their_app_or_their_programs_say(#[case] workload: &str, #[case] wanted: Option<&str>) -> Result<(), Box<dyn Error>> {
    let shop =
        r#"{"id":"app:shop","source":{"node":{"path":"./shop"}},"processes":{"web":{"mounts":{"/pages":"volume:pages","/shared":"volume:shared"}},"work":{"mounts":{"/shared":"volume:shared"}}}}"#;
    let docs = r#"{"id":"app:docs","source":{"node":{"path":"./docs"}}}"#;
    let machine = r#"{"id":"machine:web","capacity":{"ssh":{"host":"web.internal"}}}"#;
    let rules = r#"[{"workload":"app:shop","on":"cluster:main"},{"workload":"app:shop/process:work","on":"machine:web"}]"#;
    let volumes = r#"[{"id":"volume:pages","size":"1 GiB"},{"id":"volume:shared"}]"#;
    let production = format!(r#"{{"id":"environment:production","machines":[{machine}],"clusters":[{CLUSTER}],"volumes":{volumes},"place":{rules}}}"#);
    let document = backend(&format!(r#""apps":[{shop},{docs}],"environments":[{production}]"#))?;
    let view = View { document: &document, environment: document.environments.first() };
    let targets = view.targets(&workload.parse::<Address>()?.into()).map(|targets| targets.addresses().join(", "));
    assert_eq!(targets.as_deref(), wanted, "targets of {workload}");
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
    let document = production(&format!(r#""machines":[{web}],"networks":[{network}],"ingress":{{"entrances":"machine:web"}}"#))?;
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
    assert_eq!(renamed(&renames, recorded)?.0, current);
    let parsed = |addresses: [&str; 4]| addresses.into_iter().map(str::parse::<Address>).collect::<Result<Vec<_>, _>>();
    let addresses = parsed(["app:store/database:main", "app:store/cache:pages", "app:store-2/database:main", "operation/app:store/database:main"])?;
    let (addresses, moves) = renamed(&renames, addresses)?;
    assert_eq!(addresses, parsed(["app:shop/database:db", "app:shop/cache:views", "app:store-2/database:main", "operation/app:shop/database:db"])?);
    let moved = [("app:store", "app:shop"), ("app:store/database:main", "app:shop/database:db"), ("app:store/cache:pages", "app:shop/cache:views")];
    assert_eq!(moves.into_iter().map(|(former, current)| (former.to_string(), current.to_string())).collect_vec(), moved.map(|(former, current)| (former.to_owned(), current.to_owned())));
    Ok(())
}

#[rstest]
#[case::a_renamed_app_with_its_resources("app:shop/database:db", false)]
#[case::a_resource_renamed_within_its_app("app:notes/kv:drafts", false)]
#[case::a_resource_without_an_alias("app:notes/kv:pages", false)]
#[case::a_resource_of_an_app_that_goes_on("app:notes/kv:sessions", true)]
#[case::a_resource_of_an_app_that_was_renamed("app:shop/kv:carts", true)]
#[case::a_shared_bucket_one_app_takes("bucket:media", true)]
fn a_resource_changes_its_owner_when_another_app_takes_it(#[case] former: &str, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    let app = |name: &str, aliases: &[&str], resources: Value| json!({ "id": format!("app:{name}"), "source": { "node": { "path": name } }, "aliases": aliases, "resources": resources });
    let kept = json!({ "pages": { "kv": {} }, "texts": { "kv": { "aliases": ["app:notes/kv:drafts"] } } });
    let taken = json!({
        "sessions": { "kv": { "aliases": ["app:notes/kv:sessions"] } }, "carts": { "kv": { "aliases": ["app:shop/kv:carts"] } }, "media": { "bucket": { "aliases": ["bucket:media"] } },
    });
    let apps = json!([app("orders", &["app:shop"], json!({ "db": { "postgres": {} } })), app("notes", &[], kept), app("cart", &[], taken)]);
    let renames = backend(&format!(r#""apps":{apps}"#))?.renames(None);
    assert_eq!(renames.changes_owner(&former.parse()?), want);
    Ok(())
}

#[test]
fn a_copy_on_a_renamed_cluster_follows_it() -> Result<(), Box<dyn Error>> {
    let document = production(r#""clusters":[{"id":"cluster:apps","aliases":["cluster:main"],"distribution":{"kubernetes":{}}}]"#)?;
    let copy = |cluster: &str| format!("app:shop/process:web/cluster:{cluster}/replica:2").parse::<Address>();
    assert_eq!(document.renames(document.environments.first()).current(&copy("main")?), copy("apps")?);
    Ok(())
}

#[test]
fn renames_refuse_two_records_that_lead_to_one_address() -> Result<(), Box<dyn Error>> {
    let document = backend(r#""apps":[{"id":"app:shop","source":{"node":{"path":"shop"}},"aliases":["app:store"]}]"#)?;
    let recorded = BTreeMap::from([("app:store".parse::<Address>()?, 0_u32), ("app:shop".parse()?, 1)]);
    assert_eq!(renamed(&document.renames(None), recorded), Err(Collision { key: "app:shop".to_owned() }));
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
