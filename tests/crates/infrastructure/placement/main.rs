#![feature(closure_lifetime_binder, default_field_values)]

mod assignments;
mod connections;
mod databases;
mod local_services;
mod names;
mod routes;
mod scheduling;
mod selection;
mod supervision;
mod variables;

use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana::app::App;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::project::Document;
use zirbana::provider::aws;
use zirbana::reference::ProcessReference;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::placement::{Candidates, Placement, placed};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::{Hosting, Instance, NativeNames};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::{assert_refused, checked, decode};

// --- [VALUES] --------------------------------------------------------------------------

const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Value(#[from] InvalidValue),
    #[error(transparent)]
    Document(#[from] zirbana::project::DocumentError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("app connections refused: {0:?}")]
    Bindings(NEVec<PlanError>),
    #[error("the fixture requires an environment")]
    Environment,
    #[error("the fixture requires an app")]
    App,
    #[error("the fixture requires {0}")]
    Missing(&'static str),
    #[error(transparent)]
    Uuid(#[from] uuid::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[String], fields: &str) -> String {
    format!(r#"{{"schema":"<version>","backend":"studio","hosted":[{{"cloudflare.objectStorage":{{}}}}],"apps":[{}],"environments":[{{"id":"environment:production"{fields}}}]}}"#, apps.join(","))
}

fn app(name: &str, fields: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"path":"./apps/{name}"}}}}{fields}}}"#) }

fn process(app: &str, name: &str) -> Result<ProcessReference, InvalidValue> { Ok(ProcessReference { app: format!("app:{app}").parse()?, process: name.parse()? }) }

fn planned(text: &str) -> Result<Result<Vec<Placement<Candidates, Candidates>>, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| document.environments.iter().map(|environment| placed(&document, environment, &NativeNames::default())).collect()))
}

fn needed<'resources>(document: &Document, resources: &'resources Resources, app: &App) -> Vec<&'resources Instance> {
    let dependencies = resources.dependencies(document);
    let needed = dependencies.needed(&app.id);
    resources.instances.iter().filter(|instance| needed.contains(&instance.address())).collect()
}

fn realized(text: &str) -> Result<Placement, Failure> {
    let document = decode(text)?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    Ok(solved(&document, environment, observed(environment))?)
}

#[rstest]
#[case::derived_where_none_is_stated("", &[(None, &["app:portfolio/database:db"][..]), (None, &["app:resize/database:db"][..])])]
#[case::stated_with_no_serves_in_place_of_the_derived(r#","instances":[{"service":"postgres","id":"instance:main"}]"#, &[(Some("main"), &["app:portfolio/database:db", "app:resize/database:db"][..])])]
#[case::second_beside_the_derived(r#","instances":[{"service":"postgres","id":"instance:own","serves":["app:resize"]}]"#, &[(None, &["app:portfolio/database:db"][..]), (Some("own"), &["app:resize/database:db"][..])])]
#[case::second_beside_a_stated_first(
    r#","instances":[{"service":"postgres","id":"instance:own","serves":["app:resize"]},{"service":"postgres","id":"instance:main"}]"#,
    &[(Some("main"), &["app:portfolio/database:db"][..]), (Some("own"), &["app:resize/database:db"][..])]
)]
#[case::serving_an_app_of_another_members_share(
    r#","instances":[{"service":"cache","id":"instance:sessions","serves":["app:portfolio"]}]"#,
    &[(None, &["app:portfolio/database:db"][..]), (None, &["app:resize/database:db"][..]), (Some("sessions"), &[][..])]
)]
fn requests_only_share_a_server_when_the_environment_declares_one(#[case] stated: &str, #[case] want: &[(Option<&str>, &[&str])]) -> Result<(), Failure> {
    let resources = r#","resources":{"db":{"postgres":{}}}"#;
    let text = document(&[app("portfolio", resources), app("resize", resources)], &format!("{ONE}{stated}"));
    let definition = decode(&text)?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let placement = solved(&definition, environment, observed(environment))?;
    let instances = &placement.resources.instances;
    let bindings = Bindings::new(instances);
    let got = instances
        .iter()
        .map(|instance| {
            let owners = instance.shares.iter().map(|share| share.owner.to_string()).sorted_unstable().collect::<Vec<_>>();
            (instance.declared.as_ref().map(|id| id.name().as_ref()), owners)
        })
        .sorted_unstable()
        .collect::<Vec<_>>();
    let expected_instances = want.iter().map(|&(id, owners)| (id, owners.iter().map(|&owner| owner.to_owned()).collect::<Vec<_>>())).sorted_unstable().collect::<Vec<_>>();
    assert_eq!(got, expected_instances, "instances: {stated}");

    let bound = definition
        .apps
        .iter()
        .flat_map(|app| {
            bindings.resolve(app).map(move |(key, _, binding)| {
                binding.map(|target| {
                    let owner = app.address(key).map_or_default(|address| address.to_string());
                    match target {
                        Binding::Service(service) => Ok((owner, service.share.owner.to_string(), service.instance.declared.as_ref().map(|id| id.name().as_ref()))),
                        Binding::Process(target_process) => Err((owner, target_process)),
                    }
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let expected_consumers = want.iter().flat_map(|&(id, owners)| owners.iter().map(move |&owner| Ok((owner.to_owned(), owner.to_owned(), id)))).counts();
    assert_eq!(bound.into_iter().counts(), expected_consumers, "database consumers: {stated}");
    Ok(())
}

#[rstest]
#[case::second_stating_no_serves(
    r#"{"service":"postgres","id":"instance:main"},{"service":"postgres","id":"instance:spare"}"#,
    &["`environment:production` instances[1].serves"]
)]
#[case::serving_a_named_queue(
    r#"{"service":"postgres","id":"instance:jobs","serves":["queue:uploads"]}"#,
    &["`environment:production` instances[0].serves"]
)]
#[case::two_serving_one_app(
    r#"{"service":"postgres","id":"instance:one","serves":["app:portfolio"]},{"service":"postgres","id":"instance:two","serves":["app:portfolio"]}"#,
    &["`app:portfolio/database:db` <- `environment:production` instances[0].serves <- `environment:production` instances[1].serves"]
)]
fn instance_whose_serves_places_no_share_alone_is_refused(#[case] stated: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let resources = r#","resources":{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"name":"uploads"}}}}"#;
    assert_refused(planned(&document(&[app("portfolio", resources)], &format!(r#"{ONE},"instances":[{stated}]"#)))?, want, stated);
    Ok(())
}

#[rstest]
#[case::held_at_the_catalogs_on_a_machine(19, "", || Ok(Hosting::Machine { engine: ServiceEngine::Postgres, on: "machine:web".parse()? }))]
#[case::hosted_version_and_location_of_a_database(
    16,
    r#","hosted":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}"#,
    || Ok(Hosting::Provider(HostedService::AwsRds(aws::Rds { region: "eu-west-1".to_owned(), class: "db.t4g.medium".to_owned(), credential: None })))
)]
fn instance_major_reaches_the_form_that_serves_it(#[case] major: u16, #[case] hosted: &str, #[case] want: fn() -> Result<Hosting, InvalidValue>) -> Result<(), Failure> {
    let text = document(&[app("portfolio", r#","resources":{"db":{"postgres":{}}}"#)], &format!(r#"{ONE},"instances":[{{"service":"postgres","id":"instance:ledger","major":{major}{hosted}}}]"#));
    let placement = realized(&text)?;
    let actual = placement
        .resources
        .instances
        .iter()
        .map(|ledger| (ledger.name().as_ref(), ledger.category, &ledger.placed.hosting, ledger.placed.major, ledger.shares.iter().map(|share| share.owner.to_string()).collect::<Vec<_>>()))
        .collect::<Vec<_>>();
    assert_eq!(actual, [("ledger", ServiceKind::RelationalDatabase, &want()?, NonZero::new(major), vec!["app:portfolio/database:db".to_owned()])]);
    Ok(())
}

#[rstest]
#[case::raised_past_the_catalogs("postgres", 20, "", &["`instance:main` major"])]
#[case::beside_a_member_with_no_machine_form("bucket", 4, r#","selfHosted":["rustfs"]"#, &["`instance:main` major", "`instance:main`"])]
fn instance_major_the_catalog_lacks_for_its_member_is_refused(#[case] part: &str, #[case] major: u16, #[case] members: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let place = r#","place":[{"workload":"instance:main","on":"machine:web"}]"#;
    let text = document(&[], &format!(r#"{ONE}{members},"instances":[{{"service":"{part}","id":"instance:main","major":{major}}}]{place}"#));
    assert_refused(planned(&text)?, want, &format!("major {major} of {part}{members}"));
    Ok(())
}

#[rstest]
#[case::its_category_requested(r#","resources":{"files":{"bucket":{}}}"#, "", &["`environment:production` selfHosted[0]"])]
#[case::its_category_unrequested("", "", &["`environment:production` selfHosted[0]"])]
#[case::a_place_row_holding_its_instance_on_a_machine_of_no_form(r#","resources":{"files":{"bucket":{}}}"#, r#","place":[{"workload":"bucket","on":"machine:web"}]"#, &["`app:portfolio/bucket:files`"])]
fn member_a_provider_form_serves_in_place_of_is_refused_by_its_environment(#[case] resources: &str, #[case] place: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let text = document(&[app("portfolio", resources)], &format!(r#"{ONE},"selfHosted":["rustfs"]{place}"#));
    assert_refused(planned(&text)?, want, &format!("{resources}{place}"));
    Ok(())
}
