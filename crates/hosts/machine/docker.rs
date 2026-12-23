use core::fmt;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::Command;

use semver::Version;
use zirbana_filesystem::Download;

use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

pub const RELEASE: Version = Version::new(29, 10, 2);

pub const GROUP: &str = "docker";

pub const INSTALLER: Download<'static> = Download {
    url: "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh",
    sha256: hex_literal::hex!("77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d"),
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Membership {
    Root,
    Effective,
    NextLogin,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "kebab-case")]
pub enum Change {
    Install,
    Start,
    AddToGroup,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub release: Option<Version>,
    pub reachable: bool,
    pub cli: bool,
    pub service_active: bool,
    pub membership: Membership,
}

impl Installation {
    pub async fn observe(machine: &Machine, group: &str) -> Result<Self, MachineError> {
        const STATUS: &str = r#"
            export LC_ALL=C PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
            uid=$(id -u) || exit $?
            membership=root
            if [ "$uid" != 0 ]; then
                groups=$(id -nG) || exit $?
                case " $groups " in
                    *" $1 "*) membership=active;;
                    *)
                        configured=$(id -nG -- "$2") || exit $?
                        case " $configured " in *" $1 "*) membership=pending;; *) membership=missing;; esac
                        ;;
                esac
            fi
            service() {
                if [ -d /run/systemd/system ]; then
                    case "$(systemctl is-active docker.service 2>/dev/null)" in
                        active) return 0;;
                        inactive) systemctl is-active --quiet docker.socket;;
                        *) return 1;;
                    esac
                elif command -v rc-service >/dev/null 2>&1; then
                    rc-service docker status
                else
                    return 1
                fi
            }
            service >/dev/null 2>&1 &
            manager=$!
            cli=0 reachable=0 release=
            if command -v docker >/dev/null 2>&1; then
                cli=1
                release=$(docker version --format '{{.Server.Version}}' 2>/dev/null) && reachable=1
            fi
            if [ "$reachable" = 0 ]; then
                release=
                if command -v dockerd >/dev/null 2>&1; then
                    release=$(dockerd --version) || exit $?
                    release=${release#Docker version }
                    release=${release%%,*}
                fi
            fi
            active=0
            wait "$manager" && active=1
            printf '%s\0' "$release" "$reachable" "$cli" "$active" "$membership"
        "#;
        let reply = machine.exec(["sh", "-c", STATUS, "sh", group, &machine.user().await?], &[], Privilege::User).await?;
        let field = "Docker daemon and login state";
        let malformed = || machine.malformed(field, None);
        let text = str::from_utf8(&reply).map_err(|source| machine.malformed(field, Some(Box::new(source))))?;
        let mut fields = text.strip_suffix('\0').ok_or_else(malformed)?.split('\0');
        let [release, reachable, cli, active, membership] = fields.next_chunk().map_err(|_| malformed())?;
        fields.next().is_none().ok_or_else(malformed)?;
        let flag = |value| match value {
            "1" => Ok(true),
            "0" => Ok(false),
            _ => Err(malformed()),
        };
        let reachable = flag(reachable)?;
        let release = match release.trim_ascii().trim_start_matches('v') {
            "" if !reachable => None,
            raw => Some(
                Version::parse(raw)
                    .or_else(|original| match raw.split_once('~') {
                        Some((head, tail)) => {
                            let separator = if head.contains(['-', '+']) { '.' } else { '-' };
                            Version::parse(&format!("{head}{separator}{}", tail.replace('~', ".")))
                        }
                        None => Err(original),
                    })
                    .map_err(|source| machine.malformed(format!("Docker daemon release `{raw}`"), Some(Box::new(source))))?,
            ),
        };
        let membership = match membership {
            "root" => Ok(Membership::Root),
            "active" => Ok(Membership::Effective),
            "pending" => Ok(Membership::NextLogin),
            "missing" => Ok(Membership::Absent),
            _ => Err(malformed()),
        }?;
        Ok(Self { release, reachable, cli: flag(cli)?, service_active: flag(active)?, membership })
    }

    #[must_use]
    pub fn changes(&self, minimum: &Version) -> Vec<Change> {
        let install = !self.cli || self.release.as_ref().is_none_or(|release| release.cmp_precedence(minimum).is_lt());
        let start = install || (!self.reachable && !self.service_active);
        let join = !self.reachable && self.membership == Membership::Absent;
        let reconnect = !self.reachable && matches!(self.membership, Membership::Absent | Membership::NextLogin);
        [install.then_some(Change::Install), start.then_some(Change::Start), join.then_some(Change::AddToGroup), reconnect.then_some(Change::Reconnect)].into_iter().flatten().collect()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not {change} Docker{}", completed_summary(completed))]
pub struct PreparationError {
    pub change: Change,
    pub completed: Vec<Change>,
    pub source: Box<MachineError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn prepare<E: core::error::Error + Send + Sync + 'static>(
    machine: &mut Machine,
    changes: &[Change],
    minimum: &Version,
    group: &str,
    mut installer: impl AsyncFnMut() -> Result<Vec<u8>, E>,
) -> Result<(), PreparationError> {
    const START: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        if [ -d /run/systemd/system ]; then
            exec systemctl enable --now docker.service
        elif command -v rc-service >/dev/null 2>&1; then
            rc-update add docker default && exec rc-service docker start
        fi
        printf '%s\n' 'Docker needs a running service or a supported service manager' >&2
        exit 1
    "#;
    const JOIN: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        if command -v usermod >/dev/null 2>&1; then
            exec usermod -aG "$1" "$2"
        fi
        exec addgroup "$2" "$1"
    "#;
    for (index, &change) in changes.iter().enumerate() {
        async {
            match change {
                Change::Install => {
                    let script = installer().await.map_err(|source| machine.failed(format!("fetch Docker installer for {minimum}"), Some(Box::new(source))))?;
                    machine.exec(["sh", "-s", "--", "--version", &minimum.to_string()], &script, Privilege::Root).await?;
                }
                Change::Start => drop(machine.exec(["sh", "-c", START], &[], Privilege::Root).await?),
                Change::AddToGroup => drop(machine.exec(["sh", "-c", JOIN, "sh", group, &machine.user().await?], &[], Privilege::Root).await?),
                Change::Reconnect => *machine = machine.reconnect().await?,
            }
            Ok::<(), MachineError>(())
        }
        .await
        .map_err(|source| PreparationError { change, completed: changes.iter().copied().take(index).collect(), source: Box::new(source) })?;
    }
    Ok(())
}

pub fn with_group(group: &str, path: Option<&OsStr>, invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Command, shlex::QuoteError> {
    const LINE: &str = "GROUP_COMMAND";
    let words = invocation.into_iter().collect::<Vec<_>>();
    let search = match path {
        Some(path) => [b"PATH=".as_slice(), &shlex::bytes::try_quote(path.as_bytes())?, b" exec "].concat(),
        None => b"unset PATH; exec ".to_vec(),
    };
    let line = [format!("unset {LINE}; ").as_bytes(), &search, &shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_bytes()))?].concat();
    let mut command = Command::new("sg");
    command.args([group, "-c", &format!("exec /bin/sh -c 'eval \"${LINE}\"'")]).env(LINE, OsString::from_vec(line));
    Ok(command)
}

fn completed_summary(completed: &[Change]) -> impl fmt::Display {
    fmt::from_fn(move |out| match completed {
        [] => Ok(()),
        [first, more @ ..] => {
            write!(out, " (completed {first}")?;
            more.iter().try_for_each(|step| write!(out, ", {step}"))?;
            out.write_str(")")
        }
    })
}
