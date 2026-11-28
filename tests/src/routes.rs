use core::iter;
use core::num::{NonZero, TryFromIntError};

use nonempty_collections::{NEBTreeMap, NEBTreeSet, NEVec, nev};
use rstest::rstest;
use zirbana_catalog::Member;
use zirbana_document::{Document, DocumentError, Route, Target};
use zirbana_resolver::{Hosting, Instance, Keep, Placed, Placement, Routed, Run, placed};
use zirbana_types::{Category, Domain, HttpPath, Id, Kind, Name, ProcessReference, Refusal, Restart, Row, Size, Start, Subject, ZoneId};

use crate::document::{decode, thing};

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome = Result<(), Failure>;

// --- [CONSTANTS] -----------------------------------------------------------------------

const ZONE: &str = r#","zone":{"cloudflare.zone":{"id":"zone:example.com"}}"#;

const SEARCH: &str = r#","containers":[{"id":"container:search","image":"busybox:1.37.0","port":8080}]"#;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Count(#[from] TryFromIntError),
    #[error("a case meant to place is refused, first {}", .0.first())]
    Resolved(NEVec<Refusal>),
    #[error("a case runs a process on no machine")]
    Unplaced,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn backend(apps: &[String], environments: &[String]) -> Result<Document, DocumentError> {
    decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","network":"tailscale.tailnet","forms":["cloudflare.r2","doppler.project"],"apps":[{}],"environments":[{}]}}"#,
        apps.join(","),
        environments.join(",")
    ))
}

fn app(name: &str, processes: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}}{processes}}}"#) }

fn environment(name: &str, fields: &str) -> String { format!(r#"{{"id":"environment:{name}"{fields}}}"#) }

fn machines(names: &[&str]) -> String {
    let rows = names.iter().map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"ssh":{{"host":"{name}.example.net"}}}}}}"#)).collect::<Vec<_>>();
    format!(r#","machines":[{}]"#, rows.join(","))
}

fn placements(document: &Document) -> Result<Vec<Placement>, NEVec<Refusal>> {
    let outcomes = document.environments.iter().map(|environment| placed(document, environment)).collect::<Vec<_>>();
    let refused = outcomes.iter().filter_map(|outcome| outcome.as_ref().err()).flatten().cloned().collect();
    NEVec::try_from_vec(refused).map_or_else(|| outcomes.into_iter().collect(), Err)
}

fn reference(app: &str, process: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: Id { name: Name::try_new(app)? }, process: Name::try_new(process)? }) }

fn machine(name: &str) -> Result<Id<{ Kind::Machine }>, Refusal> { Ok(Id { name: Name::try_new(name)? }) }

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
) -> Outcome {
    let production = environment("production", &format!("{zone}{}{SEARCH}{stated}", machines(&["web"])));
    let document = backend(&[app("portfolio", &format!(r#","processes":{processes}"#))], &[production])?;
    let expected = |(container, subdomain, path, host): &(Option<&str>, Option<&str>, Option<&str>, Option<&str>)| -> Result<Routed, Refusal> {
        let target = match container {
            Some(name) => Target::Container(Id { name: Name::try_new(*name)? }),
            None => Target::Process(reference("portfolio", "web")?),
        };
        let route = Route { target, subdomain: subdomain.map(Domain::try_new).transpose()?, path: path.map(HttpPath::try_new).transpose()?, timeout: None, zone: None };
        Ok(Routed { zone: ZoneId { domain: Domain::try_new("example.com")? }, subdomain: host.map(Domain::try_new).transpose()?, route })
    };
    let address = |routed: &Routed| (routed.subdomain.clone(), routed.route.path.clone());
    let mut routes = placements(&document).map_err(Failure::Resolved)?.into_iter().flat_map(|placement| placement.routes).collect::<Vec<_>>();
    routes.sort_by_cached_key(address);
    let mut wanted = want.iter().map(expected).collect::<Result<Vec<_>, _>>()?;
    wanted.sort_by_cached_key(address);
    assert_eq!(routes, wanted, "zone: {zone}, processes: {processes}, routes: {stated}");
    Ok(())
}

#[rstest]
#[case::two_apps_derive_it_in_one_environment(r#","processes":{"web":{"port":4000}}"#, "", None, &["production"])]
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
fn address_held_twice_with_a_derived_route_is_refused_by_each_environment_holding_it(#[case] resize: &str, #[case] production: &str, #[case] staging: Option<&str>, #[case] by: &[&str]) -> Outcome {
    let apps = [app("portfolio", r#","processes":{"web":{"port":3000}}"#), app("resize", resize)];
    let stage = staging.map(|fields| environment("staging", &format!("{ZONE}{}{SEARCH}{fields}", machines(&["stage"]))));
    let environments = iter::chain([environment("production", &format!("{ZONE}{}{SEARCH}{production}", machines(&["web"])))], stage).collect::<Vec<_>>();
    let apex = Subject::from(Row::Route { zone: ZoneId { domain: Domain::try_new("example.com")? }, subdomain: None, path: None });
    let holding = by.iter().map(|name| thing(Kind::Environment, name)).collect::<Result<_, _>>()?;
    let want = NEBTreeSet::try_from_set(holding).map_or_else(Vec::new, |holders| by.iter().map(|_| Refusal::Duplicate { subject: apex.clone(), by: holders.clone() }).collect());
    let refused = placements(&backend(&apps, &environments)?).map_or_else(Vec::from, |_| Vec::new());
    assert_eq!(refused, want, "resize: {resize}, production: {production}, staging: {staging:?}");
    Ok(())
}

// --- [RUNS]

#[rstest]
#[case::row_of_neither_on_every_machine("", &[], &[("box", 1), ("edge", 1), ("web", 1)])]
#[case::on_alone_once_on_each_machine_it_names("", &["web", "box"], &[("box", 1), ("web", 1)])]
#[case::more_copies_than_machines_the_rest_to_the_first_by_name(r#","replicas":7"#, &["edge", "web", "box"], &[("box", 3), ("edge", 2), ("web", 2)])]
#[case::fewer_copies_than_machines_on_the_first_by_name(r#","replicas":2"#, &[], &[("box", 1), ("edge", 1)])]
fn copies_spread_as_a_total_over_the_machines_a_place_row_counts(#[case] replicas: &str, #[case] on: &[&str], #[case] want: &[(&str, usize)]) -> Outcome {
    let named = on.iter().map(|name| format!(r#""machine:{name}""#)).collect::<Vec<_>>();
    let on_field = if named.is_empty() { String::new() } else { format!(r#","on":[{}]"#, named.join(",")) };
    let row = format!(r#","place":[{{"thing":{{"app":"app:portfolio","process":"work"}}{on_field}{replicas}}}]"#);
    let document = backend(&[app("portfolio", r#","processes":{"work":{}}"#)], &[environment("production", &format!("{}{row}", machines(&["web", "edge", "box"])))])?;
    let spread = placements(&document).map_err(Failure::Resolved)?.into_iter().flat_map(|placement| placement.processes).map(|run| run.on).collect::<Vec<_>>();
    let counts = want.iter().map(|(name, count)| Ok((machine(name)?, NonZero::try_from(*count)?))).collect::<Result<_, Failure>>()?;
    assert_eq!(spread, vec![NEBTreeMap::try_from_map(counts).ok_or(Failure::Unplaced)?], "replicas {replicas} over {on:?}");
    Ok(())
}

#[rstest]
#[case::continuous_with_what_one_copy_runs_and_needs(
    r#","processes":{"work":{"entry":["dist/work.js"],"memory":"512MiB","cpus":2,"gpus":1}}"#,
    || Ok(Run {
        process: reference("portfolio", "work")?,
        entry: Some(nev!["dist/work.js".to_owned()]),
        memory: Some(Size(const { NonZero::new(536_870_912).unwrap() })),
        cpus: NonZero::new(2),
        gpus: NonZero::new(1),
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Keep { start: Start::Boot, restart: Restart::Always, .. },
    })
)]
#[case::once_a_release_starts_it_and_never_again(
    r#","processes":{"seed":{"once":true}}"#,
    || Ok(Run {
        process: reference("portfolio", "seed")?,
        entry: None,
        memory: None,
        cpus: None,
        gpus: None,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Keep { start: Start::Manual, restart: Restart::Never, .. },
    })
)]
#[case::implied_web_of_an_app_stating_none(
    "",
    || Ok(Run {
        process: reference("portfolio", "web")?,
        entry: None,
        memory: None,
        cpus: None,
        gpus: None,
        on: NEBTreeMap::new(machine("web")?, NonZero::<usize>::MIN),
        keep: Keep { start: Start::Boot, restart: Restart::Always, .. },
    })
)]
fn process_runs_as_its_writer_states_each_copy(#[case] processes: &str, #[case] want: fn() -> Result<Run, Refusal>) -> Outcome {
    let document = backend(&[app("portfolio", processes)], &[environment("production", &machines(&["web"]))])?;
    let runs = placements(&document).map_err(Failure::Resolved)?.into_iter().flat_map(|placement| placement.processes).collect::<Vec<_>>();
    assert_eq!(runs, vec![want()?], "processes: {processes}");
    Ok(())
}

// --- [PROXIES]

#[rstest]
#[case::environment_routing_nothing("", r#"{"web":{"port":3000}}"#, "", &[])]
#[case::derived_route_to_a_process_on_one_machine(ZONE, r#"{"web":{"port":3000}}"#, "", &["box", "web"])]
#[case::stated_route_to_a_container_on_another(ZONE, r#"{"web":{}}"#, r#","routes":[{"target":"container:search","subdomain":"search"}]"#, &["box", "web"])]
fn reverse_proxy_runs_on_every_machine_of_an_environment_that_routes(#[case] zone: &str, #[case] processes: &str, #[case] stated: &str, #[case] want: &[&str]) -> Outcome {
    let rows = r#","place":[{"thing":{"app":"app:portfolio","process":"web"},"on":"machine:web"},{"thing":"container:search","on":"machine:box"}]"#;
    let production = environment("production", &format!("{zone}{}{SEARCH}{rows}{stated}", machines(&["web", "box"])));
    let document = backend(&[app("portfolio", &format!(r#","processes":{processes}"#))], &[production])?;
    let instances = placements(&document).map_err(Failure::Resolved)?.into_iter().flat_map(|placement| placement.resources.instances);
    let proxies = instances.filter(|instance| instance.category == Category::ReverseProxy).collect::<Vec<_>>();
    let proxy = |name: &&str| -> Result<Instance<Placed>, Refusal> {
        let form = Hosting::Machine { member: Member::Traefik, on: machine(name)?, keep: Keep { start: Start::Boot, restart: Restart::Always, .. } };
        Ok(Instance { category: Category::ReverseProxy, shares: Vec::new(), placed: Placed { id: None, form, .. } })
    };
    let wanted = want.iter().map(proxy).collect::<Result<Vec<_>, _>>()?;
    let matched = proxies.len() == wanted.len() && wanted.iter().all(|held| proxies.contains(held));
    assert!(matched, "zone: {zone}, routes: {stated}\n  got:  {proxies:?}\n  want: {wanted:?}");
    Ok(())
}
