use core::iter;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

use zirbana_machine::docker::{GROUP, with_group};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_command_runs_again_under_sg_with_each_word_and_its_own_path_whole() -> io::Result<()> {
    let path = "/usr/bin:/bin:/opt/trial tools:/opt/a'path";
    let words = [b"it's".as_slice(), b"two words", b"line\nbreak", b"", b"$HOME", b"`id`", b"a\\b", b"*", b"\xFF\x01\x7F"];
    let invocation = iter::chain([b"/bin/sh".as_slice(), b"-c", br#"printf '%s\0' "$PATH" "${GROUP_COMMAND-unset}" "$@""#, b"sh"], words).map(OsStr::from_bytes);
    let rerun = with_group(GROUP, Some(OsStr::new(path)), invocation).map_err(io::Error::other)?;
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
