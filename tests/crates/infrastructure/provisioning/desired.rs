use std::collections::BTreeSet;

use rstest::rstest;
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{Action, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};

use crate::{TestResources, Work};

// --- [VALUES] --------------------------------------------------------------------------

const DECLARED: Work = Work { .. };
const FORMER: Work = Work { seconds: 2, .. };

// --- [FIXTURES] ------------------------------------------------------------------------

fn fields<const COUNT: usize>(names: [&str; COUNT]) -> BTreeSet<String> { names.map(str::to_owned).into() }
fn disk(management: Management) -> Desired<TestResources<String, Work>> { Desired { address: "disk/data".to_owned(), management, work: DECLARED, .. } }
fn open(work: Work) -> Record<TestResources<String, Work>> { Record { latest: Some(Request::new(Action::Create, work)), .. } }

fn completed(work: Work) -> Record<TestResources<String, Work>> {
    let mut record = open(work);
    record.complete(Outputs::default());
    record
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::is_ordered_at_a_supplier(Management::Supplied(Action::Create), ObservedState::Current, Action::Create, Reason::Missing)]
#[case::is_read_at_a_supplier(Management::Supplied(Action::Read), ObservedState::Current, Action::Read, Reason::Unrecorded)]
#[case::is_created_in_its_place(Management::Placed(Action::Create), ObservedState::Absent, Action::Create, Reason::Missing)]
#[case::is_taken_over_in_its_place(Management::Placed(Action::Create), ObservedState::Current, Action::Update, Reason::Unrecorded)]
fn an_object_without_a_record(#[case] management: Management, #[case] observed: ObservedState, #[case] action: Action, #[case] reason: Reason) {
    let change = disk(management).change(None, Some(&observed));
    assert_eq!((change.action, change.reason, change.recorded), (action, reason, true));
}

#[rstest]
#[case::is_made_again_once_it_is_gone(Management::Supplied(Action::Create), DECLARED, Some(ObservedState::Absent), Action::Create, Reason::Missing)]
#[case::follows_its_declaration_first(Management::Supplied(Action::Create), FORMER, Some(fields(["owner"]).into()), Action::Update, Reason::Declared(fields(["seconds"])))]
#[case::goes_back_to_its_declaration(Management::Placed(Action::Create), DECLARED, Some(fields(["owner"]).into()), Action::Update, Reason::Drifted(fields(["owner"])))]
#[case::of_somebody_else_is_only_read(Management::Supplied(Action::Read), FORMER, Some(ObservedState::Current), Action::Read, Reason::Declared(fields(["seconds"])))]
#[case::is_kept_at_a_supplier(Management::Supplied(Action::Create), DECLARED, Some(ObservedState::Current), Action::Keep, Reason::Standing)]
#[case::is_requested_again_where_nobody_looked(Management::Supplied(Action::Create), DECLARED, None, Action::Update, Reason::Drifted(fields(["disk/data"])))]
#[case::is_checked_in_its_place(Management::Placed(Action::Create), DECLARED, None, Action::Check, Reason::Standing)]
fn an_object_with_a_record(#[case] management: Management, #[case] former: Work, #[case] observed: Option<ObservedState>, #[case] action: Action, #[case] reason: Reason) {
    let change = disk(management).change(Some(&completed(former)), observed.as_ref());
    assert_eq!((change.action, change.reason), (action, reason), "{observed:?}");
}

#[rstest]
#[case::with_the_declared_work(Desired::placed, DECLARED)]
#[case::with_its_own_work_where_each_check_is_recorded(Desired::recorded, FORMER)]
fn an_open_request_goes_on(#[case] declared: fn(String, Work) -> Desired<TestResources<String, Work>>, #[case] work: Work) {
    let change = declared("disk/data".to_owned(), DECLARED).change(Some(&open(FORMER)), Some(&ObservedState::Current));
    assert_eq!((change.action, change.reason, change.work), (Action::Create, Reason::Unfinished, work));
}

#[test]
fn a_step_leaves_the_record_of_its_address_alone() {
    let change = disk(Management::Performed(Action::Check, Reason::Standing)).change(Some(&open(FORMER)), None);
    assert_eq!((change.action, change.reason, change.recorded, change.basis), (Action::Check, Reason::Standing, false, None));
}
