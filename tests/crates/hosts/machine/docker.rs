use core::iter;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

use itertools::iproduct;
use semver::Version;
use zirbana_machine::docker::{Change, GROUP, Installation, Membership, with_group};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Daemon {
    is_installed: bool,
    is_running: bool,
    is_open: bool,
    membership: Membership,
}

impl Daemon {
    const fn after(self, change: Change) -> Self {
        match (change, self.membership) {
            (Change::Install, _) => Self { is_installed: true, is_running: false, ..self },
            (Change::Start, _) => Self { is_running: self.is_installed, ..self },
            (Change::AddToGroup, Membership::Absent) => Self { membership: Membership::NextLogin, ..self },
            (Change::Reconnect, Membership::NextLogin) => Self { membership: Membership::Effective, ..self },
            (Change::AddToGroup | Change::Reconnect, _) => self,
        }
    }

    const fn is_serving(self) -> bool { self.is_installed && self.is_running && (self.is_open || matches!(self.membership, Membership::Root | Membership::Effective)) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn docker_preparation_takes_every_change_the_login_needs_and_no_other() -> Result<(), semver::Error> {
    const MINIMUM: Version = Version::new(39, 7, 1);
    let releases = [(None, false), (Some("39.7.0"), false), (Some("39.7.1-rc.1"), false), (Some("39.7.1"), true), (Some("39.7.1+distribution.7"), true), (Some("40.0.0"), true)];
    let memberships = [Membership::Root, Membership::Effective, Membership::NextLogin, Membership::Absent];
    for ((stated, is_recent), reachable, cli, service_active, membership) in iproduct!(releases, [false, true], [false, true], [false, true], memberships) {
        let found = Installation { release: stated.map(Version::parse).transpose()?, reachable, cli, service_active, membership };
        let daemon = Daemon { is_installed: cli && is_recent, is_running: reachable || service_active, is_open: reachable, membership };
        let changes = found.changes(&MINIMUM);
        let without = |skipped: Option<usize>| changes.iter().enumerate().filter(|(index, _)| Some(*index) != skipped).fold(daemon, |held, (_, &change)| held.after(change)).is_serving();
        assert!(without(None), "{changes:?} leave the login of {found:?} without Docker");
        let spare = (0..changes.len()).filter(|&index| without(Some(index))).collect::<Vec<_>>();
        assert_eq!(spare, Vec::<usize>::new(), "{found:?} needs fewer than {changes:?}");
    }
    Ok(())
}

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
