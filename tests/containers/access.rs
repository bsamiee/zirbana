use core::{assert_matches, iter};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use zirbana_docker::access::{Account, RELEASE, installing, login, regrouped};
use zirbana_docker::GroupRefusal;
use zirbana_document::error::Refusal;

// --- [CONSTANTS] -----------------------------------------------------------------------

const GROUPS: &str = "root:x:0:\nsudo:x:27:zirbana-trial\ndocker-users:x:990:zirbana\ndocker:x:989:ann,zirbana-trial,bob\nzirbana-trial:x:1000:\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn account(name: &str, uid: u32) -> Result<Account, Refusal> { Ok(Account { name: name.parse()?, uid }) }

// --- [LOGINS]

#[rstest]
#[case::uid_differs_from_another_accounts_gid(1000, Some("zirbana-trial"))]
#[case::no_entry(1004, None)]
#[case::a_name_a_shell_line_cannot_hold(1003, None)]
#[case::valid_entry_after_an_unusable_entry(1005, Some("reader"))]
fn passwd_uid_selects_a_usable_account(#[case] uid: u32, #[case] named: Option<&str>) -> Result<(), Refusal> {
    const PASSWD: &str = concat!(
        "root:x:0:0:root:/root:/bin/bash\n",
        "ann:x:1002:1000::/home/ann:/bin/sh\n",
        "zirbana-trial:x:1000:1000:Trial,,,:/home/zirbana-trial:/bin/bash\n",
        "zir\0bana:x:1003:1003::/home/zirbana:/bin/sh\n",
        "zir\0bana:x:1005:1005::/nonexistent:/bin/sh\n",
        "reader:x:1005:1005::/home/reader:/bin/sh\n",
    );
    let want = named.map(|name| account(name, uid)).transpose()?;
    assert_eq!(login(PASSWD, uid), want, "UID {uid} in passwd(5)");
    Ok(())
}

// --- [INSTALL]

#[rstest]
#[case::root_without_a_terminal("root", 0, false, &[], None)]
#[case::a_user_at_a_terminal("zirbana-trial", 1000, true, &["sudo"], Some(["usermod", "-aG", "docker", "zirbana-trial"]))]
#[case::a_user_without_a_terminal("zirbana-trial", 1000, false, &["sudo", "-n"], Some(["usermod", "-aG", "docker", "zirbana-trial"]))]
fn the_install_runs_at_the_catalog_release_with_the_accounts_privilege_and_terminal(
    #[case] name: &str,
    #[case] uid: u32,
    #[case] terminal: bool,
    #[case] prefix: &[&str],
    #[case] membership: Option<[&str; 4]>,
) -> Result<(), Refusal> {
    let script = "/tmp/trial installation/install.sh";
    let release = RELEASE.to_string();
    let ran = installing(Path::new(script), &account(name, uid)?, terminal);
    let steps = iter::once(["sh", script, "--version", release.as_str()]).chain(membership);
    let want = steps.map(|step| prefix.iter().copied().chain(step).map(OsString::from).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(ran.into_iter().map(Vec::from).collect::<Vec<_>>(), want, "{name} of id {uid} with a terminal: {terminal}");
    Ok(())
}

// --- [GROUP]

#[test]
fn a_listed_user_whose_process_lacks_the_group_runs_again_under_sg_with_each_word_and_its_own_path_whole() -> io::Result<()> {
    let path = "/usr/bin:/bin:/opt/trial tools:/opt/a'path";
    let words = [b"it's".as_slice(), b"two words", b"line\nbreak", b"", b"$HOME", b"`id`", b"a\\b", b"*", b"\xFF\x01\x7F"];
    let invocation = iter::chain([b"/bin/sh".as_slice(), b"-c", br#"printf '%s\0' "$PATH" "${ZIRBANA_RERUN-unset}" "$@""#, b"sh"], words).map(OsStr::from_bytes);
    let trial = account("zirbana-trial", 1000).map_err(io::Error::other)?;
    let rerun = regrouped(GROUPS, &trial, &[1000, 27], Some(OsStr::new(path)), invocation).map_err(io::Error::other)?;
    let arguments = rerun.get_args().map(OsStr::to_owned).collect::<Vec<_>>();
    let [group, flag, handed] = <[OsString; 3]>::try_from(arguments).map_err(|arguments| io::Error::other(format!("`sg` takes {} words", arguments.len())))?;
    let carried = rerun.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let printed = Command::new("/bin/sh").arg("-c").arg(&handed).env_clear().env("PATH", "/var/empty").envs(carried).output()?;
    let want = iter::chain([path.as_bytes(), b"unset"], words).flat_map(|word| [word, b"\0"]).flatten().copied().collect::<Vec<_>>();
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
    assert_matches!(again, Err(GroupRefusal::Grouped), "group `docker` is 989 in `/etc/group`, and the process holds 989");
    Ok(())
}

#[test]
fn a_user_listed_only_in_a_group_whose_name_starts_with_docker_is_unlisted() -> Result<(), Refusal> {
    let again = regrouped(GROUPS, &account("zirbana", 1001)?, &[1001], None, ["/usr/local/bin/zirbana", "apply"]);
    assert_matches!(again, Err(GroupRefusal::Unlisted { user }) if user == "zirbana", "`docker-users` lists `zirbana`, and `docker` does not");
    Ok(())
}
