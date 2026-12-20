use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use zirbana_document::catalog::Member;
use zirbana_document::category::{Category, Served};
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::Supervisor;
use zirbana_document::identity::{Id, Kind, Owner, ProcessReference};
use zirbana_document::names::{Key, Name};
use zirbana_document::provider::{Form, digitalocean, google};
use zirbana_plan::error::{PlacementConflict, ScheduleError};
use zirbana_plan::instances::Hosting;
use zirbana_plan::placement::placed;
use zirbana_plan::scheduling::Workload;

use super::{Failure, observed, planned, realized, solved};
use crate::document::{assert_refusals, decode, thing};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

const TWO: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#;

const CONTAINER: &str = r#","containers":[{"id":"container:search","image":"busybox:1.37.0"}]"#;

const DAEMON: &str = r#","daemons":[{"id":"daemon:sync","command":["sync"]}]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &str, fields: &str) -> String {
    format!(
        r#"{{"schema":"<version>","backend":"studio","forms":["cloudflare.r2","doppler.project"],"apps":[{apps}],
        "environments":[{{"id":"environment:production"{fields}}}]}}"#
    )
}

fn portfolio(fields: &str) -> String { format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}}{fields}}}"#) }

fn process(app: &str, name: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: Id::try_from(Name::try_new(app)?)?, process: Name::try_new(name)? }) }

fn production() -> Result<Subject, Refusal> { thing(Kind::Environment, "production") }

fn unhonored(subject: Subject, field: Field, by: By, within: Subject) -> Refusal { Refusal::Unhonored { subject: Box::new(subject), field, by, within: Box::new(within) } }

// --- [LANDING] -------------------------------------------------------------------------

#[test]
fn each_thing_lands_where_its_row_places_it_and_an_app_left_out_lands_nowhere() -> Result<(), Failure> {
    let apps = [
        portfolio(r#","needs":{"db":{"postgres":{}},"files":{"bucket":{}},"sessions":"cache"},"processes":{"web":{"port":3000},"work":{}}"#),
        r#"{"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},"needs":{"db":{"postgres":{}}},"processes":{"work":{}}}"#.to_owned(),
        r#"{"id":"app:docs","source":{"node":{"folder":"./apps/docs"}},"needs":{"sessions":"kv"},"processes":{"web":{}}}"#.to_owned(),
    ];
    let rows = [
        r#"{"thing":{"app":"app:portfolio","process":"web"}}"#,
        r#"{"thing":{"app":"app:portfolio","process":"work"},"on":"machine:box"}"#,
        r#"{"thing":{"app":"app:resize","process":"work"},"on":"machine:web","replicas":2}"#,
        r#"{"thing":"container:search","on":"machine:box"}"#,
        r#"{"thing":"daemon:sync","on":"machine:box"}"#,
        r#"{"thing":"instance:main","on":"machine:box"}"#,
        r#"{"thing":"instance:jobs","on":"machine:web"}"#,
        r#"{"thing":"cache","on":"machine:web"}"#,
    ];
    let instances = r#","instances":[{"part":"postgres","id":"instance:main"},{"part":"postgres","id":"instance:jobs","serves":["app:resize"]}]"#;
    let network = r#","networks":[{"name":"office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}]"#;
    let fields = format!(r#"{TWO},"apps":["app:portfolio","app:resize"]{network}{instances}{CONTAINER}{DAEMON},"place":[{}]"#, rows.join(","));
    let definition = decode(&document(&apps.join(","), &fields))?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let (web, storage) = ("machine:web".parse::<Id<{ Kind::Machine }>>()?, "machine:box".parse::<Id<{ Kind::Machine }>>()?);
    let mut evidence = observed(environment);
    evidence.addresses = BTreeMap::from([(web.name().clone(), BTreeSet::from(["10.30.1.7".parse().unwrap()])), (storage.name().clone(), BTreeSet::from(["10.30.1.8".parse().unwrap()]))]);
    let placement = solved(&definition, environment, evidence)?;
    let got = placement.allocations().map(|allocation| (allocation.workload, allocation.machine.clone(), allocation.copies)).collect::<Vec<_>>();
    let want = [
        (Workload::Container("container:search".parse()?), storage.clone(), 1),
        (Workload::Daemon("daemon:sync".parse()?), storage.clone(), 1),
        (Workload::Instance(Name::try_new("main")?), storage.clone(), 1),
        (Workload::Instance(Name::try_new("jobs")?), web.clone(), 1),
        (Workload::Instance(Name::try_new("cache-app-portfolio-sessions")?), web.clone(), 1),
        (Workload::Process(process("portfolio", "web")?), web.clone(), 1),
        (Workload::Process(process("portfolio", "web")?), storage.clone(), 1),
        (Workload::Process(process("portfolio", "work")?), storage.clone(), 1),
        (Workload::Process(process("resize", "work")?), web.clone(), 2),
    ];
    assert_eq!(got.len(), want.len());
    assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), BTreeSet::from(want));
    let hosted = placement
        .resources
        .instances
        .iter()
        .filter_map(|instance| match &instance.placed.form {
            Hosting::Vendor(form) => Some((instance.category, form)),
            Hosting::Machine { .. } => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(hosted, [(Category::ObjectStorage, &Form::CloudflareR2)]);
    assert_eq!(placement.path(&web, &storage).and_then(|path| path.observed), Some("10.30.1.8".parse().unwrap()));
    assert_eq!(placement.path(&storage, &web).and_then(|path| path.observed), Some("10.30.1.7".parse().unwrap()));
    Ok(())
}

#[rstest]
#[case::implied_process_of_no_machine(&portfolio(""), "", || Ok(vec![unhonored(Subject::Process(process("portfolio", "web")?), Field::Machines, By::NoMachine, production()?)]))]
#[case::derived_database_of_no_machine_beside_a_bucket_at_its_vendor(&portfolio(r#","needs":{"db":{"postgres":{}},"files":{"bucket":{}}}"#), "", || {
    let db = Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "db".parse()? });
    Ok(vec![unhonored(db, Field::Machines, By::NoMachine, production()?), unhonored(Subject::Process(process("portfolio", "web")?), Field::Machines, By::NoMachine, production()?)])
})]
#[case::container_of_no_machine("", CONTAINER, || Ok(vec![unhonored(thing(Kind::Container, "search")?, Field::Machines, By::NoMachine, production()?)]))]
#[case::container_everywhere_would_create_two_copies(
    "",
    &format!(r#"{TWO}{CONTAINER},"place":[{{"thing":"container:search","on":["machine:web","machine:box"]}}]"#),
    || Ok(vec![unhonored(thing(Kind::Container, "search")?, Field::Replicas, By::Copies, production()?)])
)]
#[case::daemon_everywhere_would_create_two_copies(
    "",
    &format!(r#"{TWO}{DAEMON},"place":[{{"thing":"daemon:sync"}}]"#),
    || Ok(vec![unhonored(thing(Kind::Daemon, "sync")?, Field::Replicas, By::Copies, production()?)])
)]
#[case::instance_of_two_copies_on_one_machine(
    "",
    &format!(r#"{ONE},"instances":[{{"part":"cache","id":"instance:sessions"}}],"place":[{{"thing":"instance:sessions","on":"machine:web","replicas":2}}]"#),
    || Ok(vec![unhonored(thing(Kind::Instance, "sessions")?, Field::Replicas, By::Copies, production()?)])
)]
#[case::member_of_no_machine_form(
    &portfolio(r#","needs":{"files":{"bucket":{}}}"#),
    &format!(r#"{ONE},"members":["rustfs"],"place":[{{"thing":"bucket","on":"machine:web"}}]"#),
    || Ok(vec![unhonored(Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "files".parse()? }), Field::Forms, By::Unformed("rustfs"), production()?)])
)]
fn invalid_declarations_keep_each_workload_and_cause(#[case] apps: &str, #[case] fields: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Failure> {
    assert_refusals(&document(apps, fields), planned, &want()?, fields);
    Ok(())
}

#[test]
fn one_copy_uses_the_observed_candidate_and_missing_evidence_keeps_both_causes() -> Result<(), Failure> {
    let fields = format!(r#"{TWO}{CONTAINER},"place":[{{"thing":"container:search","on":["machine:box","machine:web"],"replicas":1}}]"#);
    let definition = decode(&document("", &fields))?;
    let environment = definition.environments.first().ok_or(Failure::Environment)?;
    let workload = Workload::Container("container:search".parse()?);
    let (box_name, web) = (Name::try_new("box")?, Name::try_new("web")?);
    let mut evidence = observed(environment);
    evidence.machines.get_mut(&box_name).expect("box evidence").available = false;
    let placement = solved(&definition, environment, evidence.clone())?;
    assert_eq!(placement.allocations().map(|entry| (entry.workload, entry.machine.name(), entry.copies)).collect::<Vec<_>>(), [(workload.clone(), &web, 1)]);

    evidence.machines.remove(&web);
    let intent = placed(&definition, environment).map_err(Failure::Declaration)?;
    let outcome = intent.schedule(&definition, environment, evidence)?.solve(None);
    assert_matches!(outcome, Err(ScheduleError::Conflicts(conflicts)) if conflicts == [
        PlacementConflict::Unavailable { workload: workload.clone(), machine: box_name },
        PlacementConflict::Unobserved { workload: workload.clone(), machine: web },
        PlacementConflict::Count { workload, copies: 1, assigned: 0 },
    ]);
    Ok(())
}

// --- [FORMS] ---------------------------------------------------------------------------

#[rstest]
#[case::bucket_at_the_backends_form(r#""files":{"bucket":{}}"#, "", Category::ObjectStorage, || Ok(Hosting::Vendor(Form::CloudflareR2)))]
#[case::bucket_self_hosted_where_its_row_names_a_machine(
    r#""files":{"bucket":{}}"#,
    r#","place":[{"thing":"bucket","on":"machine:web"}]"#,
    Category::ObjectStorage,
    || Ok(Hosting::Machine { member: Member::Seaweedfs, on: "machine:web".parse()? })
)]
#[case::database_at_an_environment_default(
    r#""db":{"postgres":{}}"#,
    r#","forms":[{"google.cloudSql":{"project":"storage-team","region":"us-central1","tier":"db-custom-2-7680"}}]"#,
    Category::RelationalDatabase,
    || Ok(Hosting::Vendor(Form::GoogleCloudSql(google::CloudSql { project: "storage-team".to_owned(), region: "us-central1".to_owned(), tier: "db-custom-2-7680".to_owned(), credential: None })))
)]
#[case::stream_uses_the_row_for_its_database(
    r#""events":{"stream":{}}"#,
    r#","place":[{"thing":"stream","on":{"digitalocean.postgres":{"region":"fra1","size":"db-s-2vcpu-4gb"}}}]"#,
    Category::RelationalDatabase,
    || Ok(Hosting::Vendor(Form::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".to_owned(), size: "db-s-2vcpu-4gb".to_owned(), credential: None })))
)]
#[case::cache(r#""sessions":"cache""#, "", Category::Cache, || Ok(Hosting::Machine { member: Member::Valkey, on: "machine:web".parse()? }))]
#[case::kept_data(r#""sessions":"kv""#, "", Category::KeyValue, || Ok(Hosting::Machine { member: Member::Valkey, on: "machine:web".parse()? }))]
#[case::redis_cache(r#""sessions":"cache""#, r#","members":["redis"]"#, Category::Cache, || Ok(Hosting::Machine { member: Member::Redis, on: "machine:web".parse()? }))]
#[case::redis_database(r#""sessions":"kv""#, r#","members":["redis"]"#, Category::KeyValue, || Ok(Hosting::Machine { member: Member::Redis, on: "machine:web".parse()? }))]
fn request_derives_the_form_and_member_its_environment_gives(
    #[case] needs: &str,
    #[case] fields: &str,
    #[case] category: Category,
    #[case] want: fn() -> Result<Hosting, Refusal>,
) -> Result<(), Failure> {
    let text = document(&portfolio(&format!(r#","needs":{{{needs}}}"#)), &format!("{ONE}{fields}"));
    let placement = realized(&text)?;
    let got = placement.resources.instances.iter().filter(|instance| instance.category == category).map(|instance| &instance.placed.form).collect::<Vec<_>>();
    assert_eq!(got, [&want()?], "needs {needs} with {fields}");
    Ok(())
}

#[rstest]
#[case::environment_forms_of_one_category(&document("", &format!(r#"{ONE},"forms":["cloudflare.r2",{{"digitalocean.spaces":{{"region":"fra1"}}}}]"#)), || {
    Ok(vec![unhonored(thing(Kind::Environment, "production")?, Field::Forms, By::Twice(Served::Category(Category::ObjectStorage)), Subject::Backend)])
})]
#[case::backend_forms_of_one_category(
    r#"{"schema":"<version>","backend":"studio","forms":["cloudflare.r2","cloudflare.r2"],
    "environments":[{"id":"environment:production","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]}]}"#,
    || Ok(vec![unhonored(Subject::Backend, Field::Forms, By::Twice(Served::Category(Category::ObjectStorage)), Subject::Backend)])
)]
#[case::members_of_one_category(
    &document(&portfolio(r#","needs":{"files":{"bucket":{}}}"#), &format!(r#"{ONE},"members":["rustfs","rustfs"],"place":[{{"thing":"bucket","on":"machine:web"}}]"#)),
    || {
        let files = Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: Key::try_new("files")? });
        Ok(vec![
            unhonored(thing(Kind::Environment, "production")?, Field::Members, By::Twice(Served::Category(Category::ObjectStorage)), Subject::Backend),
            unhonored(files, Field::Forms, By::Unformed("rustfs"), production()?),
        ])
    }
)]
fn two_forms_or_members_of_one_category_are_refused(#[case] text: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Failure> {
    assert_refusals(text, planned, &want()?, "two forms or members of one category");
    Ok(())
}

// --- [SCHEDULING] ----------------------------------------------------------------------

#[rstest]
#[case::login_under_the_system_scope_it_defaults_to(r#","keep":{"start":"login"}"#, &[Field::Start])]
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, &[])]
fn environment_daemon_is_a_system_unit_of_systemd(#[case] keep: &str, #[case] fields: &[Field]) -> Result<(), Failure> {
    let text = document("", &format!(r#"{ONE},"daemons":[{{"id":"daemon:sync","command":["sync"]{keep}}}]"#));
    let want = fields.iter().map(|field| Ok(unhonored(thing(Kind::Daemon, "sync")?, field.clone(), By::Supervisor(Supervisor::Systemd), production()?))).collect::<Result<Vec<_>, Refusal>>()?;
    assert_refusals(&text, planned, &want, keep);
    Ok(())
}

#[rstest]
#[case::fleet_fixture(
    include_str!("../fixtures/definitions/environment-fleet/document.json"),
    || Ok(vec![unhonored(thing(Kind::Environment, "fleet")?, Field::Scheduling, By::Cluster, Subject::Backend)])
)]
#[case::beside_a_database_name_past_its_limit_and_a_daemon_refused_under_any_scheduling(
    &document(
        &portfolio(&format!(r#","needs":{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(48))),
        &format!(r#"{ONE},"scheduling":"cluster","daemons":[{{"id":"daemon:sync","command":["sync"],"keep":{{"start":"login"}}}}]"#)
    ),
    || {
        let db = Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "d".repeat(48).parse()? });
        Ok(vec![
            unhonored(thing(Kind::Environment, "production")?, Field::Scheduling, By::Cluster, Subject::Backend),
            unhonored(db, Field::Name, By::Limit(57), production()?),
            unhonored(thing(Kind::Daemon, "sync")?, Field::Start, By::Supervisor(Supervisor::Systemd), production()?),
        ])
    }
)]
fn cluster_environment_is_refused_whole_by_its_scheduling(#[case] text: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Failure> {
    assert_refusals(text, planned, &want()?, "an environment under `cluster`");
    Ok(())
}
