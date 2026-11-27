use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rstest::rstest;
use zirbana_document::Scope;
use zirbana_planner::machine::{Held, Step, baseline};
use zirbana_planner::plan::{Install, installed};
use zirbana_planner::supervisor::{Act, Change, tend, timer};
use zirbana_types::Os;

fn held(docker: Option<&str>, root: bool, grouped: bool, git: bool) -> Held { Held { docker: docker.map(str::to_owned), root, grouped, git } }

#[rstest]
#[case::fresh_as_root(held(None, true, false, false), vec![Step::Docker, Step::Git])]
#[case::fresh_as_a_sudo_user(held(None, false, false, false), vec![Step::Docker, Step::Group, Step::Git])]
#[case::at_the_pin_grouped_with_git(held(Some("29.10.1"), false, true, true), vec![])]
#[case::at_the_pin_as_root_in_no_group(held(Some("29.10.1"), true, false, true), vec![])]
#[case::at_the_pin_with_its_user_outside_the_group(held(Some("29.10.1"), false, false, true), vec![Step::Group])]
#[case::at_the_pin_with_no_git(held(Some("29.10.1"), true, false, false), vec![Step::Git])]
#[case::an_older_minor(held(Some("29.5.2"), true, false, true), vec![Step::Docker])]
#[case::an_older_patch(held(Some("29.10.0"), true, false, true), vec![Step::Docker])]
#[case::a_newer_release_stays(held(Some("29.11.0"), true, false, true), vec![])]
#[case::a_newer_major_stays(held(Some("30.0.0"), true, false, true), vec![])]
#[case::a_release_of_no_version(held(Some("29.10"), true, false, true), vec![Step::Docker])]
fn a_machine_takes_each_step_its_baseline_lacks(#[case] held: Held, #[case] want: Vec<Step>) {
    assert_eq!(baseline(&held), want, "DESIGN 07.2, [203]: {held:?}");
}

#[test]
fn a_machine_installs_its_own_copy_and_a_system_timer_that_runs_it() -> std::io::Result<()> {
    let home = Path::new("/home/dev");
    let files = timer(Os::Linux, Scope::System, home, "1.4.2")?;
    let name = "zirbana.tend.44fc6530d01d";
    let service = "[Service]\nType=oneshot\nExecStart=/var/lib/zirbana/engine/1.4.2/zirbana tend --system\nNice=1\nIOSchedulingClass=idle\n";
    let golden = BTreeMap::from([
        (PathBuf::from(format!("/etc/systemd/system/{name}.service")), service.as_bytes().to_vec()),
        (PathBuf::from(format!("/etc/systemd/system/{name}.timer")), b"[Timer]\nOnCalendar=*:0/15\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n".to_vec()),
    ]);
    assert_eq!(files, golden, "DESIGN [251], [489], [514]: a system timer every 15 minutes at low priority, running the copy under /var/lib/zirbana");
    let install = installed("1.4.2", true, Scope::System, tend(Scope::System, home), files.clone(), &BTreeMap::new(), Some(false));
    let want = Install { version: "1.4.2".to_owned(), differs: true, timer: Change { name: name.to_owned(), scope: Scope::System, act: Act::Load(files), upload: None, ready: None } };
    assert_eq!(install, want, "DESIGN [488]: a machine with neither writes the copy and loads the timer under system scope");
    Ok(())
}
