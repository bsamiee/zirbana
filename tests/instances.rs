mod homes;
mod placement;
mod resolver;
mod routes;
mod secrets;
mod spellings;
mod variables;

use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nebts};
use rstest::rstest;
use zirbana_document::{By, Category, Field, Form, Id, Kind, Member, Move, Name, Owner, Refusal, Subject, aws};
use zirbana_plan::{Hosting, Instance, Placed, Placement, placed};

use crate::document::{assert_refusals, checked, thing};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[String], fields: &str) -> String {
    format!(r#"{{"schema":"<version>","backend":"studio","forms":["cloudflare.r2"],"apps":[{}],"environments":[{{"id":"environment:production"{fields}}}]}}"#, apps.join(","))
}

fn app(name: &str, fields: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}}{fields}}}"#) }

fn planned(text: &str) -> Result<Result<Vec<Placement>, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| document.environments.iter().map(|environment| placed(&document, environment)).collect()))
}

fn instances(text: &str) -> Result<Result<Vec<Instance<Placed>>, NEVec<Refusal>>, Failure> {
    Ok(planned(text)?.map(|placements| placements.into_iter().flat_map(|placement| placement.resources.instances).collect()))
}

fn machine(member: Member, on: &str) -> Result<Hosting, Refusal> { Ok(Hosting::Machine { member, on: Id::try_from(Name::try_new(on)?)? }) }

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
    let held = |instance: Instance<Placed>| (instance.declared().map(|id| id.name().to_string()), instance.shares.iter().map(|share| share.owner.to_string()).collect::<BTreeSet<_>>());
    let got = instances(&text)?.map(|found| found.into_iter().map(held).collect::<BTreeSet<_>>());
    let want = want.iter().map(|&(id, owners)| (id.map(str::to_owned), owners.iter().map(|&owner| owner.to_owned()).collect::<BTreeSet<_>>())).collect::<BTreeSet<_>>();
    assert_eq!(got, Ok(want), "instances: {stated}");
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
#[case::first_stating_none_after_one_serving(r#"{"part":"postgres","id":"instance:own","serves":["app:portfolio"]},{"part":"postgres","id":"instance:main"}"#, || Ok(vec![]))]
#[case::first_of_each_of_two_members(r#"{"part":"postgres","id":"instance:main"},{"part":"cache","id":"instance:sessions"}"#, || Ok(vec![]))]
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
#[case::held_at_the_catalogs_on_a_machine(r#""part":"postgres","id":"instance:main","major":19,"move":"logical""#, "", || {
    let placed = Placed { form: machine(Member::Postgres, "web")?, major: Some(const { NonZero::new(19).unwrap() }), r#move: Some(Move::Logical) };
    Instance::new(Some("instance:main".parse()?), Category::RelationalDatabase, Vec::new(), placed)
})]
#[case::hosted_version_and_location_of_a_database(
    r#""part":"postgres","id":"instance:ledger","major":16,"move":"logical""#,
    r#","place":[{"thing":"instance:ledger","on":{"aws.rds":{"region":"eu-west-1","class":"db.t4g.medium"}}}]"#,
    || {
        let form = Hosting::Vendor(Form::AwsRds(aws::Rds { region: "eu-west-1".to_owned(), class: "db.t4g.medium".to_owned() }));
        let placed = Placed { form, major: Some(const { NonZero::new(16).unwrap() }), r#move: Some(Move::Logical) };
        Instance::new(Some("instance:ledger".parse()?), Category::RelationalDatabase, Vec::new(), placed)
    }
)]
fn instance_major_and_move_reach_the_form_that_serves_it(#[case] stated: &str, #[case] place: &str, #[case] want: fn() -> Result<Instance<Placed>, Refusal>) -> Result<(), Failure> {
    let text = document(&[], &format!(r#"{ONE},"instances":[{{{stated}}}]{place}"#));
    assert_eq!(instances(&text)?, Ok(vec![want()?]), "instance: {stated}");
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

#[rstest]
#[case::a_cache_and_kept_data_sharing_one_port(
    r#","needs":{"sessions":"cache","flags":"kv"}"#,
    r#"{"thing":"cache","on":"machine:box"},{"thing":"kv","on":"machine:box"}"#,
    &[(Category::Cache, Member::Valkey), (Category::KeyValue, Member::Valkey)]
)]
#[case::the_postgresql_a_stream_sits_on(r#","needs":{"events":{"stream":{}}}"#, r#"{"thing":"stream","on":"machine:box"}"#, &[(Category::RelationalDatabase, Member::Postgres)])]
fn part_a_place_row_names_lands_on_its_machine_for_processes_on_another(#[case] needs: &str, #[case] rows: &str, #[case] want: &[(Category, Member)]) -> Result<(), Failure> {
    const TWO: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#;
    let web = format!(r#"{needs},"processes":{{"web":{{}}}}"#);
    let text = document(&[app("portfolio", &web)], &format!(r#"{TWO},"place":[{{"thing":{{"app":"app:portfolio","process":"web"}},"on":"machine:web"}},{rows}]"#));
    let got = instances(&text)?.map(|found| {
        let mut forms = found.into_iter().map(|instance| (instance.category, instance.placed.form)).collect::<Vec<_>>();
        forms.sort_by_key(|(category, _)| *category);
        forms
    });
    let want = want.iter().map(|&(category, member)| Ok((category, machine(member, "box")?))).collect::<Result<Vec<_>, Refusal>>()?;
    assert_eq!(got, Ok(want), "rows: {rows}");
    Ok(())
}
