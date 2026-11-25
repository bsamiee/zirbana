//! The pure half of reaching Docker on this computer: the socket by system, an older daemon's refusal told apart from every other, the user a
//! process runs as, the two steps of Docker's install script on Linux, and the engine run again under `sg docker`, with no socket opened, no file
//! read, and no command run but the POSIX shell that reads `sg`'s line.
//!
//! Written from `DESIGN.md` section 07.1, decisions [200], [203], [204], [396], [417], and [418] of its section 16, `research/docker-access.md`
//! section 03, and the picks of `research/phase-05-plan.md` sections 04.1 and 04.5. The interface these tests call, in `zirbana_planner::access`:
//! - `endpoint(os: Os, folder: &Path) -> PathBuf`: the socket of this computer's Docker, `folder` being the engine's own
//! - `outdated(status: u16, message: &str) -> bool`: whether Docker's refusal is the one of a daemon older than the API version the engine names
//! - `user(passwd: &str, uid: u32) -> Option<&str>`: the name `/etc/passwd`, given as its text, holds for a user id
//! - `installing(script: &Path, user: &str, terminal: bool) -> [Vec<&OsStr>; 2]`: the arguments of `sudo` for each step of the install
//! - `regrouped(groups: &str, user: &str, held: &[u32], invocation) -> Result<[OsString; 4], Unregrouped>`: the command, program first, that runs an
//!   invocation again under group `docker`, `groups` being the text of `/etc/group` and `held` the ids of the process's groups
//!
//! Owed elsewhere, and tested nowhere here: the fetch of the script with its hash checked, a socket with no daemon behind it, and an install in a
//! fresh guest, each the driver's, in `live-tests/tests/docker_installs_on_linux.rs`, and an older daemon's refusal as Docker 28.0.4 sends it, in
//! `live-tests/tests/docker_answers_at_the_named_version.rs`.

use core::{assert_matches, iter};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use proptest::collection::vec;
use proptest::prelude::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_planner::access::{Unregrouped, endpoint, installing, outdated, regrouped, user};
use zirbana_resolver::Os;

/// An `/etc/group` where `docker` lists `zirbana-trial` between two others, and `zirbana`, a prefix of that name, sits in another group whose
/// name `docker` begins.
const GROUPS: &str = "root:x:0:\nsudo:x:27:zirbana-trial\ndocker-users:x:990:zirbana\ndocker:x:989:ann,zirbana-trial,bob\nzirbana-trial:x:1000:\n";

// The guest under Lima alone of open row [186] of `STANDARD.md` moves the socket to `lima/zirbana/sock/docker.sock` (decision [396]), and the
// release to 29.10.1 (decision [203]): until it lands, these two tests hold the code's Colima socket and its 29.10.0.
#[rstest]
#[case::macos(Os::Macos, "/Users/zirbana-trial/.zirbana/colima/zirbana/docker.sock")]
#[case::linux(Os::Linux, "/var/run/docker.sock")]
fn the_endpoint_is_the_engine_s_colima_guest_on_a_mac_and_the_system_daemon_on_linux(#[case] os: Os, #[case] socket: PathBuf) {
    assert_eq!(endpoint(os, Path::new("/Users/zirbana-trial/.zirbana")), socket, "the socket of {os:?} for the engine's folder /Users/zirbana-trial/.zirbana");
}

#[rstest]
#[case::older_daemon(400, "client version 1.53 is too new. Maximum supported API version is 1.48", true)]
#[case::another_refusal(400, "invalid filter 'zirbana-trial'", false)]
#[case::too_new_of_another_subject(400, "request body version 1.53 is too new", false)]
#[case::client_version_past_the_start(400, "error: client version 1.53 is too new", false)]
#[case::too_old(400, "client version 1.53 is too old. Minimum supported API version is 1.54", false)]
#[case::status_below(399, "client version 1.53 is too new. Maximum supported API version is 1.48", false)]
#[case::status_above(401, "client version 1.53 is too new. Maximum supported API version is 1.48", false)]
fn only_a_400_calling_the_client_version_too_new_is_an_older_daemon_s_refusal(#[case] status: u16, #[case] message: &str, #[case] older: bool) {
    assert_eq!(outdated(status, message), older, "status {status} with {message:?}, moby `daemon/server/middleware/version.go`");
}

#[rstest]
#[case::a_user(1000, Some("zirbana-trial"))]
#[case::root(0, Some("root"))]
#[case::an_id_held_as_a_group_alone(1001, None)]
fn a_user_id_names_the_user_whose_third_field_it_is(#[case] uid: u32, #[case] name: Option<&str>) {
    // `ann`'s group id is 1000, the user id of `zirbana-trial`, and `bob`'s is 1001, no user's id.
    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\nann:x:1002:1000::/home/ann:/bin/sh\nzirbana-trial:x:1000:1000:Trial,,,:/home/zirbana-trial:/bin/bash\nbob:x:1003:1001::/home/bob:/bin/sh\n";
    assert_eq!(user(PASSWD, uid), name, "user id {uid}");
}

#[rstest]
#[case::with_a_terminal(true, &[])]
#[case::without_one(false, &["-n"])]
fn the_script_runs_at_the_pinned_release_and_the_user_joins_docker_each_under_sudo(#[case] terminal: bool, #[case] prompt: &[&str]) {
    let want = [[prompt, &["sh", "/tmp/zirbana-trial/install.sh", "--version", "29.10.0"]].concat(), [prompt, &["usermod", "-aG", "docker", "zirbana-trial"]].concat()];
    assert_eq!(
        installing(Path::new("/tmp/zirbana-trial/install.sh"), "zirbana-trial", terminal),
        want.map(|step| step.into_iter().map(OsStr::new).collect::<Vec<_>>()),
        "decisions 203 and 418, the two steps with a terminal: {terminal}"
    );
}

#[test]
fn a_listed_user_whose_process_lacks_the_group_runs_again_under_sg_with_each_word_whole() -> io::Result<()> {
    let words = ["it's", "two words", "line\nbreak", "", "$HOME", "`id`", "a\\b", "*"];
    let [sg, group, command, line] = regrouped(GROUPS, "zirbana-trial", &[1000, 27], iter::chain(["printf", "%s\\0"], words)).map_err(io::Error::other)?;
    assert_eq!([sg, group, command], ["sg", "docker", "-c"].map(OsStr::new), "decision 204: `sg docker -c` and one line");
    let printed = Command::new("/bin/sh").arg("-c").arg(&line).output()?;
    let want = words.iter().flat_map(|word| [word.as_bytes(), b"\0"]).flatten().copied().collect::<Vec<_>>();
    // Decision 204: each word reaches the program whole through the line `/bin/sh -c` reads, none split, expanded, or joined.
    assert_eq!((printed.status.code(), printed.stdout), (Some(0), want), "`/bin/sh -c {line:?}`");
    Ok(())
}

#[test]
fn a_word_holding_a_nul_byte_is_refused() {
    let again = regrouped(GROUPS, "zirbana-trial", &[1000], ["zirbana", "a\0b"]);
    assert_matches!(again, Err(Unregrouped::Nul(_)), "no word of a shell holds a NUL byte");
}

#[rstest]
#[case::holding_the_group_once_run_again("zirbana-trial", &[1000, 27, 989], "it refuses this process, which holds group `docker`")]
#[case::unlisted("carol", &[1000], "group `docker` does not list user `carol`: `sudo usermod -aG docker carol` adds it")]
#[case::listed_in_another_group_alone("zirbana", &[1000], "group `docker` does not list user `zirbana`: `sudo usermod -aG docker zirbana` adds it")]
fn a_process_that_would_be_refused_again_is_never_run_again(#[case] user: &str, #[case] held: &[u32], #[case] refusal: &str) {
    let again = regrouped(GROUPS, user, held, ["/usr/local/bin/zirbana", "apply"]);
    assert_eq!(again.err().map(|refused| refused.to_string()).as_deref(), Some(refusal), "user {user} holding {held:?}");
}

#[test]
fn a_group_id_that_is_no_number_is_refused() {
    let again = regrouped("docker:x:9x9:zirbana-trial\n", "zirbana-trial", &[1000], ["zirbana"]);
    assert_matches!(again, Err(Unregrouped::Group(_)), "`/etc/group` naming group `docker` by `9x9`");
}

proptest! {
    /// Every word of bytes but NUL, text past UTF-8 and the empty word included, reaches the program whole through the `/bin/sh -c` that `sg -c`
    /// hands its line to (decision 204, ledger row [46] of `STANDARD.md`), none split, expanded, or joined. One word at least follows the format,
    /// since `printf` with none prints it once.
    #[test]
    fn every_word_reaches_its_program_whole_through_the_shell_sg_starts(words in vec(vec(1_u8..=255, 0..7), 1..5)) {
        let invocation = iter::chain([OsString::from("printf"), OsString::from("%s\\0")], words.iter().cloned().map(OsString::from_vec));
        let [_, _, _, line] = regrouped(GROUPS, "zirbana-trial", &[1000], invocation).map_err(io::Error::other)?;
        let printed = Command::new("/bin/sh").arg("-c").arg(&line).output()?;
        let want = words.iter().flat_map(|word| [word.as_slice(), b"\0"]).flatten().copied().collect::<Vec<_>>();
        prop_assert_eq!((printed.status.code(), printed.stdout), (Some(0), want), "`/bin/sh -c {:?}`", line);
    }
}
