use rstest::rstest;
use zirbana_docker::{Provision, RELEASE};
use zirbana_machine::{Held, Installed, Login, Step, baseline};

#[rstest]
#[case::a_bare_machine_reached_as_a_user_takes_every_step_in_order(None, Login::Ungrouped, false, vec![Step::Docker(Provision::Install), Step::Docker(Provision::Join), Step::Git])]
#[case::root_joins_no_group(None, Login::Root, false, vec![Step::Docker(Provision::Install), Step::Git])]
#[case::docker_running_at_the_pin_with_its_user_grouped_and_git_needs_nothing(Some((RELEASE.to_string(), true)), Login::Grouped, true, vec![])]
#[case::docker_stopped_at_the_pin_is_started(Some((RELEASE.to_string(), false)), Login::Grouped, true, vec![Step::Docker(Provision::Start)])]
#[case::docker_stopped_below_the_pin_is_installed_over_alone(Some(("27.5.1".to_owned(), false)), Login::Grouped, true, vec![Step::Docker(Provision::Install)])]
#[case::a_release_that_reads_as_no_version_is_installed_over(Some(("dev".to_owned(), true)), Login::Grouped, true, vec![Step::Docker(Provision::Install)])]
#[case::a_prerelease_of_the_pin_is_older_than_it(Some((format!("{RELEASE}-rc.1"), true)), Login::Grouped, true, vec![Step::Docker(Provision::Install)])]
#[case::a_newer_release_stays(Some((format!("{}.0.0", RELEASE.major + 1), true)), Login::Root, true, vec![])]
fn a_machine_takes_each_step_its_baseline_lacks(#[case] docker: Option<(String, bool)>, #[case] login: Login, #[case] git: bool, #[case] want: Vec<Step>) {
    let held = Held { docker: docker.map(|(release, running)| Installed { release, running }), login, git };
    assert_eq!(baseline(&held), want, "{held:?}");
}
