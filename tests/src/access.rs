use core::num::ParseIntError;
use core::{assert_matches, iter};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use zirbana_planner::PlanError;
use zirbana_planner::docker::access::{Account, installing, login, regrouped};
use zirbana_types::Refusal;

// --- [CONSTANTS] -----------------------------------------------------------------------

const GROUPS: &str = "root:x:0:\nsudo:x:27:zirbana-trial\ndocker-users:x:990:zirbana\ndocker:x:989:ann,zirbana-trial,bob\nzirbana-trial:x:1000:\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn account(name: &str, uid: u32) -> Result<Account, Refusal> { Ok(Account { name: name.parse()?, uid }) }

// --- [LOGINS]

#[rstest]
#[case::third_field_and_not_the_group_s(1000, Some("zirbana-trial"))]
#[case::no_entry(1004, None)]
#[case::a_name_a_shell_line_cannot_hold(1003, None)]
fn a_user_id_names_the_login_whose_third_field_it_is_where_that_name_is_one_a_user_holds(#[case] uid: u32, #[case] named: Option<&str>) -> Result<(), Refusal> {
    const PASSWD: &str =
        "root:x:0:0:root:/root:/bin/bash\nann:x:1002:1000::/home/ann:/bin/sh\nzirbana-trial:x:1000:1000:Trial,,,:/home/zirbana-trial:/bin/bash\nzir\0bana:x:1003:1003::/home/zirbana:/bin/sh\n";
    let want = named.map(|name| account(name, uid)).transpose()?;
    assert_eq!(login(PASSWD, uid), want, "`ann` holds 1000 as its group id, passwd(5)'s fourth field, and id 1003 is named `zir\\0bana`");
    Ok(())
}

// --- [INSTALL]

#[rstest]
#[case::root_without_a_terminal("root", 0, false, vec![vec!["sh", "/tmp/zirbana-trial/install.sh", "--version", "29.10.1"]])]
#[case::a_user_at_a_terminal("zirbana-trial", 1000, true, vec![
    vec!["sudo", "sh", "/tmp/zirbana-trial/install.sh", "--version", "29.10.1"],
    vec!["sudo", "usermod", "-aG", "docker", "zirbana-trial"],
])]
#[case::a_user_without_a_terminal("zirbana-trial", 1000, false, vec![
    vec!["sudo", "-n", "sh", "/tmp/zirbana-trial/install.sh", "--version", "29.10.1"],
    vec!["sudo", "-n", "usermod", "-aG", "docker", "zirbana-trial"],
])]
fn the_script_runs_at_the_pinned_release_and_a_login_other_than_id_0_joins_docker_under_sudo(
    #[case] name: &str,
    #[case] uid: u32,
    #[case] terminal: bool,
    #[case] steps: Vec<Vec<&str>>,
) -> Result<(), Refusal> {
    let ran = installing(Path::new("/tmp/zirbana-trial/install.sh"), &account(name, uid)?, terminal);
    let want = steps.iter().map(|step| step.iter().map(OsString::from).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(ran.into_iter().map(Vec::from).collect::<Vec<_>>(), want, "{name} of id {uid} with a terminal: {terminal}");
    Ok(())
}

// --- [GROUP]

#[test]
fn a_listed_user_whose_process_lacks_the_group_runs_again_under_sg_with_each_word_and_its_own_path_whole() -> io::Result<()> {
    let words: [&[u8]; 9] = [b"it's", b"two words", b"line\nbreak", b"", b"$HOME", b"`id`", b"a\\b", b"*", b"\xFF\x01\x7F"];
    let invocation = iter::chain([b"/bin/sh".as_slice(), b"-c", br#"printf '%s\0' "$PATH" "${ZIRBANA_RERUN-unset}" "$@""#, b"sh"], words).map(OsStr::from_bytes);
    let trial = account("zirbana-trial", 1000).map_err(io::Error::other)?;
    let rerun = regrouped(GROUPS, &trial, &[1000, 27], Some(OsStr::new("/usr/bin:/bin")), invocation).map_err(io::Error::other)?;
    let arguments = rerun.get_args().map(OsStr::to_owned).collect::<Vec<_>>();
    let [group, flag, handed] = <[OsString; 3]>::try_from(arguments).map_err(|arguments| io::Error::other(format!("`sg` takes {} words", arguments.len())))?;
    let carried = rerun.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let printed = Command::new("/bin/sh").arg("-c").arg(&handed).env_clear().env("PATH", "/var/empty").envs(carried).output()?;
    let want = iter::chain([b"/usr/bin:/bin".as_slice(), b"unset"], words).flat_map(|word| [word, b"\0"]).flatten().copied().collect::<Vec<_>>();
    assert_eq!(
        ((rerun.get_program(), group.as_os_str(), flag.as_os_str()), printed.status.code(), printed.stdout),
        ((OsStr::new("sg"), OsStr::new("docker"), OsStr::new("-c")), Some(0), want),
        "`/bin/sh -c {handed:?}` under a login shell whose start set `PATH=/var/empty`"
    );
    Ok(())
}

#[test]
fn a_process_already_holding_docker_s_id_is_refused_and_never_run_again() -> Result<(), Refusal> {
    let again = regrouped(GROUPS, &account("zirbana-trial", 1000)?, &[1000, 27, 989], None, ["/usr/local/bin/zirbana", "apply"]);
    assert_matches!(again, Err(PlanError::Grouped), "group `docker` is 989 in `/etc/group`, and the process holds 989");
    Ok(())
}

#[test]
fn a_user_listed_only_in_a_group_whose_name_starts_with_docker_is_unlisted() -> Result<(), Refusal> {
    let again = regrouped(GROUPS, &account("zirbana", 1001)?, &[1001], None, ["/usr/local/bin/zirbana", "apply"]);
    assert_matches!(again, Err(PlanError::Unlisted { user }) if user == "zirbana", "`docker-users` lists `zirbana`, and `docker` does not");
    Ok(())
}

#[test]
fn a_docker_group_id_that_is_no_number_is_refused() -> Result<(), Refusal> {
    let again = regrouped("docker:x:9x9:zirbana-trial\n", &account("zirbana-trial", 1000)?, &[1000], None, ["zirbana"]);
    assert_matches!(again, Err(PlanError::Group(ParseIntError { .. })), "`/etc/group` naming group `docker` by `9x9`");
    Ok(())
}
