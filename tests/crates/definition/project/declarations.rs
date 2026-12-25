use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana::App;
use zirbana::errors::Site;
use zirbana::machine::{Reach, ServerConnection};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana::resource::connection::Encoding;
use zirbana_project_tests::decode;
use zirbana_project_tests::places::Places;

type Failure = Box<dyn core::error::Error>;

// --- [VALUES] --------------------------------------------------------------------------

const ENTRANCE: &str = r#""machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}],"ingress":{"machine":"machine:web"},"containers":[{"id":"container:search","image":"busybox:1.37.0","port":7700}]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn studio(fields: &str) -> Result<Document, Failure> { Ok(decode(&format!(r#"{{"schema":"<version>","backend":"studio",{fields}}}"#))?) }

fn production(fields: &str) -> Result<Document, Failure> { studio(&format!(r#""environments":[{{"id":"environment:production",{fields}}}]"#)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::apex("", r#""target":"container:search""#, "example.com")]
#[case::subdomain("", r#""target":"container:search","subdomain":"www""#, "www.example.com")]
#[case::identity("", r#""target":"identity""#, "auth.example.com")]
#[case::own_zone("", r#""target":"identity","subdomain":"login","zone":{"externalZone":{"id":"zone:example.net"}}"#, "login.example.net")]
#[case::labelled_apex(r#""label":"staging","#, r#""target":"container:search""#, "staging.example.com")]
#[case::labelled_subdomain(r#""label":"staging","#, r#""target":"container:search","subdomain":"www""#, "staging-www.example.com")]
#[case::labelled_identity(r#""label":"staging","#, r#""target":"identity""#, "staging-auth.example.com")]
fn a_route_answers_at_its_subdomain_under_the_label_of_its_environment(#[case] label: &str, #[case] stated: &str, #[case] want: &str) -> Result<(), Failure> {
    let document = production(&format!(r#"{label}"zone":{{"cloudflare.zone":{{"id":"zone:example.com"}}}},{ENTRANCE},"routes":[{{{stated}}}]"#))?;
    let addresses = document.environments.iter().flat_map(|environment| environment.routes.iter().map(|route| environment.route_address(route))).collect::<Result<Option<Vec<_>>, _>>()?;
    assert_eq!(addresses.map(|found| found.iter().map(|address| address.fqdn.to_string()).collect_vec()), Some(vec![want.to_owned()]));
    Ok(())
}

#[rstest]
#[case::no_route("", "", true)]
#[case::public_and_private("", r#"{"target":"container:search"},{"target":"container:search","visibility":"private"}"#, true)]
#[case::private("", r#"{"target":"container:search","visibility":"private"}"#, false)]
#[case::private_in_an_adopted_zone(r#","adopt":"z1""#, r#"{"target":"container:search","visibility":"private"}"#, true)]
#[case::public_in_another_zone("", r#"{"target":"container:search","visibility":"private"},{"target":"container:search","zone":{"externalZone":{"id":"zone:example.net"}}}"#, false)]
fn a_zone_is_served_when_the_engine_adopts_it_or_a_route_in_it_is_public(#[case] origin: &str, #[case] routes: &str, #[case] want: bool) -> Result<(), Failure> {
    let document = production(&format!(r#""zone":{{"cloudflare.zone":{{"id":"zone:example.com"{origin}}}}},{ENTRANCE},"routes":[{routes}]"#))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let (routes, _) = environment.addressed_routes(&document.apps);
    let served = environment.served_zones(routes.iter().map(|(_, held)| held));
    assert_eq!(served.iter().any(|held| held.id().to_string() == "zone:example.com"), want);
    Ok(())
}

#[rstest]
#[case::reached_over_ssh(r#""capacity":{"ssh":{"host":"a.internal"}}"#, "direct root:22 None")]
#[case::priced(r#""capacity":{"digitalocean.droplet":{"size":"s"}}"#, "priced")]
#[case::bought(r#""capacity":{"digitalocean.droplet":{"size":"s","region":"r","launch":{"image":"i"}}}"#, "created root:22 Some(false)")]
#[case::found(r#""existing":"1","capacity":{"digitalocean.droplet":{"size":"s"}},"connection":{"user":"deploy","port":2222,"private":true}"#, "found deploy:2222 Some(true)")]
#[case::bought_without_a_public_address(
    r#""capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m","launch":{"image":"i","subnetwork":"n"}}},"connection":{"user":"deploy"}"#,
    "created deploy:22 Some(true)"
)]
#[case::bought_with_a_public_address(
    r#""capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m","launch":{"image":"i","subnetwork":"n","externalIp":true}}},"connection":{"user":"deploy"}"#,
    "created deploy:22 Some(false)"
)]
#[case::found_at_whatever_address_it_has(r#""existing":"1","capacity":{"google.compute":{"project":"p","zone":"z","machineType":"m"}}"#, "found root:22 None")]
fn a_server_is_reached_as_its_offering_and_origin_say(#[case] stated: &str, #[case] want: &str) -> Result<(), Failure> {
    let document = production(&format!(r#""machines":[{{"id":"machine:web",{stated}}}]"#))?;
    let machine = document.environments.iter().flat_map(|environment| &environment.machines).next().ok_or("the machine")?;
    let written = |way: &str, ServerConnection { user, port, private }: ServerConnection| format!("{way} {user}:{port} {private:?}");
    let reached = match machine.reach() {
        Reach::Direct(_, login) => written("direct", login),
        Reach::Created(login) => written("created", login),
        Reach::Found(login) => written("found", login),
        Reach::Priced => "priced".to_owned(),
    };
    assert_eq!(reached, want);
    Ok(())
}

#[rstest]
#[case::aws_region(
    r#"{"aws.ec2":{"region":"us-east-1","zone":"us-east-1a","instanceType":"t"}}"#,
    r#"{"aws.ec2":{"region":"us-east-1","zone":"us-east-1b","instanceType":"t"}}"#,
    [false, true]
)]
#[case::aws_zone_by_name_and_by_id(
    r#"{"aws.ec2":{"region":"us-east-1","zone":"us-east-1a","instanceType":"t"}}"#,
    r#"{"aws.ec2":{"region":"us-east-1","zone":"use1-az4","instanceType":"t"}}"#,
    [true, true]
)]
#[case::aws_unstated_zone(
    r#"{"aws.ec2":{"region":"us-east-1","instanceType":"t"}}"#,
    r#"{"aws.ec2":{"region":"us-east-1","zone":"us-east-1b","instanceType":"t"}}"#,
    [true, true]
)]
#[case::aws_regions(
    r#"{"aws.ec2":{"region":"us-east-1","instanceType":"t"}}"#,
    r#"{"aws.ec2":{"region":"us-west-2","instanceType":"t"}}"#,
    [false, false]
)]
#[case::azure_zones(
    r#"{"azure.virtualMachine":{"subscription":"ABC","region":"WestUS2","zone":"1","size":"s"}}"#,
    r#"{"azure.virtualMachine":{"subscription":"abc","region":"westus2","zone":"2","size":"s"}}"#,
    [false, true]
)]
#[case::azure_spelling(
    r#"{"azure.virtualMachine":{"subscription":"ABC","region":"WestUS2","zone":"1","size":"s"}}"#,
    r#"{"azure.virtualMachine":{"subscription":"abc","region":"westus2","zone":"1","size":"s"}}"#,
    [true, true]
)]
#[case::azure_subscriptions(
    r#"{"azure.virtualMachine":{"subscription":"a","region":"westus2","size":"s"}}"#,
    r#"{"azure.virtualMachine":{"subscription":"b","region":"westus2","size":"s"}}"#,
    [false, false]
)]
#[case::google_zones(
    r#"{"google.compute":{"project":"p","zone":"a","machineType":"m"}}"#,
    r#"{"google.compute":{"project":"p","zone":"b","machineType":"m"}}"#,
    [false, true]
)]
#[case::google_projects(
    r#"{"google.compute":{"project":"p","zone":"a","machineType":"m"}}"#,
    r#"{"google.compute":{"project":"q","zone":"a","machineType":"m"}}"#,
    [false, false]
)]
#[case::digitalocean_regions(
    r#"{"digitalocean.droplet":{"size":"s","region":"a"}}"#,
    r#"{"digitalocean.droplet":{"size":"s","region":"b"}}"#,
    [false, false]
)]
#[case::digitalocean_unstated_region(
    r#"{"digitalocean.droplet":{"size":"s","region":"a"}}"#,
    r#"{"digitalocean.droplet":{"size":"s"}}"#,
    [true, true]
)]
#[case::incus_projects(
    r#"{"incus.machine":{"endpoint":{"unix":"/run/incus"},"project":"p"}}"#,
    r#"{"incus.machine":{"endpoint":{"unix":"/run/incus"},"project":"q"}}"#,
    [false, false]
)]
#[case::providers(
    r#"{"digitalocean.droplet":{"size":"s"}}"#,
    r#"{"aws.ec2":{"region":"us-east-1","instanceType":"t"}}"#,
    [false, false]
)]
fn a_disk_moves_within_its_zone_and_a_snapshot_within_its_region(#[case] from: &str, #[case] to: &str, #[case] want: [bool; 2]) -> Result<(), Failure> {
    let assets = r#""disks":[{"id":"disk:data","on":"machine:from","size":"1GB"}],"snapshots":[{"id":"snapshot:copy","source":"disk:data"}]"#;
    let document = production(&format!(r#""machines":[{{"id":"machine:from","capacity":{from}}},{{"id":"machine:to","capacity":{to}}}],{assets}"#))?;
    let environment = document.environments.first().ok_or("the environment")?;
    let [source, target] = environment.machines.as_array().ok_or("two machines")?.each_ref().map(|machine| machine.capacity.provider_scope());
    let (source, target) = source.zip(target).ok_or("two provider scopes")?;
    let compatible = |held, wanted| environment.assets().map(|asset| asset.compatible_with(held, wanted)).collect_vec();
    assert_eq!([compatible(source, target), compatible(target, source)], [want.to_vec(), want.to_vec()], "a disk, then a snapshot, in both directions");
    Ok(())
}

#[test]
fn a_message_is_published_from_the_database_it_names_or_the_only_one() -> Result<(), Failure> {
    let document = studio(
        r#""apps":[
        {"id":"app:one","source":{"node":{"path":"one"}},"resources":{"db":{"postgres":{}},"sent":{"queue":{"name":"jobs"}},"log":{"stream":{}}}},
        {"id":"app:two","source":{"node":{"path":"two"}},"resources":{"db":{"postgres":{}},"other":{"postgres":{}},
            "got":{"receive":{"queue":{"name":"jobs"},"database":"other"}},"sent":{"queue":{"name":"jobs","database":"db"}},"log":{"stream":{}},"kept":{"stream":{"database":"other"}}}},
        {"id":"app:none","source":{"files":{"folder":"none"}},"resources":{"sent":{"queue":{"name":"jobs"}},"log":{"stream":{}}}}]"#,
    )?;
    let databases = document.apps.iter().flat_map(|app| app.resources.keys().map(|key| Ok((format!("{}.{key}", app.id.name()), app.publishing_database(key)?.map(Key::as_ref)))));
    let named = databases.collect::<Result<BTreeMap<_, _>, zirbana::errors::Refusal>>()?.into_iter().filter_map(|(key, database)| Some(format!("{key} <- {}", database?))).collect_vec();
    assert_eq!(named, ["one.log <- db", "one.sent <- db", "two.got <- other", "two.kept <- other", "two.sent <- db"]);
    Ok(())
}

#[test]
fn a_file_server_reads_no_credential_of_what_it_requests() -> Result<(), Failure> {
    let resources =
        r#"{"db":{"postgres":{}},"files":{"bucket":{}},"cache":{"cache":{}},"kv":{"kv":{}},"log":{"stream":{}},"jobs":{"queue":{}},"login":{"identity":{"callback":"/login"}},"api":{"identity":{}}}"#;
    let document = studio(&format!(
        r#""apps":[{{"id":"app:server","source":{{"node":{{"path":"a"}}}},"resources":{resources}}},{{"id":"app:site","source":{{"files":{{"folder":"b"}}}},"resources":{resources}}}]"#
    ))?;
    let variables = |app: &str, confidential: bool| {
        let app = document.apps.iter().filter(move |held| held.id.name().as_ref() == app);
        app.flat_map(App::connections)
            .flat_map(|(_, connection)| connection.fields)
            .filter(move |field| (field.encoding == Encoding::Secret) == confidential)
            .map(|field| field.variable.to_string())
            .sorted_unstable()
    };
    let credential = |name: &String| ["PASSWORD", "SECRET", "_URL"].iter().any(|word| name.contains(word));
    assert_eq!(variables("server", true).filter(|name| !credential(name)).collect_vec(), Vec::<String>::new());
    let addresses = ["ZIRBANA_API_DISCOVERY_URL", "ZIRBANA_API_JWKS_URL", "ZIRBANA_LOGIN_DISCOVERY_URL", "ZIRBANA_LOGIN_JWKS_URL"];
    assert_eq!(variables("server", false).filter(credential).collect_vec(), addresses, "public addresses of an identity provider");
    assert_eq!(variables("site", true).collect_vec(), Vec::<String>::new());
    assert_eq!(variables("site", false).collect_vec(), variables("server", false).filter(|name| name != "ZIRBANA_LOGIN_SCOPES").collect_vec(), "a public client names no scopes");
    Ok(())
}

#[rstest]
#[case::kept("app:shop/database:db", "app:shop/database:db")]
#[case::renamed_request("app:shop/database:main", "app:shop/database:db")]
#[case::renamed_app("app:store/setting:theme", "app:shop/setting:theme")]
#[case::renamed_app_and_request("app:store/database:main", "app:shop/database:db")]
#[case::request_named_by_its_whole_former_address("app:store/cache:pages", "app:shop/cache:views")]
#[case::request_renamed_after_its_app("app:shop/cache:pages", "app:shop/cache:views")]
#[case::another_app_of_the_same_prefix("app:store-2/database:main", "app:store-2/database:main")]
fn a_recorded_address_leads_to_the_declaration_that_took_its_place(#[case] recorded: &str, #[case] want: &str) -> Result<(), Failure> {
    let document = studio(
        r#""apps":[{"id":"app:shop","source":{"node":{"path":"a"}},"aliases":["app:store","app:kiosk"],
        "resources":{"db":{"postgres":{"aliases":["app:shop/database:main"]}},"views":{"cache":{"aliases":["app:store/cache:pages"]}}}}]"#,
    )?;
    let renames = document.renames(None);
    let current = renames.current(&recorded.parse()?);
    assert_eq!((current.to_string(), renames.current(&current)), (want.to_owned(), current));
    Ok(())
}

#[test]
fn each_renamed_part_of_a_recorded_address_is_a_move() -> Result<(), Failure> {
    let app = r#"{"id":"app:shop","source":{"node":{"path":"a"}},"aliases":["app:store"],"resources":{"db":{"postgres":{"aliases":["app:shop/database:main"]}}}}"#;
    let renames = studio(&format!(r#""apps":[{app}]"#))?.renames(None);
    let moves = |recorded: &str| Ok::<_, Failure>(renames.moves(&recorded.parse()?).map(|(former, current)| format!("{former} -> {current}")).collect_vec());
    assert_eq!(moves("app:store/database:main")?, ["app:store/database:main -> app:shop/database:db", "app:store -> app:shop"]);
    assert_eq!(moves("app:shop/database:db")?, Vec::<String>::new());
    Ok(())
}

#[rstest]
#[case::local(None, "container:search", "local.containers[0]")]
#[case::its_own_declaration(Some("production"), "container:search", "environments[0].containers[0]")]
#[case::what_the_engine_derived(Some("production"), "instance:main-app-shop-db", "environments[0]")]
#[case::derived_on_this_computer(None, "instance:main-app-shop-db", "")]
#[case::the_process_an_app_implies(Some("production"), "app:site/process:web", "apps[0]")]
fn a_fault_found_after_decoding_stands_where_its_scope_declares_it(#[case] environment: Option<&str>, #[case] subject: &str, #[case] want: &str) -> Result<(), Failure> {
    let search = r#""containers":[{"id":"container:search","image":"busybox:1.37.0"}]"#;
    let document = studio(&format!(r#""apps":[{{"id":"app:site","source":{{"files":{{"folder":"a"}}}}}}],"local":{{{search}}},"environments":[{{"id":"environment:production",{search}}}]"#))?;
    let (_, places) = Places::of(&serde_json::json!(document));
    let scope = environment.map(Name::try_new).transpose()?.and_then(|name| document.environment(&name));
    let located = places.map()?.locate(&document, scope, NEVec::new(Site::from(subject.parse::<Address>()?).refuse("is refused")));
    assert_eq!(located.iter().map(|found| places.found(found.position.as_ref()).map(ToString::to_string)).collect_vec(), [Some(want.to_owned())]);
    Ok(())
}
