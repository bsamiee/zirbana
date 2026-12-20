use core::iter;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, IsTerminal};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::{env, io, process};

use futures::{TryStreamExt, stream};
use nonempty_collections::{NEVec, nev};
use rustix::process::{Gid, getegid, getgroups, getuid};
use semver::Version;
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::local::UserName;

use crate::download::{Packed, fetched, installed};
use crate::endpoint::SOCKET;
use crate::error::{DockerError, GroupRefusal};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const SCRIPT: &str = "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh";

pub(crate) const SCRIPT_SHA256: [u8; 32] = hex_literal::hex!("77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d");

pub const RELEASE: Version = Version::new(29, 10, 2);

pub const GROUP: &str = "docker";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: UserName,
    pub uid: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn login(passwd: &str, uid: u32) -> Option<Account> { account(passwd, uid).map(|(user, _)| user) }

fn account(passwd: &str, uid: u32) -> Option<(Account, Option<u32>)> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let [name, _, id] = fields.next_chunk().ok()?;
        (id.parse() == Ok(uid)).then_some(())?;
        Some((Account { name: name.parse::<UserName>().ok()?, uid }, fields.next().and_then(|gid| gid.parse().ok())))
    })
}

#[must_use]
pub fn installing(script: &Path, user: &Account, terminal: bool) -> NEVec<NEVec<OsString>> {
    let install = nev![OsString::from("sh"), script.as_os_str().to_owned(), OsString::from("--version"), OsString::from(RELEASE.to_string())];
    let join = nev![OsString::from("usermod"), OsString::from("-aG"), OsString::from(GROUP), OsString::from(user.name.as_ref())];
    let install = raised(install, user.uid, terminal);
    NEVec::from((install, (user.uid != 0).then(|| raised(join, user.uid, terminal)).into_iter().collect()))
}

pub fn regrouped(groups: &str, user: &Account, held: &[u32], path: Option<&OsStr>, invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<process::Command, GroupRefusal> {
    group_command(groups, user, None, held, path, invocation)
}

fn group_command(groups: &str, user: &Account, primary: Option<u32>, held: &[u32], path: Option<&OsStr>, invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<process::Command, GroupRefusal> {
    const RERUN: &str = "ZIRBANA_RERUN";
    let listed = groups.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        [GROUP, _, id, members] => {
            let id = id.parse::<u32>();
            (id.as_ref().ok() == primary.as_ref() && primary.is_some() || members.split(',').any(|member| member == user.name.as_ref())).then_some(id)
        }
        [_, _, _, _] => None,
    });
    match listed.transpose()? {
        None => Err(GroupRefusal::Unlisted { user: user.name.as_ref().to_owned() }),
        Some(id) if held.contains(&id) => Err(GroupRefusal::Grouped),
        Some(_) => {
            let words = invocation.into_iter().collect::<Vec<_>>();
            let searched = match path {
                Some(path) => [b"PATH=".as_slice(), &shlex::bytes::try_quote(path.as_bytes())?, b" exec "].concat(),
                None => b"unset PATH; exec ".to_vec(),
            };
            let line = [format!("unset {RERUN}; ").as_bytes(), &searched, &shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_bytes()))?].concat();
            let mut rerun = process::Command::new("sg");
            rerun.args([GROUP, "-c", &format!("exec /bin/sh -c 'eval \"${RERUN}\"'")]).env(RERUN, OsString::from_vec(line));
            Ok(rerun)
        }
    }
}

pub async fn accessed(home: &Path, socket: &Path) -> Result<Option<process::Command>, DockerError> {
    let user = async || {
        let uid = getuid().as_raw();
        let passwd = identity("passwd", &uid.to_string()).await?;
        account(&String::from_utf8_lossy(&passwd), uid).ok_or(DockerError::Nameless { uid })
    };
    let unit = async || -> Result<bool, DockerError> {
        let mut show = Command::new("systemctl");
        show.args(["show", "--value", "--property=LoadState", "docker.socket"]).stdin(process::Stdio::null()).kill_on_drop(true);
        let command = format!("{:?}", show.as_std());
        match show.output().await {
            Ok(found) if found.status.success() => match found.stdout.trim_ascii() {
                b"not-found" => Ok(false),
                b"" => Err(DockerError::Unanswered { subject: command }),
                _ => Ok(true),
            },
            Ok(output) => Err(DockerError::ended(command, output.status, &output.stderr)),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
            Err(source) => Err(DockerError::Unrun { command, source }),
        }
    };
    let first = UnixStream::connect(socket).await;
    let connected = match first {
        Err(absent) if socket == Path::new(SOCKET) && matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            let terminal = io::stdin().is_terminal();
            let steps = match unit().await? {
                true => {
                    let [enable, now, socket_unit] = ["enable", "--now", "docker.socket"].map(OsString::from);
                    let action = nev![OsString::from("systemctl"), enable, now, socket_unit];
                    nev![raised(action, getuid().as_raw(), terminal)]
                }
                false if absent.kind() == ErrorKind::NotFound => {
                    let (script, account) = (EngineHome::User(home).path(Location::Install), user().await?.0);
                    installed(SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() }).await?;
                    installing(&script, &account, terminal)
                }
                false => return Err(DockerError::Stopped { socket: socket.to_owned() }),
            };
            stream::iter(steps.into_iter().map(Ok)).try_for_each(|step| run(step, terminal)).await?;
            UnixStream::connect(socket).await
        }
        outcome => outcome,
    };
    match connected {
        Ok(_) => Ok(None),
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => {
            let (login, groups) = futures::join!(user(), identity("group", GROUP));
            let ((account, primary), groups) = (login?, groups?);
            let held = iter::chain([getegid()], getgroups().map_err(io::Error::from)?).map(Gid::as_raw).collect::<Vec<_>>();
            #[expect(clippy::disallowed_methods, reason = "A run again under `sg` takes every argument and the `PATH` this process was given, which no parser writes back")]
            let (invocation, path) = (iter::chain([env::current_exe()?.into_os_string()], env::args_os().skip(1)), env::var_os("PATH"));
            let again =
                group_command(&String::from_utf8_lossy(&groups), &account, primary, &held, path.as_deref(), invocation).map_err(|source| DockerError::Denied { socket: socket.to_owned(), source })?;
            Ok(Some(again))
        }
        Err(stopped) if matches!(stopped.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => Err(DockerError::Stopped { socket: socket.to_owned() }),
        Err(source) => Err(DockerError::Unreached { socket: socket.to_owned(), source }),
    }
}

fn raised(step: NEVec<OsString>, uid: u32, terminal: bool) -> NEVec<OsString> {
    match uid {
        0 => step,
        _ => NEVec::from((OsString::from("sudo"), iter::chain((!terminal).then(|| OsString::from("-n")), step).collect())),
    }
}

async fn run(step: NEVec<OsString>, terminal: bool) -> Result<(), DockerError> {
    let (program, words) = step.split_first();
    let mut run = Command::new(program);
    run.args(words).kill_on_drop(true);
    let command = format!("{:?}", run.as_std());
    let unrun = |source| DockerError::Unrun { command: command.clone(), source };
    let (status, said) = if terminal && io::stderr().is_terminal() {
        let stdout = if io::stdout().is_terminal() { process::Stdio::inherit() } else { process::Stdio::null() };
        run.stdin(process::Stdio::inherit()).stdout(stdout).stderr(process::Stdio::inherit());
        (run.status().await.map_err(unrun)?, Vec::new())
    } else {
        let stdin = if terminal { process::Stdio::inherit() } else { process::Stdio::null() };
        let output = run.stdin(stdin).output().await.map_err(unrun)?;
        (output.status, output.stderr)
    };
    status.success().ok_or_else(|| DockerError::ended(command, status, &said))
}

async fn identity(database: &str, key: &str) -> Result<Vec<u8>, DockerError> {
    let mut lookup = Command::new("getent");
    lookup.args([database, key]).stdin(process::Stdio::null()).kill_on_drop(true);
    let command = format!("{:?}", lookup.as_std());
    let output = lookup.output().await.map_err(|source| DockerError::Unrun { command: command.clone(), source })?;
    match output.status.code() {
        Some(0 | 2) => Ok(output.stdout),
        _ => Err(DockerError::ended(command, output.status, &output.stderr)),
    }
}

pub async fn installer_script() -> Result<Vec<u8>, DockerError> { fetched(SCRIPT, SCRIPT_SHA256).await }
