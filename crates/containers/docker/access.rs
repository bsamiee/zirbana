use core::iter;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, IsTerminal as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::Path;
use std::{env, io, process};

use futures::{TryStreamExt as _, stream};
use nonempty_collections::{NEVec, nev};
use rustix::process::{Gid, getegid, getgroups, getuid};
use semver::Version;
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_document::UserName;
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_ssh::Connection;

use crate::download::{Packed, fetched, installed};
use crate::{DockerError, GroupRefusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provision {
    Install,
    Start,
    Join,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SCRIPT: &str = "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh";

pub const SCRIPT_SHA256: [u8; 32] = hex_literal::hex!("77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d");

pub const RELEASE: Version = Version::new(29, 10, 1);

pub const GROUP: &str = "docker";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: UserName,
    pub uid: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn login(passwd: &str, uid: u32) -> Option<Account> {
    passwd
        .lines()
        .filter_map(|line| line.split(':').next_chunk().ok())
        .filter(|[_, _, id]| id.parse() == Ok(uid))
        .find_map(|[name, _, _]| if let Ok(name) = name.parse::<UserName>() { Some(Account { name, uid }) } else { None })
}

#[must_use]
pub fn installing(script: &Path, user: &Account, terminal: bool) -> NEVec<NEVec<OsString>> {
    let install = nev![OsString::from("sh"), script.as_os_str().to_owned(), OsString::from("--version"), OsString::from(RELEASE.to_string())];
    let join = nev![OsString::from("usermod"), OsString::from("-aG"), OsString::from(GROUP), OsString::from(user.name.as_ref())];
    let prompt = (!terminal).then_some(OsStr::new("-n"));
    let escalated = |step: NEVec<OsString>| NEVec::from((OsString::from("sudo"), iter::chain(prompt.map(OsStr::to_owned), step).collect()));
    if user.uid == 0 { nev![install] } else { nev![escalated(install), escalated(join)] }
}

pub fn regrouped(groups: &str, user: &Account, held: &[u32], path: Option<&OsStr>, invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<process::Command, GroupRefusal> {
    const RERUN: &str = "ZIRBANA_RERUN";
    let listed = groups.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        [GROUP, _, id, members] if members.split(',').any(|member| member == user.name.as_ref()) => Some(id.parse::<u32>()),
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
        let passwd = fs_err::tokio::read_to_string("/etc/passwd").await?;
        login(&passwd, uid).ok_or(DockerError::Nameless { uid })
    };
    let unit = async || -> Result<bool, DockerError> {
        let mut cat = Command::new("systemctl");
        cat.args(["cat", "docker.socket"]).kill_on_drop(true);
        let command = format!("{:?}", cat.as_std());
        match cat.output().await {
            Ok(found) if found.status.success() => Ok(true),
            Ok(unfound) if unfound.status.code() == Some(1) => Ok(false),
            Ok(output) => Err(DockerError::ended(command, output.status, &output.stderr)),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
            Err(source) => Err(DockerError::Unrun { command, source }),
        }
    };
    let first = UnixStream::connect(socket).await;
    let connected = if first.as_ref().is_err_and(|absent| absent.kind() == ErrorKind::NotFound) && !unit().await? {
        let (script, account) = (kept(EngineHome::User(home), Own::Install), user().await?);
        installed(SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() }).await?;
        stream::iter(installing(&script, &account, io::stdin().is_terminal()).into_iter().map(Ok))
            .try_for_each(async |step| {
                let (program, words) = step.split_first();
                let mut run = Command::new(program);
                run.args(words).kill_on_drop(true);
                let command = format!("{:?}", run.as_std());
                let status = run.status().await.map_err(|source| DockerError::Unrun { command: command.clone(), source })?;
                status.success().ok_or_else(|| DockerError::ended(command, status, &[]))
            })
            .await?;
        UnixStream::connect(socket).await
    } else {
        first
    };
    match connected {
        Ok(_) => Ok(None),
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => {
            let (account, groups) = (user().await?, fs_err::tokio::read_to_string("/etc/group").await?);
            let held = iter::chain([getegid()], getgroups().map_err(io::Error::from)?).map(Gid::as_raw).collect::<Vec<_>>();
            #[expect(clippy::disallowed_methods, reason = "A run again under `sg` takes every argument and the `PATH` this process was given, which no parser writes back")]
            let (invocation, path) = (iter::chain([env::current_exe()?.into_os_string()], env::args_os().skip(1)), env::var_os("PATH"));
            let again = regrouped(&groups, &account, &held, path.as_deref(), invocation).map_err(|source| DockerError::Denied { socket: socket.to_owned(), source })?;
            Ok(Some(again))
        }
        Err(stopped) if matches!(stopped.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => Err(DockerError::Stopped { socket: socket.to_owned() }),
        Err(source) => Err(DockerError::Unreached { socket: socket.to_owned(), source }),
    }
}

pub async fn provisioned(machine: Connection, provision: Provision) -> Result<Connection, DockerError> {
    let release = RELEASE.to_string();
    let (words, script): (&[&str], _) = match provision {
        Provision::Install => (&["sh", "-s", "--", "--version", release.as_str()], fetched(SCRIPT, SCRIPT_SHA256).await?),
        Provision::Start => (&["systemctl", "enable", "--now", "docker.service"], Vec::new()),
        Provision::Join => (&["usermod", "-aG", GROUP, machine.user()], Vec::new()),
    };
    zirbana_ssh::succeeded(&machine, iter::chain(zirbana_ssh::RAISED, words.iter().copied()), &script).await?;
    match provision {
        Provision::Join => Ok(zirbana_ssh::again(&machine).await?),
        Provision::Install | Provision::Start => Ok(machine),
    }
}
