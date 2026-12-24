use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeMap, nev};
use rstest::rstest;
use zirbana::app::process::{HttpPath, Probe, Ready, Restart, Start, Supervision, Trigger};
use zirbana::errors::InvalidValue;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Domain, Name};
use zirbana::project::{Document, DocumentError};
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, ResourceOptions, ZoneId};
use zirbana::route::{Hostname, Route, Target};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::{AddressedRoute, placed};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, NativeNames};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::{assert_refused, decode};

use super::app;
use crate::{Failure, process};

// --- [VALUES] --------------------------------------------------------------------------

const ZONE: &str = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}}"#;

const SEARCH: &str = r#","containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}]"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn backend(apps: &[String], environments: &[String]) -> Result<Document, DocumentError> {
    decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","hosted":[{{"cloudflare.objectStorage":{{}}}},{{"doppler.project":{{}}}}],"apps":[{}],"environments":[{}]}}"#,
        apps.join(","),
        environments.join(",")
    ))
}

fn environment(name: &str, fields: &str) -> String { format!(r#"{{"id":"environment:{name}"{fields}}}"#) }

fn machines(names: &[&str]) -> String {
    let rows = names.iter().map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"ssh":{{"host":"{name}.example.net"}}}}}}"#)).collect::<Vec<_>>();
    format!(r#","machines":[{}]"#, rows.join(","))
}

fn machine(name: &str) -> Result<Id<{ Kind::Machine }>, InvalidValue> { Id::try_from(Name::try_new(name)?) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[rstest]
#[case::one_ported_process_under_its_zone(ZONE, r#"{"web":{"port":3000},"work":{}}"#, "", &[(None, None, None, None)])]
#[case::one_ported_process_and_no_zone("", r#"{"web":{"port":3000},"work":{}}"#, "", &[])]
#[case::two_ported_processes(ZONE, r#"{"web":{"port":3000},"api":{"port":4000}}"#, "", &[])]
#[case::stated_at_its_address_under_a_path(ZONE, r#"{"web":{"port":3000}}"#, r#","routes":[{"target":"container:search","path":"/api"}]"#, &[(Some("search"), None, Some("/api"), None)])]
#[case::stated_under_a_subdomain(
    ZONE,
    r#"{"web":{"port":3000}}"#,
    r#","routes":[{"target":"container:search","subdomain":"search"}]"#,
    &[(None, None, None, None), (Some("search"), Some("search"), None, Some("search"))]
)]
#[case::stated_under_a_subdomain_and_a_label(
    ZONE,
    r#"{"web":{"port":3000}}"#,
    r#","label":"live","routes":[{"target":"container:search","subdomain":"search"}]"#,
    &[(None, None, None, Some("live")), (Some("search"), Some("search"), None, Some("live-search"))]
)]
fn environment_answers_its_stated_routes_and_one_derived_for_an_app_of_one_ported_process(
    #[case] zone: &str,
    #[case] processes: &str,
    #[case] stated: &str,
    #[case] want: &[(Option<&str>, Option<&str>, Option<&str>, Option<&str>)],
) -> Result<(), Failure> {
    let production = environment("production", &format!("{zone}{}{SEARCH}{stated}", machines(&["web"])));
    let document = backend(&[app("portfolio", &format!(r#","processes":{processes}"#))], &[production])?;
    let expected = |(container, subdomain, path, host): &(Option<&str>, Option<&str>, Option<&str>, Option<&str>)| -> Result<AddressedRoute, InvalidValue> {
        let target = match container {
            Some(name) => Target::Declared(format!("container:{name}").parse()?),
            None => Target::Declared("app:portfolio/process:web".parse()?),
        };
        let route = Route {
            target,
            subdomain: subdomain.map(Domain::try_new).transpose()?,
            path: path.map(str::parse::<HttpPath>).transpose()?,
            timeout: None,
            zone: None,
            visibility: zirbana::route::Visibility::Public,
            edge: None,
            options: ResourceOptions { .. },
        };
        let fqdn = Domain::try_new(host.map_or_else(|| "example.com".to_owned(), |host| format!("{host}.example.com")))?;
        Ok(AddressedRoute { address: Hostname { zone: ZoneId { domain: Domain::try_new("example.com")? }, subdomain: host.map(Domain::try_new).transpose()?, fqdn }, route })
    };
    let address = |routed: &AddressedRoute| (routed.address.subdomain.clone(), routed.route.path.clone());
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let mut routes = solved(&document, environment, observed(environment))?.routes;
    routes.sort_by_cached_key(address);
    let mut wanted = want.iter().map(expected).collect::<Result<Vec<_>, _>>()?;
    wanted.sort_by_cached_key(address);
    assert_eq!(routes, wanted, "zone: {zone}, processes: {processes}, routes: {stated}");
    Ok(())
}

#[rstest]
#[case::two_apps_derive_it_in_one_environment(r#","processes":{"web":{"port":4000}}"#, "", None, &["`app:resize/process:web` <- `app:portfolio/process:web`"], &[])]
#[case::its_environment_runs_one_of_the_two(r#","processes":{"web":{"port":4000}}"#, r#","apps":["app:portfolio"]"#, None, &[], &[("production", "example.com", None)])]
#[case::another_environment_derives_it("", "", Some(""), &["`app:portfolio/process:web` <- `app:portfolio/process:web`"], &[])]
#[case::one_environment_states_one_name_at_two_paths(
    "",
    r#","routes":[{"target":"container:search","subdomain":"search","path":"/a"},{"target":"container:search","subdomain":"search","path":"/b"}]"#,
    None,
    &[],
    &[("production", "example.com", None), ("production", "search.example.com", Some("/a")), ("production", "search.example.com", Some("/b"))]
)]
fn route_conflicts_follow_the_hostname_and_path_in_each_environment(
    #[case] resize: &str,
    #[case] production: &str,
    #[case] staging: Option<&str>,
    #[case] by: &[&str],
    #[case] addresses: &[(&str, &str, Option<&str>)],
) -> Result<(), Failure> {
    let apps = [app("portfolio", r#","processes":{"web":{"port":3000}}"#), app("resize", resize)];
    let stage = staging.map(|fields| environment("staging", &format!("{ZONE}{}{SEARCH}{fields}", machines(&["stage"]))));
    let environments = iter::chain([environment("production", &format!("{ZONE}{}{SEARCH}{production}", machines(&["web"])))], stage).collect::<Vec<_>>();
    let definition = backend(&apps, &environments)?;
    match by {
        [_, ..] => definition.environments.iter().for_each(|environment| assert_refused(placed(&definition, environment, &NativeNames::default()), by, &environment.id.to_string())),
        [] => {
            let placements = definition.environments.iter().map(|environment| solved(&definition, environment, observed(environment))).collect::<Result<Vec<_>, _>>()?;
            let mut routed = definition
                .environments
                .iter()
                .zip(&placements)
                .flat_map(|(environment, placement)| {
                    placement.routes.iter().map(move |route| (environment.id.name().as_ref(), route.address.fqdn.as_ref(), route.route.path.as_ref().map(ToString::to_string)))
                })
                .collect::<Vec<_>>();
            routed.sort_unstable();
            let expected = addresses.iter().map(|&(environment, fqdn, path)| (environment, fqdn, path.map(str::to_owned))).collect::<Vec<_>>();
            assert_eq!(routed, expected, "{environments:?}");
        }
    }
    Ok(())
}

// --- [RUNS]

#[rstest]
#[case::each("", r#", "replicas":"each""#, [4, 4, 4], [1, 1, 1])]
#[case::each_explicit_candidate(r#", "on":["machine:web","machine:box"]"#, r#", "replicas":"each""#, [4, 4, 4], [1, 0, 1])]
#[case::seven_using_all_observed_cpu_slots("", r#", "replicas":7"#, [3, 2, 2], [3, 2, 2])]
#[case::two_when_another_host_has_no_capacity("", r#", "replicas":2"#, [1, 1, 0], [1, 1, 0])]
fn a_process_uses_the_declared_replica_total_and_observed_capacity(#[case] on: &str, #[case] replicas: &str, #[case] capacity: [u32; 3], #[case] want: [usize; 3]) -> Result<(), Failure> {
    let row = format!(r#","place":[{{"workload":"app:portfolio/process:work"{on}{replicas}}}]"#);
    let document = backend(&[app("portfolio", r#","processes":{"work":{"cpus":1}}"#)], &[environment("production", &format!("{}{row}", machines(&["web", "edge", "box"])))])?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let mut evidence = observed(environment);
    evidence.machines.values_mut().zip(capacity).for_each(|(limit, cpus)| limit.cpus = Some(cpus));
    let placement = solved(&document, environment, evidence)?;
    let actual = placement.processes.iter().map(|run| (run.process.clone(), run.on.iter().map(|(host, count)| (host.name().to_string(), count.get())).collect::<BTreeMap<_, _>>())).collect::<Vec<_>>();
    let expected = ["box", "edge", "web"].into_iter().zip(want).filter(|(_, count)| *count > 0).map(|(host, count)| (host.to_owned(), count)).collect::<BTreeMap<_, _>>();
    assert_eq!(actual, [(process("portfolio", "work")?, expected)]);
    Ok(())
}

#[rstest]
#[case::continuous_with_what_one_copy_runs_and_needs(
    r#"{"node":{"path":"./apps/portfolio"}}"#,
    r#","processes":{"work":{"entry":["dist/work.js"],"port":8080,"memory":"512MiB","cpus":2,"gpus":1}}"#,
    || Ok(Run {
        process: process("portfolio", "work")?,
        entry: Some(nev!["dist/work.js".to_owned()]),
        port: Some(const { NonZero::new(8080).unwrap() }),
        published: Some(const { NonZero::new(8080).unwrap() }),
        memory: Some(Size(const { NonZero::new(536_870_912).unwrap() })),
        cpus: Some(const { NonZero::new(2).unwrap() }),
        gpus: Some(NonZero::<u16>::MIN),
        trigger: Trigger::Continuous,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Supervision { start: Start::Boot, restart: Restart::Always, .. },
    })
)]
#[case::once_a_release_starts_it_and_never_again(
    r#"{"node":{"path":"./apps/portfolio"}}"#,
    r#","processes":{"seed":{"run": "release"}}"#,
    || Ok(Run {
        process: process("portfolio", "seed")?,
        entry: None,
        port: None,
        published: None,
        memory: None,
        cpus: None,
        gpus: None,
        trigger: Trigger::Release,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Supervision { start: Start::Manual, restart: Restart::Never, .. },
    })
)]
#[case::file_server_has_an_internal_ready_port_without_publishing_it(
    r#"{"files":{"folder":"./public"}}"#,
    "",
    || Ok(Run {
        process: process("portfolio", "web")?,
        entry: None,
        port: NonZero::new(8787),
        published: None,
        memory: None,
        cpus: None,
        gpus: None,
        trigger: Trigger::Continuous,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Supervision { start: Start::Boot, restart: Restart::Always, ready: Some(Ready::Probe { probe: Probe::Tcp(const { NonZero::new(8787).unwrap() }), within: "60s".parse()? }), .. },
    })
)]
fn process_runs_as_its_writer_states_each_copy(#[case] source: &str, #[case] processes: &str, #[case] want: fn() -> Result<Run, InvalidValue>) -> Result<(), Failure> {
    let app = format!(r#"{{"id":"app:portfolio","source":{source}{processes}}}"#);
    let document = backend(&[app], &[environment("production", &machines(&["web"]))])?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let runs = solved(&document, environment, observed(environment))?.processes;
    assert_eq!(runs, vec![want()?], "processes: {processes}");
    Ok(())
}

// --- [PROXIES]

#[rstest]
#[case::only_public_routes("", "", &[])]
#[case::self_hosted_storage_on_a_different_machine(
    r#","resources":{"files":{"bucket":{}}}"#,
    r#",{"workload":"bucket","on":"machine:box"}"#,
    &["box"]
)]
fn storage_proxy_follows_the_bucket_home(#[case] resources: &str, #[case] placement: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let rows = format!(r#","place":[{{"workload":"app:portfolio/process:web","on":"machine:web"}},{{"workload":"container:search","on":"machine:box"}}{placement}]"#);
    let network = r#","networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}]"#;
    let production = environment("production", &format!("{ZONE}{}{SEARCH}{network}{rows}", machines(&["web", "box"])));
    let document = backend(&[app("portfolio", &format!(r#","processes":{{"web":{{"port":3000}}}}{resources}"#))], &[production])?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let mut evidence = observed(environment);
    let (web, box_host) = (machine("web")?, machine("box")?);
    evidence.addresses = BTreeMap::from([(web.name().clone(), BTreeSet::from([Ipv4Addr::new(10, 30, 1, 7).into()])), (box_host.name().clone(), BTreeSet::from([Ipv4Addr::new(10, 30, 1, 8).into()]))]);
    let plan = solved(&document, environment, evidence)?;
    let proxies = plan.resources.instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy).map(|instance| &instance.placed.hosting).collect::<Vec<_>>();
    let expected_proxies = want.iter().map(|host| Ok(Hosting::Machine { engine: ServiceEngine::Traefik, on: machine(host)? })).collect::<Result<Vec<_>, InvalidValue>>()?;
    assert_eq!(proxies, expected_proxies.iter().collect::<Vec<_>>());
    let addresses = plan.routes.iter().map(|route| (route.address.fqdn.as_ref(), route.route.path.as_ref(), &route.route.target)).collect::<Vec<_>>();
    assert_eq!(addresses, [("example.com", None, &Target::Declared("app:portfolio/process:web".parse()?))]);
    let storage_address = plan.path(&web, &box_host).and_then(|path| path.observed);
    let expected = want.first().map(|_| Ipv4Addr::new(10, 30, 1, 8).into());
    assert_eq!(storage_address, expected);
    Ok(())
}
