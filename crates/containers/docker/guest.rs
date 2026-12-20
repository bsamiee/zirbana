use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::LazyLock;
use std::{env, io, panic};

use bollard::query_parameters::ListContainersOptions;
use futures::future::{self, OptionFuture};
use hex_literal::hex;
use nonempty_collections::{NEVec, nev};
use semver::Version;
use serde::{Deserialize, Serialize, Serializer};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::task;
use validated::Validated;
use zirbana_document::{CommandLine, Daemon, Docker, Id, Keep, Os, Program, Restart, Scope, Size, Start, literal, read};
use zirbana_plan::{EngineHome, GUEST, Own, Subfolder, kept};

use crate::DockerError;
use crate::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use crate::download::{Packed, installed};
use crate::endpoint::{FORWARDED, SOCKET};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const LISTED: [&str; 3] = ["list", "--json", GUEST];

const START: [&str; 3] = ["start", "--tty=false", GUEST];

static PATHS: LazyLock<Relative> = LazyLock::new(|| {
    const LONGEST_SOCK: &str = "ssh.sock.1234567890123456";
    let own = |part| kept(EngineHome::User(Path::new("")), part).into_boxed_path();
    let guest = own(Own::Guest);
    let socket_tail = guest.join(LONGEST_SOCK).as_os_str().len();
    Relative {
        folder: own(Own::Folder),
        lima: own(Own::In(Subfolder::Lima)),
        bin: own(Own::In(Subfolder::Bin)),
        guest,
        lock: own(Own::GuestLock),
        limactl: own(Own::Limactl),
        install: own(Own::Install),
        socket_tail,
    }
});

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    Make,
    Made { running: bool, edits: Option<NEVec<String>> },
}

struct Relative {
    folder: Box<Path>,
    lima: Box<Path>,
    bin: Box<Path>,
    guest: Box<Path>,
    lock: Box<Path>,
    limactl: Box<Path>,
    install: Box<Path>,
    socket_tail: usize,
}

struct Lima {
    program: PathBuf,
    home: PathBuf,
    search: OsString,
}

impl Lima {
    fn new(program: PathBuf, home: &Path, path: &OsStr) -> Result<Self, DockerError> {
        let paths = &*PATHS;
        let search = if home.as_os_str().as_encoded_bytes().contains(&b':') || paths.bin.as_os_str().as_encoded_bytes().contains(&b':') {
            let bin = home.join(&paths.bin);
            env::join_paths([&bin]).map_err(|source| DockerError::InvalidSearchPath { path: bin, source })?
        } else {
            search_path(home, path)
        };
        Ok(Self { program, home: home.join(&paths.lima), search })
    }

    fn command<I>(&self, args: I) -> Command
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = Command::new(&self.program);
        command.env("LIMA_HOME", &self.home).env("PATH", &self.search).args(args).stdin(Stdio::null()).kill_on_drop(true);
        command
    }

    async fn run<I>(&self, args: I, input: Option<&[u8]>) -> Result<(), DockerError>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = self.command(args);
        match input {
            Some(bytes) => {
                let mut child = command.stdin(Stdio::piped()).stdout(io::stderr()).spawn()?;
                let fed = OptionFuture::from(child.stdin.take().map(async move |mut stdin| stdin.write_all(bytes).await));
                let (status, written) = future::join(child.wait(), fed).await;
                ended(&command, status?)?;
                written.transpose()?;
                Ok(())
            }
            None => {
                let status = command.stdout(io::stderr()).status().await?;
                ended(&command, status)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn file(docker: &Docker, script: &str) -> String {
    macro_rules! install {
        () => {
            "/usr/local/lib/zirbana/install.sh"
        };
    }
    const RAISE: &str = concat!(
        "#!/bin/sh\nset -eu\n",
        "case \"$(dpkg-query -W -f '${Version}' docker-ce 2>/dev/null || true)\" in 5:\"$PARAM_release\"-*) exit 0 ;; esac\n",
        "sh ",
        install!(),
        " --version \"$PARAM_release\"\n",
    );
    struct Object<const FIELDS: usize, V>([(&'static str, V); FIELDS]);
    impl<const FIELDS: usize, V: Serialize> Serialize for Object<FIELDS, V> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_map(self.0.iter().map(|(key, value)| (*key, value))) }
    }
    struct Displayed<T>(T);
    impl<T: fmt::Display> Serialize for Displayed<T> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&self.0) }
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Spec<'file> {
        vm_type: &'static str,
        base: &'static str,
        containerd: Object<2, bool>,
        param: Object<1, Displayed<Version>>,
        provision: (Object<4, &'file str>, Object<2, &'static str>, Object<4, &'static str>),
        host_resolver: Object<1, Object<1, &'static str>>,
        port_forwards: [Object<2, Displayed<fmt::Arguments<'file>>>; 1],
        #[serde(skip_serializing_if = "Option::is_none")]
        cpus: Option<NonZero<u16>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        memory: Option<Displayed<u64>>,
    }
    let Docker { cpus, memory, start: _ } = *docker;
    let spec = Spec {
        vm_type: "vz",
        base: "template:_images/debian-13",
        containerd: Object([("system", false), ("user", false)]),
        param: Object([("release", Displayed(RELEASE))]),
        provision: (
            Object([("mode", "data"), ("path", install!()), ("content", script), ("permissions", "755")]),
            Object([("mode", "system"), ("script", RAISE)]),
            Object([("mode", "yq"), ("path", "/etc/systemd/system/docker.socket.d/override.conf"), ("format", "ini"), ("expression", ".Socket.SocketUser=\"{{.User}}\"")]),
        ),
        host_resolver: Object([("hosts", Object([("host.docker.internal", "host.lima.internal")]))]),
        port_forwards: [Object([("guestSocket", Displayed(format_args!("{SOCKET}"))), ("hostSocket", Displayed(format_args!("{{{{.Dir}}}}/{FORWARDED}")))])],
        cpus,
        memory: memory.map(|Size(bytes)| Displayed(whole(bytes.get()))),
    };
    let mut bytes = Vec::with_capacity(script.len().saturating_add(script.len() >> 3).saturating_add(640));
    #[expect(clippy::expect_used, reason = "every field of `Spec` is static text, a boolean, a `NonZero<u16>`, or `Display`, and `serde_json` writes valid UTF-8 into a `Vec<u8>`")]
    serde_json::to_writer(&mut bytes, &spec)
        .ok()
        .and_then(|()| {
            bytes.push(b'\n');
            String::from_utf8(bytes).ok()
        })
        .expect("a guest file as UTF-8 JSON")
}

pub fn guest(docker: &Docker, home: &Path, listing: Option<&[u8]>, needs: bool) -> Result<Option<Guest>, DockerError> {
    #[derive(Deserialize)]
    struct Listed<'printed> {
        status: Status,
        cpus: u16,
        memory: u64,
        #[serde(borrow)]
        param: Param<'printed>,
    }
    #[derive(Deserialize)]
    struct Param<'printed> {
        #[serde(borrow)]
        release: Cow<'printed, str>,
    }
    #[derive(Deserialize)]
    enum Status {
        Running,
        Stopped,
        Broken,
    }
    const UNIX_PATH_MAX: usize = 104;
    let check_home = || {
        let (bytes, longest) = (home.as_os_str().len(), UNIX_PATH_MAX - 1 - PATHS.socket_tail - separator(home).len());
        (bytes <= longest).ok_or_else(|| DockerError::Home { home: home.to_owned(), bytes, longest })
    };
    match listing {
        None => needs.then(|| check_home().map(|()| Guest::Make)).transpose(),
        Some(printed) => {
            let Listed { status, cpus: listed, memory: held, param: Param { release } } = read(printed)?;
            let running = match status {
                Status::Running => true,
                Status::Stopped | Status::Broken => false,
            };
            (needs || running)
                .then(|| {
                    check_home()?;
                    let Docker { cpus, memory, start: _ } = *docker;
                    let edits = [
                        cpus.filter(|count| count.get() != listed).map(|count| format!(".cpus = {count}")),
                        memory.map(|Size(stated)| whole(stated.get())).filter(|&bytes| bytes != held).map(|bytes| format!(".memory = \"{bytes}\"")),
                        match release.parse::<Version>() {
                            Ok(version) if version == RELEASE => None,
                            Ok(_) | Err(semver::Error { .. }) => Some(format!(".param.release = \"{RELEASE}\"")),
                        },
                    ];
                    let mut collected = Vec::with_capacity(edits.iter().filter(|edit| edit.is_some()).count());
                    collected.extend(edits.into_iter().flatten());
                    Ok(Guest::Made { running, edits: NEVec::try_from_vec(collected) })
                })
                .transpose()
        }
    }
}

#[must_use]
pub fn steps(guest: &Guest) -> Vec<Vec<&str>> {
    fn edit(edits: &NEVec<String>) -> Vec<&str> {
        let mut words = Vec::with_capacity(3 + edits.len().get() * 2);
        words.extend(edit_args(edits));
        words
    }
    match guest {
        Guest::Make => vec![vec!["start", "--name", GUEST, "--tty=false", "-"]],
        Guest::Made { running: true, edits: None } => Vec::new(),
        Guest::Made { running: false, edits: None } => vec![START.to_vec()],
        Guest::Made { running: false, edits: Some(edits) } => vec![edit(edits), START.to_vec()],
        Guest::Made { running: true, edits: Some(edits) } => vec![vec!["stop", GUEST], edit(edits), START.to_vec()],
    }
}

pub fn agent(home: &Path) -> Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, DockerError> {
    const LOCKF: Program = Program::absolute("/usr/bin/lockf");
    let paths = &*PATHS;
    let utf8 = |path: PathBuf| path.into_string().map_err(|path| DockerError::NonUtf8Path { path });
    let (limactl, lima, lock) = (utf8(home.join(&paths.limactl))?, utf8(home.join(&paths.lima))?, utf8(home.join(&paths.lock))?);
    let search = utf8(PathBuf::from(search_path(home, OsStr::new(Os::Macos.default_path()))))?;
    let id = Id::try_from(literal!(Name, "lima")).map_err(|refusal| DockerError::Refused(nev![refusal]))?;
    let [start, tty, name] = START.map(str::to_owned);
    Ok(Daemon {
        id,
        command: CommandLine { program: LOCKF, arguments: vec!["-k".to_owned(), lock, limactl, start, tty, name] },
        scope: Scope::User,
        env: BTreeMap::from([(literal!(VariableName, "LIMA_HOME"), lima), (literal!(VariableName, "PATH"), search)]),
        keep: Keep { start: Start::Login, restart: Restart::Always, .. },
        on: (),
        ..
    })
}

fn whole(bytes: u64) -> u64 { bytes.max(bytesize::MIB) / bytesize::MIB * bytesize::MIB }

pub async fn observe_guest(home: &Path, path: &OsStr) -> Result<Option<Vec<u8>>, DockerError> {
    let (program, guest) = (home.join(&PATHS.limactl), home.join(&PATHS.guest));
    let program =
        task::spawn_blocking(move || Ok::<_, io::Error>((fs_err::exists(&program)? && fs_err::exists(&guest)?).then_some(program))).await.map_err(|failed| match failed.try_into_panic() {
            Ok(payload) => panic::resume_unwind(payload),
            Err(cancelled) => io::Error::other(cancelled),
        })??;
    OptionFuture::from(program.map(async |limactl| {
        let mut command = Lima::new(limactl, home, path)?.command(LISTED);
        let output = command.stdout(Stdio::piped()).spawn()?.wait_with_output().await?;
        ended(&command, output.status)?;
        Ok::<_, DockerError>(output.stdout)
    }))
    .await
    .transpose()
}

pub async fn running(docker: &crate::endpoint::Docker) -> Result<Vec<String>, DockerError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    let mut names = Vec::with_capacity(listed.iter().filter_map(|held| held.names.as_ref()).map(Vec::len).sum());
    names.extend(listed.into_iter().filter_map(|held| held.names).flatten().map(|mut name| {
        name.drain(..name.bytes().take_while(|&byte| byte == b'/').count());
        name
    }));
    Ok(names)
}

pub async fn prepared(home: &Path) -> Result<String, NEVec<DockerError>> {
    const LIMA: (&str, [u8; 32]) = cfg_select! {
        target_arch = "aarch64" =>
            ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz", hex!("b7af444bd8f91d3c307477e562f2cf3bd7595d62b9429185e4fa841563578cfc")),
        target_arch = "x86_64" =>
            ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz", hex!("d58bc7d6b8158d638720d8c8fdb17eb58527dfead6a29a5b60f48a35ee4a65a6")),
    };
    let ((url, sha256), paths) = (LIMA, &*PATHS);
    fs_err::tokio::create_dir_all(home.join(&paths.lima)).await.map_err(DockerError::from)?;
    let script = home.join(&paths.install);
    let unpacked = installed(url, sha256, Packed::Tarball { root: home.join(&paths.folder), member: "./bin/limactl" });
    let scripted = async {
        installed(SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() }).await?;
        fs_err::tokio::read_to_string(script).await.map_err(DockerError::from)
    };
    let (lima, install) = future::join(unpacked, scripted).await;
    Validated::from(lima).map2(Validated::from(install), |(), text| text).ok()
}

pub async fn carried(guest: &Guest, file: &str, home: &Path, path: &OsStr) -> Result<(), DockerError> {
    let open = || Lima::new(home.join(&PATHS.limactl), home, path);
    match guest {
        Guest::Made { running: true, edits: None } => Ok(()),
        Guest::Make => open()?.run(["start", "--name", GUEST, "--tty=false", "-"], Some(file.as_bytes())).await,
        Guest::Made { running: false, edits: None } => open()?.run(START, None).await,
        Guest::Made { running, edits: Some(edits) } => {
            let lima = open()?;
            OptionFuture::from(running.then(|| lima.run(["stop", GUEST], None))).await.transpose()?;
            lima.run(edit_args(edits), None).await?;
            lima.run(START, None).await
        }
    }
}

fn edit_args(edits: &NEVec<String>) -> impl Iterator<Item = &str> { iter::chain(["edit", "--tty=false"], edits.iter().flat_map(|change| ["--set", change.as_str()])).chain([GUEST]) }

fn separator(home: &Path) -> &'static str {
    match home.as_os_str().as_encoded_bytes() {
        [] | [.., b'/'] => "",
        [.., _] => "/",
    }
}

fn search_path(home: &Path, tail: &OsStr) -> OsString {
    let parts = [home.as_os_str(), OsStr::new(separator(home)), PATHS.bin.as_os_str(), OsStr::new(":"), tail];
    let mut built = OsString::with_capacity(parts.iter().map(|part| part.len()).sum());
    built.extend(parts);
    built
}

fn ended(command: &Command, status: ExitStatus) -> Result<(), DockerError> { status.success().ok_or_else(|| DockerError::ended(format!("{:?}", command.as_std()), status, &[])) }
