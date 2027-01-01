use core::fmt::Debug;
use std::path::{Path, PathBuf};

use clap::error::ErrorKind;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::literal;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::requests::backups::{BackupRestore, BackupTest};
use zirbana_deployment::requests::environments::Rotate;
use zirbana_deployment::requests::releases::{Apply, Destroy};
use zirbana_deployment::requests::state::Settle;
use zirbana_deployment::requests::telemetry::Query;
use zirbana_deployment::requests::volumes::VolumeMove;
use zirbana_deployment::requests::{Operation, Request, Visitor, each};
use zirbana_deployment::{RemovalSelection, SuggestedArguments, SuggestedCall, SuggestedRemoval, SuggestedRun};

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST: &str = "0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55";

// --- [TYPES] ---------------------------------------------------------------------------

struct Calling<'call> {
    call: &'call SuggestedCall,
    directories: Vec<Option<PathBuf>>,
}

impl Visitor for Calling<'_> {
    fn operation<O: Operation>(&mut self) {
        let mut stated = json!(self.call);
        let is_named = self.call.to_string().starts_with(O::NAME) && stated.get("name").is_some_and(|name| *name == O::ID);
        let arguments = stated.get_mut("arguments").filter(|_| is_named).map(Value::take);
        let read = arguments.and_then(|arguments| Request::<O>::read(serde_path_to_error::deserialize(arguments).ok()?).ok());
        self.directories.extend(read.map(|request| request.place.directory));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn worded<O: Operation>(words: &[&str]) -> Result<O, clap::Error> { O::from_arg_matches(&O::augment_args(clap::Command::new(O::ID).no_binary_name(true)).try_get_matches_from(words)?) }
fn stated<O: Operation>(arguments: Value) -> Outcome<O> { Ok(Request::<O>::read(serde_path_to_error::deserialize(arguments)?)?.input) }
fn both<O: Operation + Debug>(words: &[&str], arguments: Value) -> Outcome<[String; 2]> { Ok([format!("{:?}", worded::<O>(words)?), format!("{:?}", stated::<O>(arguments)?)]) }
fn refusals<O: Operation>(words: &[&str], arguments: Value) -> (Option<ErrorKind>, bool) { (worded::<O>(words).err().map(|refused| refused.kind()), stated::<O>(arguments).is_err()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_suggested_call_is_a_call_of_the_operation_it_names() {
    let environment = literal!(Name, "production");
    let (arguments, run) = (SuggestedArguments::from(environment.clone()), SuggestedRun { id: Uuid::nil(), environment: environment.clone(), place: None });
    let calls = [
        SuggestedCall::Plan(arguments.clone()),
        SuggestedCall::StateInspect(arguments.clone()),
        SuggestedCall::StateHistory(arguments.clone()),
        SuggestedCall::StateRepair(arguments.clone()),
        SuggestedCall::BackupList(arguments.clone()),
        SuggestedCall::ReleaseStatus(arguments),
        SuggestedCall::Destroy(SuggestedRemoval { environment, selection: RemovalSelection::Workloads, place: None }),
        SuggestedCall::RunResume(run.clone()),
        SuggestedCall::RunCancel(run),
    ];
    for call in calls.map(|call| call.in_directory(Some(Path::new("site")))) {
        let mut calling = Calling { call: &call, directories: Vec::new() };
        each(&mut calling);
        assert_eq!(calling.directories, [Some(PathBuf::from("site"))], "{call}");
    }
}

#[rstest]
#[case::everything_of_this_computer(both::<Apply>, &[], json!({}))]
#[case::one_app(both::<Apply>, &["production", "app:shop"], json!({ "environment": "production", "apps": ["app:shop"] }))]
#[case::a_saved_plan_that_is_left(both::<Apply>, &["--plan", "release.json", "--detach"], json!({ "plan": "release.json", "submission": "detach" }))]
#[case::what_is_obsolete(both::<Destroy>, &["production"], json!({ "environment": "production" }))]
#[case::named_data(both::<Destroy>, &["production", "--delete", "volume:data"], json!({ "environment": "production", "selection": { "obsolete": { "delete": ["volume:data"] } } }))]
#[case::all_workloads(both::<Destroy>, &["production", "--workloads"], json!({ "environment": "production", "selection": "workloads" }))]
#[case::a_move(both::<VolumeMove>, &["production", "volume:data"], json!({ "environment": "production", "volume": "volume:data" }))]
#[case::the_end_of_a_move(both::<VolumeMove>, &["production", "volume:data", "--forget"], json!({ "environment": "production", "volume": "volume:data", "course": "forget" }))]
#[case::an_object(both::<Settle>, &["production", REQUEST, "--id", "i-0"], json!({ "environment": "production", "request": REQUEST, "decision": { "id": "i-0" } }))]
#[case::no_object(both::<Settle>, &["production", REQUEST, "--absent"], json!({ "environment": "production", "request": REQUEST, "decision": "absent" }))]
#[case::one_credential(both::<Rotate>, &["production", "instance:main"], json!({ "environment": "production", "course": { "renew": ["instance:main"] } }))]
#[case::the_former_credentials(both::<Rotate>, &["production", "--withdraw"], json!({ "environment": "production", "course": "withdraw" }))]
#[case::the_latest_archive(both::<BackupTest>, &["production", "main/shop"], json!({ "environment": "production", "source": { "archived": { "data": "main/shop" } } }))]
#[case::an_instant(
    both::<BackupTest>,
    &["production", "main/shop", "--at", "7", "--timeline", "2"],
    json!({ "environment": "production", "source": { "instant": { "data": "main/shop", "at": "7", "timeline": 2 } } })
)]
#[case::live_data(both::<BackupTest>, &["--live", "app:shop/database:db"], json!({ "source": { "live": "app:shop/database:db" } }))]
#[case::a_store_of_everybody(both::<Query>, &["--shared", "production"], json!({ "source": { "shared": "production" } }))]
#[case::a_store_in_a_file(both::<Query>, &["--history", "old.sqlite3"], json!({ "source": { "history": "old.sqlite3" } }))]
#[case::a_pending_restore(both::<BackupRestore>, &["production"], json!({ "environment": "production" }))]
#[case::a_service_at_a_time(both::<BackupRestore>, &["production", "main", "--at", "7"], json!({ "environment": "production", "data": "main", "at": "7" }))]
fn a_choice_is_the_same_in_words_and_in_json(#[case] read: fn(&[&str], Value) -> Outcome<[String; 2]>, #[case] words: &[&str], #[case] arguments: Value) -> Outcome {
    let [worded, stated] = read(words, arguments)?;
    assert_eq!(worded, stated, "{words:?}");
    Ok(())
}

#[rstest]
#[case::a_plan_and_an_environment(refusals::<Apply>, &["production", "--plan", "release.json"], json!({ "plan": "release.json", "environment": "production" }))]
#[case::a_plan_and_an_app(refusals::<Apply>, &["production", "app:shop", "--plan", "release.json"], json!({ "plan": "release.json", "apps": ["app:shop"] }))]
#[case::two_ways_to_leave(refusals::<Apply>, &["--detach", "--handoff"], json!({ "submission": { "detach": null, "handoff": null } }))]
#[case::workloads_and_data(
    refusals::<Destroy>,
    &["production", "--workloads", "--delete", "volume:data"],
    json!({ "environment": "production", "selection": { "workloads": null, "obsolete": { "delete": ["volume:data"] } } })
)]
#[case::both_ends_of_a_move(
    refusals::<VolumeMove>,
    &["production", "volume:data", "--withdraw", "--forget"],
    json!({ "environment": "production", "volume": "volume:data", "course": { "withdraw": null, "forget": null } })
)]
#[case::an_object_and_none(
    refusals::<Settle>,
    &["production", REQUEST, "--id", "i-0", "--absent"],
    json!({ "environment": "production", "request": REQUEST, "decision": { "id": "i-0", "absent": null } })
)]
#[case::new_and_former_credentials(
    refusals::<Rotate>,
    &["production", "instance:main", "--withdraw"],
    json!({ "environment": "production", "course": { "renew": ["instance:main"], "withdraw": null } })
)]
#[case::an_archive_and_live_data(
    refusals::<BackupTest>,
    &["production", "main/shop", "--live", "app:shop/database:db"],
    json!({ "environment": "production", "source": { "archived": { "data": "main/shop" }, "live": "app:shop/database:db" } })
)]
#[case::two_stores(refusals::<Query>, &["--shared", "production", "--history", "old.sqlite3"], json!({ "source": { "shared": "production", "history": "old.sqlite3" } }))]
#[case::an_archive_and_a_time(
    refusals::<BackupRestore>,
    &["production", "main/shop", REQUEST, "--at", "7"],
    json!({ "environment": "production", "data": "main/shop", "archive": REQUEST, "at": "7" })
)]
fn no_request_holds_two_forms_of_a_choice(#[case] refused: fn(&[&str], Value) -> (Option<ErrorKind>, bool), #[case] words: &[&str], #[case] arguments: Value) {
    assert_eq!(refused(words, arguments), (Some(ErrorKind::ArgumentConflict), true), "{words:?}");
}

#[rstest]
#[case::no_decision(refusals::<Settle>, &["production", REQUEST], json!({ "environment": "production", "request": REQUEST }))]
#[case::no_data(refusals::<BackupTest>, &["production"], json!({ "environment": "production" }))]
#[case::a_time_of_nothing(refusals::<BackupTest>, &["production", "--at", "7"], json!({ "environment": "production", "source": { "instant": { "at": "7" } } }))]
#[case::a_timeline_without_a_time(refusals::<BackupRestore>, &["production", "main", "--timeline", "2"], json!({ "environment": "production", "data": "main", "timeline": 2 }))]
fn a_choice_lacks_nothing_it_needs(#[case] refused: fn(&[&str], Value) -> (Option<ErrorKind>, bool), #[case] words: &[&str], #[case] arguments: Value) {
    assert_eq!(refused(words, arguments), (Some(ErrorKind::MissingRequiredArgument), true), "{words:?}");
}
