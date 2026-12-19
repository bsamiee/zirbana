use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::{By, Category, Field, Form, Id, Key, Kind, Member, Name, Owner, ProcessReference, Refusal, Served, Subject, Supervisor, digitalocean, google, grouped};
use zirbana_plan::{Hosting, Instance, Placed, Placement, Resources, placed};

use crate::document::{assert_refusals, checked, thing};

// --- [CONSTANTS] -----------------------------------------------------------------------

const ONE: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}]"#;

const TWO: &str = r#","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}},{"id":"machine:box","capacity":{"ssh":{"host":"203.0.113.8"}}}]"#;

const CONTAINER: &str = r#","containers":[{"id":"container:search","image":"busybox:1.37.0"}]"#;

const DAEMON: &str = r#","daemons":[{"id":"daemon:sync","command":["sync"]}]"#;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Stated(Subject),
    Derived(Category),
}

#[derive(Debug, PartialEq, Eq)]
enum At {
    Machines(BTreeMap<Name, usize>),
    Member(Member, Name),
    Vendor(Form),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn planned(text: &str) -> Result<Result<Vec<Placement>, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| document.environments.iter().map(|environment| placed(&document, environment)).collect()))
}

fn landed(placements: &[Placement]) -> BTreeMap<Held, Vec<At>> {
    let single = |on: &Id<{ Kind::Machine }>| At::Machines(BTreeMap::from([(on.name().clone(), 1)]));
    let each = placements.iter().flat_map(|Placement { resources: Resources { containers, daemons, instances }, processes, routes: _ }| {
        let boxed = containers.iter().map(|container| (Held::Stated(Subject::from(&container.id)), single(&container.on)));
        let units = daemons.iter().map(|daemon| (Held::Stated(Subject::from(&daemon.id)), single(&daemon.on)));
        let runs = processes.iter().map(|run| (Held::Stated(Subject::Process(run.process.clone())), At::Machines(run.on.iter().map(|(on, count)| (on.name().clone(), count.get())).collect())));
        let parts = instances.iter().map(|instance @ Instance { category, placed: Placed { form, .. }, .. }| {
            let at = match form {
                Hosting::Machine { member, on } => At::Member(*member, on.name().clone()),
                Hosting::Vendor(vendor) => At::Vendor(vendor.clone()),
            };
            (instance.declared().map_or(Held::Derived(*category), |stated| Held::Stated(Subject::from(stated))), at)
        });
        boxed.chain(units).chain(runs).chain(parts).collect::<Vec<_>>()
    });
    grouped::<_, _, Vec<_>>(each.map(|(held, at)| (held, [at])))
}

fn document(apps: &str, fields: &str) -> String {
    format!(
        r#"{{"schema":"<version>","backend":"studio","forms":["cloudflare.r2","doppler.project"],"apps":[{apps}],
        "environments":[{{"id":"environment:production"{fields}}}]}}"#
    )
}

fn portfolio(fields: &str) -> String { format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}}{fields}}}"#) }

fn process(app: &str, name: &str) -> Result<Subject, Refusal> { Ok(Subject::Process(ProcessReference { app: Id::try_from(Name::try_new(app)?)?, process: Name::try_new(name)? })) }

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
    let fields = format!(r#"{TWO},"apps":["app:portfolio","app:resize"]{instances}{CONTAINER}{DAEMON},"place":[{}]"#, rows.join(","));
    let (web, on_box) = (Name::try_new("web")?, Name::try_new("box")?);
    let copies = |counts: &[(&Name, usize)]| At::Machines(counts.iter().map(|&(machine, count)| (machine.clone(), count)).collect());
    let want = BTreeMap::from([
        (Held::Stated(thing(Kind::Container, "search")?), vec![copies(&[(&on_box, 1)])]),
        (Held::Stated(thing(Kind::Daemon, "sync")?), vec![copies(&[(&on_box, 1)])]),
        (Held::Stated(thing(Kind::Instance, "main")?), vec![At::Member(Member::Postgres, on_box.clone())]),
        (Held::Stated(thing(Kind::Instance, "jobs")?), vec![At::Member(Member::Postgres, web.clone())]),
        (Held::Derived(Category::Cache), vec![At::Member(Member::Valkey, web.clone())]),
        (Held::Derived(Category::ObjectStorage), vec![At::Vendor(Form::CloudflareR2)]),
        (Held::Stated(process("portfolio", "web")?), vec![copies(&[(&web, 1), (&on_box, 1)])]),
        (Held::Stated(process("portfolio", "work")?), vec![copies(&[(&on_box, 1)])]),
        (Held::Stated(process("resize", "work")?), vec![copies(&[(&web, 2)])]),
    ]);
    let got = planned(&document(&apps.join(","), &fields))?.map(|placements| landed(&placements));
    assert_eq!(got, Ok(want), "each thing on the machines its row names, a row of no `on` on every machine, the bucket at the backend's form, and `docs` nowhere");
    Ok(())
}

#[rstest]
#[case::implied_process_of_no_machine(&portfolio(""), "", || Ok(vec![unhonored(process("portfolio", "web")?, Field::Machines, By::NoMachine, production()?)]))]
#[case::derived_database_of_no_machine_beside_a_bucket_at_its_vendor(&portfolio(r#","needs":{"db":{"postgres":{}},"files":{"bucket":{}}}"#), "", || {
    let db = Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "db".parse()? });
    Ok(vec![unhonored(db, Field::Machines, By::NoMachine, production()?), unhonored(process("portfolio", "web")?, Field::Machines, By::NoMachine, production()?)])
})]
#[case::container_of_no_machine("", CONTAINER, || Ok(vec![unhonored(thing(Kind::Container, "search")?, Field::Machines, By::NoMachine, production()?)]))]
#[case::instance_no_row_places_over_two_machines(
    "",
    &format!(r#"{TWO},"instances":[{{"part":"cache","id":"instance:sessions"}}]"#),
    || Ok(vec![unhonored(thing(Kind::Instance, "sessions")?, Field::Place, By::Several, production()?)])
)]
#[case::container_on_two_machines(
    "",
    &format!(r#"{TWO}{CONTAINER},"place":[{{"thing":"container:search","on":["machine:web","machine:box"]}}]"#),
    || Ok(vec![unhonored(thing(Kind::Container, "search")?, Field::On, By::Choice, production()?)])
)]
#[case::one_copy_over_two_machines(
    "",
    &format!(r#"{TWO}{CONTAINER},"place":[{{"thing":"container:search","on":["machine:web","machine:box"],"replicas":1}}]"#),
    || Ok(vec![unhonored(thing(Kind::Container, "search")?, Field::On, By::Choice, production()?)])
)]
#[case::daemon_row_of_no_on_over_two_machines(
    "",
    &format!(r#"{TWO}{DAEMON},"place":[{{"thing":"daemon:sync"}}]"#),
    || Ok(vec![unhonored(thing(Kind::Daemon, "sync")?, Field::On, By::Choice, production()?)])
)]
#[case::daemon_row_of_no_on_over_one_machine("", &format!(r#"{ONE}{DAEMON},"place":[{{"thing":"daemon:sync"}}]"#), || Ok(vec![]))]
#[case::instance_of_two_copies_on_one_machine(
    "",
    &format!(r#"{ONE},"instances":[{{"part":"cache","id":"instance:sessions"}}],"place":[{{"thing":"instance:sessions","on":"machine:web","replicas":2}}]"#),
    || Ok(vec![unhonored(thing(Kind::Instance, "sessions")?, Field::Replicas, By::Copies, production()?)])
)]
#[case::container_of_one_copy_on_one_machine("", &format!(r#"{ONE}{CONTAINER},"place":[{{"thing":"container:search","on":"machine:web","replicas":1}}]"#), || Ok(vec![]))]
#[case::stated_instance_placed_by_its_parts_row("", &format!(r#"{TWO},"instances":[{{"part":"postgres","id":"instance:main"}}],"place":[{{"thing":"postgres","on":"machine:box"}}]"#), || Ok(vec![]))]
#[case::member_of_no_machine_form(
    &portfolio(r#","needs":{"files":{"bucket":{}}}"#),
    &format!(r#"{ONE},"members":["rustfs"],"place":[{{"thing":"bucket","on":"machine:web"}}]"#),
    || Ok(vec![unhonored(Subject::Owner(Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "files".parse()? }), Field::Forms, By::Unformed("rustfs"), production()?)])
)]
fn thing_is_refused_by_name_unless_one_machine_holds_it(#[case] apps: &str, #[case] fields: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Failure> {
    assert_refusals(&document(apps, fields), planned, &want()?, fields);
    Ok(())
}

// --- [FORMS] ---------------------------------------------------------------------------

#[rstest]
#[case::bucket_at_the_backends_form(r#""files":{"bucket":{}}"#, "", Category::ObjectStorage, || Ok(At::Vendor(Form::CloudflareR2)))]
#[case::bucket_self_hosted_where_its_row_names_a_machine(
    r#""files":{"bucket":{}}"#,
    r#","place":[{"thing":"bucket","on":"machine:web"}]"#,
    Category::ObjectStorage,
    || Ok(At::Member(Member::Seaweedfs, Name::try_new("web")?))
)]
#[case::database_at_an_environment_default(
    r#""db":{"postgres":{}}"#,
    r#","forms":[{"google.cloudSql":{"project":"storage-team","region":"us-central1","tier":"db-custom-2-7680"}}]"#,
    Category::RelationalDatabase,
    || Ok(At::Vendor(Form::GoogleCloudSql(google::CloudSql { project: "storage-team".to_owned(), region: "us-central1".to_owned(), tier: "db-custom-2-7680".to_owned() })))
)]
#[case::stream_uses_the_row_for_its_database(
    r#""events":{"stream":{}}"#,
    r#","place":[{"thing":"stream","on":{"digitalocean.postgres":{"region":"fra1","size":"db-s-2vcpu-4gb"}}}]"#,
    Category::RelationalDatabase,
    || Ok(At::Vendor(Form::DigitaloceanPostgres(digitalocean::Postgres { region: "fra1".to_owned(), size: "db-s-2vcpu-4gb".to_owned() })))
)]
#[case::cache(r#""sessions":"cache""#, "", Category::Cache, || Ok(At::Member(Member::Valkey, Name::try_new("web")?)))]
#[case::kept_data(r#""sessions":"kv""#, "", Category::KeyValue, || Ok(At::Member(Member::Valkey, Name::try_new("web")?)))]
fn request_derives_the_form_and_member_its_environment_gives(#[case] needs: &str, #[case] fields: &str, #[case] category: Category, #[case] want: fn() -> Result<At, Refusal>) -> Result<(), Failure> {
    let text = document(&portfolio(&format!(r#","needs":{{{needs}}}"#)), &format!("{ONE}{fields}"));
    let got = planned(&text)?.map(|placements| landed(&placements).remove(&Held::Derived(category)));
    assert_eq!(got, Ok(Some(vec![want()?])), "needs {needs} with {fields}");
    Ok(())
}

#[rstest]
#[case::one_form_of_each_category(&document("", ONE), || Ok(vec![]))]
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
