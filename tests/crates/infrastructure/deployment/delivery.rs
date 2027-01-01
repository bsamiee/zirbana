use core::num::NonZero;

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
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::releases::delivery::preview::Preview;
use zirbana_deployment::releases::delivery::{Phase, Pull, ReleaseState};
use zirbana_deployment::releases::{self, Unfinished};
use zirbana_deployment::state::{DeploymentIdentity, Snapshot};
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_provisioning::errors::Pending;
use zirbana_provisioning::graph::Wait;

use crate::environments::{deploy, identity};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: NonZero<u64> = NonZero::new(1_296_269).unwrap();
const NUMBER: NonZero<u64> = NonZero::new(7).unwrap();
const COMMIT: &str = "7638417db6d59f3c431d3e1f261cc637155684cd";
const FORMER: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const OPENED: Timestamp = Timestamp::constant(1_795_592_607, 0);

// --- [FIXTURES] ------------------------------------------------------------------------

fn request(state: &str, base: &str, origin: Option<u64>) -> Outcome<PullRequest> {
    let revision = |branch: &str, repository: Option<u64>| json!({ "ref": branch, "sha": COMMIT, "repo": repository.map(|id| json!({ "id": id })) });
    let closed = (state == "closed").then_some(OPENED);
    let request = json!({ "number": NUMBER, "state": state, "created_at": OPENED, "closed_at": closed, "base": revision(base, Some(REPOSITORY.get())), "head": revision("topic", origin) });
    Ok(read(request.to_string().as_bytes())?)
}

fn app(name: Name) -> Address { Segment::App(name).into() }
fn waiting() -> Unfinished { Unfinished::Failed(DeploymentError::reported(FailureClass::Unavailable, Pending::Awaiting("the answer of a person".to_owned()))) }
fn withheld(needs: impl IntoIterator<Item = Address>) -> Unfinished { Unfinished::Withheld(needs.into_iter().map(|address| (address.into(), Wait::End)).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::is_previewed_at_its_head("open", "main", Some(REPOSITORY.get()), 604_799, true, None)]
#[case::outlives_its_preview("open", "main", Some(REPOSITORY.get()), 604_800, true, Some(Pull::Retire))]
#[case::comes_from_a_fork("open", "main", Some(1), 0, true, Some(Pull::Unserved))]
#[case::comes_from_a_repository_that_is_gone("open", "main", None, 0, true, Some(Pull::Unserved))]
#[case::finds_no_template("open", "main", Some(REPOSITORY.get()), 0, false, Some(Pull::Unserved))]
#[case::goes_to_another_base("open", "next", Some(REPOSITORY.get()), 0, true, Some(Pull::Retire))]
#[case::is_closed("closed", "main", Some(REPOSITORY.get()), 0, true, Some(Pull::Retire))]
#[case::is_closed_without_a_template("closed", "main", Some(REPOSITORY.get()), 0, false, Some(Pull::Retire))]
fn a_pull_request(#[case] state: &str, #[case] base: &str, #[case] origin: Option<u64>, #[case] seconds: i64, #[case] has_policy: bool, #[case] decided: Option<Pull<'static>>) -> Outcome {
    let policy = ("staging".parse::<Name>()?, "7d".parse::<Duration>()?);
    let preview = Preview { source: Commit { repository: REPOSITORY, id: COMMIT.parse()? }, pull: NUMBER, expires: OPENED + SignedDuration::from_hours(7 * 24) };
    let now = OPENED + SignedDuration::from_secs(seconds);
    let pull = Pull::of(&request(state, base, origin)?, REPOSITORY, "main", has_policy.then_some(&policy), now)?;
    assert_eq!(pull, decided.unwrap_or(Pull::Stage(&policy.0, preview)));
    Ok(())
}

#[rstest]
#[case::complete(vec![], None, |phase: &Phase| *phase == Phase::Succeeded(None))]
#[case::a_person(vec![("shop", withheld([app(literal!(Name, "web"))])), ("web", waiting())], None, |phase: &Phase| matches!(phase, Phase::Waiting(reason) if reason.starts_with("app:web")))]
#[case::a_restore(vec![("shop", withheld([app(literal!(Name, "web"))]))], None, |phase: &Phase| matches!(phase, Phase::Waiting(_)))]
#[case::stopped(vec![("shop", withheld([])), ("web", waiting())], None, |phase: &Phase| matches!(phase, Phase::Failed(_)))]
#[case::cancelled(vec![("web", waiting())], Some(DeploymentError::unresolved("the run")), |phase: &Phase| matches!(phase, Phase::Failed(_)))]
fn a_release_goes_on_after_its_job_only_when_nothing_in_it_failed_or_stopped(
    #[case] unfinished: Vec<(&str, Unfinished)>,
    #[case] failure: Option<DeploymentError>,
    #[case] is_expected: fn(&Phase) -> bool,
) -> Outcome {
    let unfinished = unfinished.into_iter().map(|(name, unfinished)| Ok((app(name.parse()?), unfinished))).collect::<Outcome<_>>()?;
    let phase = Phase::of(&releases::Outcome { unfinished, failures: failure.into_iter().collect(), ..releases::Outcome::default() }, None);
    assert!(is_expected(&phase), "{phase:?}");
    Ok(())
}

#[rstest]
#[case::nothing_came_after_it(&[], true)]
#[case::one_app_went_back(&[(Some("app:web"), FORMER)], false)]
#[case::the_whole_environment_went_back(&[(None, FORMER)], false)]
#[case::the_app_that_went_back_was_released_again(&[(Some("app:web"), FORMER), (Some("app:web"), COMMIT)], true)]
fn a_release_counts_as_tested_until_its_environment_takes_some_of_it_back(#[case] later: &[(Option<&str>, &str)], #[case] is_tested: bool) -> Outcome {
    let (mut state, tested) = (Snapshot::default(), Commit { repository: REPOSITORY, id: COMMIT.parse()? });
    for (&(app, commit), number) in [(None, FORMER), (None, COMMIT)].iter().chain(later).zip(1..) {
        let covers = app.into_iter().map(str::parse).collect::<Result<Apps, _>>()?;
        let restores = (number > 2 && commit == FORMER).then_some(Uuid::from_u128(1));
        let release = DeploymentIdentity { source: Some(Commit { repository: REPOSITORY, id: commit.parse()? }), restores, ..identity(number)? };
        deploy(&mut state, &release, &covers, [])?;
    }
    assert_eq!([Some(Uuid::from_u128(2)), None].map(|release| state.releases.has_tested(tested, release)), [is_tested; 2], "asked for its release and for its commit alone");
    Ok(())
}

#[rstest]
#[case::completed_after_its_job_died(Phase::Interrupted, ReleaseState::Serving(None), Some(Phase::Succeeded(None)))]
#[case::completed_and_replaced_since(Phase::Interrupted, ReleaseState::Replaced, Some(Phase::Retired))]
#[case::taken_back_by_a_person(Phase::Succeeded(None), ReleaseState::Replaced, Some(Phase::Retired))]
#[case::went_back_by_itself(Phase::Waiting("a person".to_owned()), ReleaseState::Returned("web".to_owned()), Some(Phase::Failed("web".to_owned())))]
#[case::went_back_after_it_served(Phase::Succeeded(None), ReleaseState::Returned("web".to_owned()), Some(Phase::Retired))]
#[case::removed_while_it_waited(Phase::Waiting("a person".to_owned()), ReleaseState::Absent, Some(Phase::Interrupted))]
#[case::serves_while_a_push_updates_its_preview(Phase::Succeeded(None), ReleaseState::Absent, None)]
#[case::still_waits(Phase::Waiting("a person".to_owned()), ReleaseState::Open, None)]
#[case::failed_and_left(Phase::Failed("web".to_owned()), ReleaseState::Absent, None)]
fn a_delivery_follows_what_became_of_its_release(#[case] recorded: Phase, #[case] release: ReleaseState, #[case] corrected: Option<Phase>) {
    assert_eq!(recorded.corrected(&release), corrected.unwrap_or_else(|| recorded.clone()), "{recorded:?}");
}
