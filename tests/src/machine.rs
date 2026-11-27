use rstest::rstest;
use zirbana_planner::docker::access::RELEASE;
use zirbana_planner::machine::{Held, Login, Step, baseline};

#[rstest]
#[case::a_bare_machine_reached_as_a_user_takes_every_step_in_order(None, Login::Ungrouped, false, vec![Step::Docker, Step::Group, Step::Git])]
#[case::root_joins_no_group(None, Login::Root, false, vec![Step::Docker, Step::Git])]
#[case::docker_at_the_pin_with_its_user_grouped_and_git_needs_nothing(Some(RELEASE.to_string()), Login::Grouped, true, vec![])]
#[case::a_release_that_reads_as_no_version_is_installed_over(Some("dev".to_owned()), Login::Grouped, true, vec![Step::Docker])]
#[case::a_prerelease_of_the_pin_is_older_than_it(Some(format!("{RELEASE}-rc.1")), Login::Grouped, true, vec![Step::Docker])]
#[case::a_newer_release_stays(Some(format!("{}.0.0", RELEASE.major + 1)), Login::Root, true, vec![])]
fn a_machine_takes_each_step_its_baseline_lacks(#[case] docker: Option<String>, #[case] login: Login, #[case] git: bool, #[case] want: Vec<Step>) {
    let held = Held { docker, login, git };
    assert_eq!(baseline(&held), want, "{held:?}");
}
