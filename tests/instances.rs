mod homes;
mod placement;
mod resolver;
mod routes;
mod secrets;
mod spellings;
mod variables;

use core::iter;
use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::{NEVec, nebts};
use rstest::rstest;
use zirbana_document::catalog::Member;
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Move};
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::identity::{Id, Kind, Owner, ProcessReference};
use zirbana_document::names::Name;
use zirbana_document::provider::{Form, aws};
use zirbana_plan::connection::{Binding, Bindings};
use zirbana_plan::PlanError;
use zirbana_plan::placement::{Candidates, Placement, placed};
use zirbana_plan::scheduling::{Evidence, Limits};
use zirbana_plan::services::Hosting;

use crate::document::{assert_refusals, checked, decode, thing};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Document(#[from] zirbana_document::definition::DocumentError),
    #[error("placement refused: {0:?}")]
    Declaration(NEVec<Refusal>),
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

// --- [CONSTANTS] -----------------------------------------------------------------------

const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[String], fields: &str) -> String {
    format!(r#"{{"schema":"<version>","backend":"studio","forms":["cloudflare.r2"],"apps":[{}],"environments":[{{"id":"environment:production"{fields}}}]}}"#, apps.join(","))
}

fn app(name: &str, fields: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}}{fields}}}"#) }

fn process(app: &str, name: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: format!("app:{app}").parse()?, process: name.parse()? }) }

fn planned(text: &str) -> Result<Result<Vec<Placement<Candidates, Candidates>>, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| document.environments.iter().map(|environment| placed(&document, environment)).collect()))
}

fn observed(environment: &Environment) -> Evidence {
    let limits = Limits { available: true, cpus: Some(8), memory_bytes: Some(8 * 1024_u64.pow(3)), gpus: Some(1), disk_bytes: Some(80 * 1024_u64.pow(3)), ..Limits::default() };
    Evidence { machines: environment.machines.iter().map(|machine| (machine.id.name().clone(), limits.clone())).collect(), ..Evidence::default() }
}

fn solved(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Placement, Failure> {
    let intent = placed(document, environment).map_err(Failure::Declaration)?;
    Ok(intent.schedule(document, environment, evidence)?.solve(microlp::SolveOptions::default())?)
}

fn realized(text: &str) -> Result<Placement, Failure> {
    let document = decode(text)?;
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    solved(&document, environment, observed(environment))
}

#[rstest]
#[case::derived_where_none_is_stated("", &[(None, &["portfolio.db"][..]), (None, &["resize.db"][..])])]
#[case::stated_with_no_serves_in_place_of_the_derived(r#","instances":[{"part":"postgres","id":"instance:main"}]"#, &[(Some("main"), &["portfolio.db", "resize.db"][..])])]
#[case::second_beside_the_derived(r#","instances":[{"part":"postgres","id":"instance:own","serves":["app:resize"]}]"#, &[(None, &["portfolio.db"][..]), (Some("own"), &["resize.db"][..])])]
#[case::second_beside_a_stated_first(
    r#","instances":[{"part":"postgres","id":"instance:own","serves":["app:resize"]},{"part":"postgres","id":"instance:main"}]"#,
    &[(Some("main"), &["portfolio.db"][..]), (Some("own"), &["resize.db"][..])]
)]
#[case::serving_an_app_of_another_members_share(
    r#","instances":[{"part":"cache","id":"instance:sessions","serves":["app:portfolio"]}]"#,
    &[(None, &["portfolio.db"][..]), (None, &["resize.db"][..]), (Some("sessions"), &[][..])]
)]
fn requests_only_share_a_server_when_the_environment_declares_one(#[case] stated: &str, #[case] want: &[(Option<&str>, &[&str])]) -> Result<(), Failure> {
    let needs = r#","needs":{"db":{"postgres":{}}}"#;
    let text = document(&[app("portfolio", needs), app("resize", needs)], &format!("{ONE}{stated}"));
    let definition = decode(&text)?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let placement = solved(&definition, environment, observed(environment))?;
    let instances = &placement.resources.instances;
    let bindings = Bindings::new(instances);
    let got = instances
        .iter()
        .map(|instance| {
            let owners = instance.shares.iter().map(|share| share.owner.to_string()).sorted_unstable().collect::<Vec<_>>();
            (instance.declared().map(|id| id.name().as_ref()), owners)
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
                    let owner = format!("{}.{key}", app.id.name());
                    match target {
                        Binding::Service(service) => Ok((owner, service.share.owner.to_string(), service.instance.declared().map(|id| id.name().as_ref()))),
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
    r#"{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:spare"}"#,
    || Ok(vec![Refusal::Unhonored { subject: Box::new(thing(Kind::Instance, "spare")?), field: Field::Serves, by: By::Second, within: Box::new(thing(Kind::Environment, "production")?) }])
)]
#[case::third_stating_no_serves(
    r#"{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:spare"},{"part":"postgres","id":"instance:third"}"#,
    || Ok(vec![
        Refusal::Unhonored { subject: Box::new(thing(Kind::Instance, "spare")?), field: Field::Serves, by: By::Second, within: Box::new(thing(Kind::Environment, "production")?) },
        Refusal::Unhonored { subject: Box::new(thing(Kind::Instance, "third")?), field: Field::Serves, by: By::Second, within: Box::new(thing(Kind::Environment, "production")?) },
    ])
)]
#[case::serving_a_named_queue(
    r#"{"part":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"uploads"}}]}"#,
    || Ok(vec![Refusal::Unhonored { subject: Box::new(thing(Kind::Instance, "jobs")?), field: Field::Serves, by: By::Homed, within: Box::new(thing(Kind::Environment, "production")?) }])
)]
#[case::two_serving_one_app(
    r#"{"part":"postgres","id":"instance:one","serves":["app:portfolio"]},{"part":"postgres","id":"instance:two","serves":["app:portfolio"]}"#,
    || {
        let db = Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "db".parse()? });
        Ok(vec![Refusal::Duplicate { subject: db, by: nebts![thing(Kind::Instance, "one")?, thing(Kind::Instance, "two")?] }])
    }
)]
fn instance_whose_serves_places_no_share_alone_is_refused(#[case] stated: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Failure> {
    let needs = r#","needs":{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#;
    let text = document(&[app("portfolio", needs)], &format!(r#"{ONE},"instances":[{stated}]"#));
    assert_refusals(&text, planned, &want()?, stated);
    Ok(())
}

#[rstest]
#[case::held_at_the_catalogs_on_a_machine(19, "", || Ok(Hosting::Machine { member: Member::Postgres, on: "machine:web".parse()? }))]
#[case::hosted_version_and_location_of_a_database(
    16,
    r#","place":[{"thing":"instance:ledger","on":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}}]"#,
    || Ok(Hosting::Vendor(Form::AwsRds(aws::Rds { region: "eu-west-1".to_owned(), class: "db.t4g.medium".to_owned(), credential: None })))
)]
fn instance_major_and_move_reach_the_form_that_serves_it(#[case] major: u16, #[case] place: &str, #[case] want: fn() -> Result<Hosting, Refusal>) -> Result<(), Failure> {
    let text =
        document(&[app("portfolio", r#","needs":{"db":{"postgres":{}}}"#)], &format!(r#"{ONE},"instances":[{{"part":"postgres","id":"instance:ledger","major":{major},"move":"logical"}}]{place}"#));
    let placement = realized(&text)?;
    let actual = placement
        .resources
        .instances
        .iter()
        .map(|ledger| {
            (ledger.name().as_ref(), ledger.category, &ledger.placed.form, ledger.placed.major, ledger.placed.r#move, ledger.shares.iter().map(|share| share.owner.to_string()).collect::<Vec<_>>())
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, [("ledger", Category::RelationalDatabase, &want()?, NonZero::new(major), Some(Move::Logical), vec!["portfolio.db".to_owned()])]);
    Ok(())
}

#[rstest]
#[case::raised_past_the_catalogs("postgres", 20, "", None)]
#[case::lowered_under_the_catalogs("postgres", 18, "", None)]
#[case::the_default_members_where_members_names_another_of_no_machine_form("bucket", 4, r#","members":["rustfs"]"#, Some("rustfs"))]
fn instance_major_the_catalog_lacks_for_its_member_is_refused(#[case] part: &str, #[case] major: u16, #[case] members: &str, #[case] formless: Option<&'static str>) -> Result<(), Failure> {
    let place = r#","place":[{"thing":"instance:main","on":"machine:web"}]"#;
    let text = document(&[], &format!(r#"{ONE}{members},"instances":[{{"part":"{part}","id":"instance:main","major":{major}}}]{place}"#));
    let (main, within) = (Box::new(thing(Kind::Instance, "main")?), Box::new(thing(Kind::Environment, "production")?));
    let unformed = formless.map(|member| Refusal::Unhonored { subject: main.clone(), field: Field::Forms, by: By::Unformed(member), within: within.clone() });
    let want = iter::chain([Refusal::Unhonored { subject: main, field: Field::Major, by: By::Catalog, within }], unformed).collect::<Vec<_>>();
    assert_refusals(&text, planned, &want, &format!("major {major} of {part}{members}"));
    Ok(())
}

#[rstest]
#[case::its_category_requested(r#","needs":{"files":{"bucket":{}}}"#, "", &[Form::CloudflareR2], false)]
#[case::its_category_unrequested("", "", &[Form::CloudflareR2], false)]
#[case::a_place_row_holding_its_instance_on_a_machine_where_it_has_no_machine_form(r#","needs":{"files":{"bucket":{}}}"#, r#","place":[{"thing":"bucket","on":"machine:web"}]"#, &[], true)]
fn member_a_vendor_form_serves_in_place_of_is_refused_by_its_environment(#[case] needs: &str, #[case] place: &str, #[case] vendors: &[Form], #[case] machined: bool) -> Result<(), Failure> {
    let text = document(&[app("portfolio", needs)], &format!(r#"{ONE},"members":["rustfs"]{place}"#));
    let dropped = vendors.iter().map(|vendor| {
        Ok(Refusal::Unhonored { subject: Box::new(thing(Kind::Environment, "production")?), field: Field::Members, by: By::Form(Box::new(vendor.clone())), within: Box::new(Subject::Backend) })
    });
    let files = Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "files".parse()? });
    let unformed = machined.then_some(Ok(Refusal::Unhonored { subject: Box::new(files), field: Field::Forms, by: By::Unformed("rustfs"), within: Box::new(thing(Kind::Environment, "production")?) }));
    let want = dropped.chain(unformed).collect::<Result<Vec<_>, Refusal>>()?;
    assert_refusals(&text, planned, &want, &format!("{needs}{place}"));
    Ok(())
}
