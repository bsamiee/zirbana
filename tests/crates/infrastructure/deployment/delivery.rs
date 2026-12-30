use core::num::NonZero;
use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::PullRequest;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::releases::delivery::preview::Preview;
use zirbana_deployment::releases::delivery::{Phase, Pull, ReleaseState};
use zirbana_deployment::releases::{self, Unfinished};
use zirbana_deployment::state::{DeploymentIdentity, Snapshot};
use zirbana_provisioning::graph::Wait;
use zirbana_state::records::{Fingerprint, Revision};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: NonZero<u64> = NonZero::new(1_296_269).unwrap();

const NUMBER: NonZero<u64> = NonZero::new(7).unwrap();

const COMMIT: &str = "7638417db6d59f3c431d3e1f261cc637155684cd";

const FORMER: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

const OPENED: Timestamp = Timestamp::constant(1_795_592_607, 0);

// --- [FIXTURES] ------------------------------------------------------------------------

fn request(state: &str, base: &str, origin: Option<u64>) -> Outcome<PullRequest> {
    let revision = |branch: &str, repository: Option<u64>| json!({ "ref": branch, "sha": COMMIT, "repo": repository.map(|id| json!({ "id": id })) });
    let request = json!({ "merged": false, "state": state, "created_at": OPENED, "base": revision(base, Some(REPOSITORY.get())), "head": revision("topic", origin) });
    Ok(read(request.to_string().as_bytes())?)
}

fn app(name: Name) -> Address { Segment::App(name).into() }

fn everything() -> Address { Segment::Release.into() }

fn released(state: &mut Snapshot, source: &str, holder: Address, restores: Option<Uuid>) -> Outcome<Uuid> {
    let (revision, covered) = (Revision::new(Timestamp::now()), BTreeSet::from([holder]));
    let source = Some(Commit { repository: REPOSITORY, id: source.parse()? });
    state.releases.begin(&DeploymentIdentity { revision, fingerprint: Fingerprint::of(&revision.id)?, source, restores, .. }, &covered)?;
    Ok(state.commit_release(&covered)?.revision.id)
}

const fn waiting() -> Unfinished { Unfinished::Pending(DeploymentError::Unresolved("the answer of a person")) }

fn withheld(needs: impl IntoIterator<Item = Address>) -> Unfinished { Unfinished::Withheld(needs.into_iter().map(|address| (address.into(), Wait::End)).collect()) }

fn policy() -> Outcome<(Name, Duration)> { Ok((Name::try_new("staging")?, "7d".parse()?)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::last_second(SignedDuration::from_secs(604_799), true)]
#[case::end_of_its_lifetime(SignedDuration::from_secs(604_800), false)]
fn a_pull_request_is_previewed_at_its_head_for_a_lifetime_that_starts_when_it_opens(#[case] age: SignedDuration, #[case] is_previewed: bool) -> Outcome {
    let policy = policy()?;
    let preview = Preview { source: Commit { repository: REPOSITORY, id: COMMIT.parse()? }, pull: NUMBER, expires: OPENED + SignedDuration::from_hours(7 * 24) };
    let expected = [Pull::Retire, Pull::Stage(&policy.0, preview)][usize::from(is_previewed)];
    assert_eq!(Pull::of(NUMBER, &request("open", "main", Some(REPOSITORY.get()))?, REPOSITORY, "main", Some(&policy), OPENED + age)?, expected, "{age:?} after it was opened");
    Ok(())
}

#[rstest]
#[case::fork("open", "main", Some(1), true, Pull::Unserved)]
#[case::repository_that_is_gone("open", "main", None, true, Pull::Unserved)]
#[case::no_template("open", "main", Some(REPOSITORY.get()), false, Pull::Unserved)]
#[case::another_base("open", "next", Some(REPOSITORY.get()), true, Pull::Retire)]
#[case::closed("closed", "main", Some(REPOSITORY.get()), true, Pull::Retire)]
#[case::closed_without_a_template("closed", "main", Some(REPOSITORY.get()), false, Pull::Retire)]
fn a_pull_request_outside_the_policy_gets_no_preview_and_one_that_left_it_loses_its_own(
    #[case] state: &str,
    #[case] base: &str,
    #[case] origin: Option<u64>,
    #[case] has_policy: bool,
    #[case] expected: Pull<'static>,
) -> Outcome {
    let policy = policy()?;
    let policy = has_policy.then_some(&policy);
    assert_eq!(Pull::of(NUMBER, &request(state, base, origin)?, REPOSITORY, "main", policy, OPENED)?, expected);
    Ok(())
}

#[rstest]
#[case::complete(vec![], None, |phase: &Phase| *phase == Phase::Succeeded(None))]
#[case::a_person(vec![("shop", withheld([app(literal!(Name, "web"))])), ("web", waiting())], None, |phase: &Phase| matches!(phase, Phase::Waiting(reason) if reason.starts_with("app:web")))]
#[case::a_restore(vec![("shop", withheld([app(literal!(Name, "web"))]))], None, |phase: &Phase| matches!(phase, Phase::Waiting(_)))]
#[case::stopped(vec![("shop", withheld([])), ("web", waiting())], None, |phase: &Phase| matches!(phase, Phase::Failed(_)))]
#[case::cancelled(vec![("web", waiting())], Some(DeploymentError::Unresolved("the run")), |phase: &Phase| matches!(phase, Phase::Failed(_)))]
fn a_release_goes_on_after_its_job_only_when_nothing_in_it_failed_or_stopped(
    #[case] unfinished: Vec<(&str, Unfinished)>,
    #[case] failure: Option<DeploymentError>,
    #[case] is_expected: fn(&Phase) -> bool,
) -> Outcome {
    let unfinished = unfinished.into_iter().map(|(name, unfinished)| Ok((app(Name::try_new(name)?), unfinished))).collect::<Outcome<_>>()?;
    let phase = Phase::of(&releases::Outcome { unfinished, failures: failure.into_iter().collect(), ..releases::Outcome::default() }, None);
    assert!(is_expected(&phase), "{phase:?}");
    Ok(())
}

#[rstest]
#[case::nothing_came_after_it(vec![], true)]
#[case::one_app_went_back(vec![(app(literal!(Name, "web")), true)], false)]
#[case::the_whole_environment_went_back(vec![(everything(), true)], false)]
#[case::the_app_that_went_back_was_released_again(vec![(app(literal!(Name, "web")), true), (app(literal!(Name, "web")), false)], true)]
fn a_release_counts_as_tested_until_its_environment_takes_some_of_it_back(#[case] later: Vec<(Address, bool)>, #[case] is_tested: bool) -> Outcome {
    let mut state = Snapshot::default();
    let former = released(&mut state, FORMER, everything(), None)?;
    let tested = released(&mut state, COMMIT, everything(), None)?;
    for (holder, goes_back) in later {
        let (source, restores) = if goes_back { (FORMER, Some(former)) } else { (COMMIT, None) };
        released(&mut state, source, holder, restores)?;
    }
    let commit = Commit { repository: REPOSITORY, id: COMMIT.parse()? };
    assert_eq!([Some(tested), None].map(|release| state.releases.has_tested(commit, release)), [is_tested; 2], "asked for its release and for its commit alone");
    Ok(())
}

#[rstest]
#[case::completed_after_its_job_died(Phase::Interrupted, ReleaseState::Serving(None), Some(Phase::Succeeded(None)))]
#[case::completed_and_replaced_since(Phase::Interrupted, ReleaseState::Replaced, Some(Phase::Retired))]
#[case::taken_back_by_a_person(Phase::Succeeded(None), ReleaseState::Replaced, Some(Phase::Retired))]
#[case::went_back_by_itself(Phase::Waiting("a person".to_owned()), ReleaseState::Returned("web".to_owned()), Some(Phase::Failed("web".to_owned())))]
#[case::removed_while_it_waited(Phase::Waiting("a person".to_owned()), ReleaseState::Absent, Some(Phase::Interrupted))]
#[case::serves_while_a_push_updates_its_preview(Phase::Succeeded(None), ReleaseState::Absent, None)]
#[case::still_waits(Phase::Waiting("a person".to_owned()), ReleaseState::Open, None)]
#[case::failed_and_left(Phase::Failed("web".to_owned()), ReleaseState::Absent, None)]
fn a_delivery_follows_what_became_of_its_release(#[case] recorded: Phase, #[case] release: ReleaseState, #[case] corrected: Option<Phase>) {
    assert_eq!(recorded.corrected(&release), corrected, "{recorded:?}");
}
