use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEBTreeMap, NEBTreeSet, nev};
use rstest::rstest;
use zirbana_document::application::Once;
use zirbana_document::catalog::Member;
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Route, Target};
use zirbana_document::error::{DocumentError, Refusal, Row, Subject};
use zirbana_document::identity::{Id, Kind, ProcessReference, ZoneId};
use zirbana_document::measure::Size;
use zirbana_document::names::{Domain, Name};
use zirbana_document::process::{HttpPath, Keep, Restart, Start};
use zirbana_plan::instances::Hosting;
use zirbana_plan::placement::{Routed, placed};
use zirbana_plan::processes::Run;

use super::{Failure, app, observed, solved};
use crate::document::{decode, thing};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ZONE: &str = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}}"#;

const SEARCH: &str = r#","containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}]"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn backend(apps: &[String], environments: &[String]) -> Result<Document, DocumentError> {
    decode(&format!(r#"{{"schema":"<version>","backend":"studio","forms":["cloudflare.r2","doppler.project"],"apps":[{}],"environments":[{}]}}"#, apps.join(","), environments.join(",")))
}

fn environment(name: &str, fields: &str) -> String { format!(r#"{{"id":"environment:{name}"{fields}}}"#) }

fn machines(names: &[&str]) -> String {
    let rows = names.iter().map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"ssh":{{"host":"{name}.example.net"}}}}}}"#)).collect::<Vec<_>>();
    format!(r#","machines":[{}]"#, rows.join(","))
}

fn reference(app: &str, process: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: Id::try_from(Name::try_new(app)?)?, process: Name::try_new(process)? }) }

fn machine(name: &str) -> Result<Id<{ Kind::Machine }>, Refusal> { Id::try_from(Name::try_new(name)?) }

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
    let expected = |(container, subdomain, path, host): &(Option<&str>, Option<&str>, Option<&str>, Option<&str>)| -> Result<Routed, Refusal> {
        let target = match container {
            Some(name) => Target::Container(Id::try_from(Name::try_new(*name)?)?),
            None => Target::Process(reference("portfolio", "web")?),
        };
        let route = Route {
            target,
            subdomain: subdomain.map(Domain::try_new).transpose()?,
            path: path.map(str::parse::<HttpPath>).transpose()?,
            timeout: None,
            zone: None,
            visibility: zirbana_document::environment::Visibility::Public,
            edge: None,
        };
        Ok(Routed { zone: ZoneId { domain: Domain::try_new("example.com")? }, subdomain: host.map(Domain::try_new).transpose()?, route })
    };
    let address = |routed: &Routed| (routed.subdomain.clone(), routed.route.path.clone());
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let mut routes = solved(&document, environment, observed(environment))?.routes;
    routes.sort_by_cached_key(address);
    let mut wanted = want.iter().map(expected).collect::<Result<Vec<_>, _>>()?;
    wanted.sort_by_cached_key(address);
    assert_eq!(routes, wanted, "zone: {zone}, processes: {processes}, routes: {stated}");
    Ok(())
}

#[rstest]
#[case::two_apps_derive_it_in_one_environment(r#","processes":{"web":{"port":4000}}"#, "", None, &["portfolio", "resize"])]
#[case::its_environment_runs_one_of_the_two(r#","processes":{"web":{"port":4000}}"#, r#","apps":["app:portfolio"]"#, None, &[])]
#[case::another_environment_states_it_under_a_path("", "", Some(r#","routes":[{"target":"container:search","path":"/api"}]"#), &["production", "staging"])]
#[case::another_environment_derives_it("", "", Some(""), &["production", "staging"])]
#[case::another_environment_derives_it_under_its_label("", "", Some(r#","label":"staging""#), &[])]
#[case::one_environment_states_one_name_at_two_paths(
    "",
    r#","routes":[{"target":"container:search","subdomain":"search","path":"/a"},{"target":"container:search","subdomain":"search","path":"/b"}]"#,
    None,
    &[]
)]
fn address_held_twice_with_a_derived_route_is_refused_by_each_environment_holding_it(
    #[case] resize: &str,
    #[case] production: &str,
    #[case] staging: Option<&str>,
    #[case] by: &[&str],
) -> Result<(), Failure> {
    let apps = [app("portfolio", r#","processes":{"web":{"port":3000}}"#), app("resize", resize)];
    let stage = staging.map(|fields| environment("staging", &format!("{ZONE}{}{SEARCH}{fields}", machines(&["stage"]))));
    let environments = iter::chain([environment("production", &format!("{ZONE}{}{SEARCH}{production}", machines(&["web"])))], stage).collect::<Vec<_>>();
    let apex = Subject::from(Row::Route { zone: ZoneId { domain: Domain::try_new("example.com")? }, subdomain: None, path: None });
    let same_environment = !resize.is_empty() && production.is_empty();
    let holding = by
        .iter()
        .map(|name| match same_environment {
            true => reference(name, "web").map(Subject::Process),
            false => thing(Kind::Environment, name),
        })
        .collect::<Result<_, _>>()?;
    let want = NEBTreeSet::try_from_set(holding).map(|by| Refusal::Duplicate { subject: apex, by });
    let definition = backend(&apps, &environments)?;
    for environment in &definition.environments {
        match &want {
            Some(refusal) => {
                let faults = placed(&definition, environment).expect_err("duplicate zone destination");
                assert_eq!(Vec::from(faults), [refusal.clone()], "{environment:?}");
            }
            None => {
                let placement = solved(&definition, environment, observed(environment))?;
                let want = if production.contains("/a") { 3 } else { 1 };
                assert_eq!(placement.routes.len(), want, "{environment:?}");
            }
        }
    }
    Ok(())
}

// --- [RUNS]

#[rstest]
#[case::each_when_replicas_are_omitted("", "", [1, 1, 1])]
#[case::each_explicit_candidate(r#", "on":["machine:web","machine:box"]"#, "", [1, 0, 1])]
#[case::seven_using_all_observed_cpu_slots("", r#", "replicas":7"#, [3, 2, 2])]
#[case::two_when_another_host_has_no_capacity("", r#", "replicas":2"#, [1, 1, 0])]
fn a_process_uses_the_declared_replica_total_and_observed_capacity(#[case] on: &str, #[case] replicas: &str, #[case] want: [usize; 3]) -> Result<(), Failure> {
    let row = format!(r#","place":[{{"thing":{{"app":"app:portfolio","process":"work"}}{on}{replicas}}}]"#);
    let document = backend(&[app("portfolio", r#","processes":{"work":{"cpus":1}}"#)], &[environment("production", &format!("{}{row}", machines(&["web", "edge", "box"])))])?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let mut evidence = observed(environment);
    let capacity = match replicas {
        r#", "replicas":7"# => [3, 2, 2],
        r#", "replicas":2"# => [1, 1, 0],
        _ => [4, 4, 4],
    };
    evidence.machines.values_mut().zip(capacity).for_each(|(limit, cpus)| limit.cpus = Some(cpus));
    let placement = solved(&document, environment, evidence)?;
    let [run] = placement.processes.as_slice() else { panic!("expected one solved process: {placement:?}") };
    let want = ["box", "edge", "web"].into_iter().zip(want).filter(|(_, count)| *count > 0).map(|(host, count)| (host.to_owned(), count)).collect::<BTreeMap<_, _>>();
    assert_eq!(run.process, reference("portfolio", "work")?);
    assert_eq!(run.on.iter().map(|(host, count)| (host.name().to_string(), count.get())).collect::<BTreeMap<_, _>>(), want);
    Ok(())
}

#[rstest]
#[case::continuous_with_what_one_copy_runs_and_needs(
    r#","processes":{"work":{"entry":["dist/work.js"],"port":8080,"memory":"512MiB","cpus":2,"gpus":1}}"#,
    || Ok(Run {
        process: reference("portfolio", "work")?,
        entry: Some(nev!["dist/work.js".to_owned()]),
        port: Some(const { NonZero::new(8080).unwrap() }),
        memory: Some(Size(const { NonZero::new(536_870_912).unwrap() })),
        cpus: Some(const { NonZero::new(2).unwrap() }),
        gpus: Some(NonZero::<u16>::MIN),
        once: Once::Continuous,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Keep { start: Start::Boot, restart: Restart::Always, .. },
    })
)]
#[case::once_a_release_starts_it_and_never_again(
    r#","processes":{"seed":{"once":true}}"#,
    || Ok(Run {
        process: reference("portfolio", "seed")?,
        entry: None,
        port: None,
        memory: None,
        cpus: None,
        gpus: None,
        once: Once::Release,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Keep { start: Start::Manual, restart: Restart::Never, .. },
    })
)]
#[case::implied_web_of_an_app_stating_none(
    "",
    || Ok(Run {
        process: reference("portfolio", "web")?,
        entry: None,
        port: None,
        memory: None,
        cpus: None,
        gpus: None,
        once: Once::Continuous,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Keep { start: Start::Boot, restart: Restart::Always, .. },
    })
)]
fn process_runs_as_its_writer_states_each_copy(#[case] processes: &str, #[case] want: fn() -> Result<Run, Refusal>) -> Result<(), Failure> {
    let document = backend(&[app("portfolio", processes)], &[environment("production", &machines(&["web"]))])?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let runs = solved(&document, environment, observed(environment))?.processes;
    assert_eq!(runs, vec![want()?], "processes: {processes}");
    Ok(())
}

// --- [PROXIES] -------------------------------------------------------------------------

#[rstest]
#[case::only_public_routes("", "", &[])]
#[case::self_hosted_storage(
    r#","needs":{"files":{"bucket":{}}}"#,
    r#",{"thing":"bucket","on":"machine:web"}"#,
    &["web"]
)]
fn storage_proxy_follows_the_bucket_home(#[case] needs: &str, #[case] placement: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let rows = format!(r#","place":[{{"thing":{{"app":"app:portfolio","process":"web"}},"on":"machine:web"}},{{"thing":"container:search","on":"machine:box"}}{placement}]"#);
    let production = environment("production", &format!("{ZONE}{}{SEARCH}{rows}", machines(&["web", "box"])));
    let document = backend(&[app("portfolio", &format!(r#","processes":{{"web":{{"port":3000}}}}{needs}"#))], &[production])?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let placement = solved(&document, environment, observed(environment))?;
    let proxies = placement
        .resources
        .instances
        .iter()
        .filter(|instance| instance.category == Category::ReverseProxy)
        .map(|instance| {
            let Hosting::Machine { member: Member::Traefik, on } = &instance.placed.form else { panic!("storage proxy must be Traefik on the selected host: {instance:?}") };
            on.name().as_ref()
        })
        .collect::<Vec<_>>();
    assert_eq!(proxies, want);
    assert_eq!(placement.routes.len(), 1);
    assert_eq!(placement.routes[0].route.target, Target::Process(reference("portfolio", "web")?));
    Ok(())
}
