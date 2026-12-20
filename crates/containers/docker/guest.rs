use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use bollard::query_parameters::ListContainersOptions;
use futures::future::OptionFuture;
use futures::{TryStreamExt, future, stream};
use nonempty_collections::{IntoIteratorExt, NEVec, NonEmptyIterator, nev};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use validated::Validated;
use zirbana_document::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use zirbana_document::host::{Os, Scope};
use zirbana_document::identity::Id;
use zirbana_document::literal;
use zirbana_document::local::{CommandLine, Daemon, Docker, Program};
use zirbana_document::measure::Size;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_document::wire::read;

use crate::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use crate::download::{Packed, installed};
use crate::endpoint::{FORWARDED, SOCKET};
use crate::error::DockerError;

// --- [CONSTANTS] -----------------------------------------------------------------------

const START: [&str; 3] = ["start", "--tty=false", LIMA_INSTANCE];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    Make,
    Made { running: bool, edits: Option<NEVec<String>> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn file(docker: &Docker, script: &str) -> Result<String, DockerError> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Spec<'input> {
        vm_type: &'static str,
        images: [Value; 2],
        mount_types_unsupported: [&'static str; 1],
        containerd: BTreeMap<&'static str, bool>,
        param: BTreeMap<&'static str, String>,
        provision: [BTreeMap<&'static str, &'input str>; 3],
        host_resolver: Value,
        port_forwards: [BTreeMap<&'static str, &'input str>; 1],
        #[serde(skip_serializing_if = "Option::is_none")]
        cpus: Option<NonZero<u16>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        memory: Option<String>,
    }
    const IMAGE: &str = "20261130-2678";
    const INSTALL: &str = "/usr/local/lib/zirbana/install.sh";
    let images = [
        ("x86_64", "amd64", "f5bb8e84eb2b99de53f38b2cfaad68364bdcebace3007235c367678f03b628d18b09fc20ee214c25c85a6f3e6eb4cdb68fce9978337e8939ca1f35d76ecf8407"),
        ("aarch64", "arm64", "8254d49dc756d25f7b0f4cf867eeef535882603734e8db258670da42e29cc58dc0c0b72792ae4be26a64aa75d9be80c608cba7e5928822f36394ea2b5ae7a050"),
    ]
    .map(|(arch, release, digest)| {
        json!({
            "arch": arch,
            "location": format!("https://cloud.debian.org/images/cloud/trixie/{IMAGE}/debian-13-genericcloud-{release}-{IMAGE}.qcow2"),
            "digest": format!("sha512:{digest}"),
        })
    });
    let Docker { cpus, memory, start: _ } = docker;
    let raise = format!(
        "#!/bin/sh\nset -eu\n\
         case \"$(command -v resolvectl || true)\" in\n\
         '') ;;\n\
         *) resolved=/etc/systemd/resolved.conf.d/10-lima-disable-llmnr.conf\n\
         content='[Resolve]\nLLMNR=no'\n\
         case \"$(cat \"$resolved\" 2>/dev/null || true)\" in\n\
         \"$content\") ;;\n\
         *) mkdir -p \"${{resolved%/*}}\" && printf '%s\\n' \"$content\" >\"$resolved\" && systemctl try-restart systemd-resolved.service ;;\n\
         esac ;;\n\
         esac\n\
         version=5:\"$PARAM_release\"-\n\
         case \"$(dpkg-query -W -f '${{Version}}' docker-ce 2>/dev/null || true)\" in\n\
         \"$version\"*) exit 0 ;;\n\
         '') exec sh {INSTALL} --version \"$PARAM_release\" ;;\n\
         *) apt-get update && exec env DEBIAN_FRONTEND=noninteractive apt-get install --yes --allow-downgrades \"docker-ce=$version*\" \"docker-ce-cli=$version*\" ;;\n\
         esac\n"
    );
    let forward = format!("{{{{.Dir}}}}/{FORWARDED}");
    let spec = Spec {
        vm_type: "vz",
        images,
        mount_types_unsupported: ["9p"],
        containerd: BTreeMap::from([("system", false), ("user", false)]),
        param: BTreeMap::from([("release", RELEASE.to_string())]),
        provision: [
            BTreeMap::from([("mode", "data"), ("path", INSTALL), ("content", script), ("permissions", "755")]),
            BTreeMap::from([("mode", "system"), ("script", raise.as_str())]),
            BTreeMap::from([("mode", "yq"), ("path", "/etc/systemd/system/docker.socket.d/override.conf"), ("format", "ini"), ("expression", ".Socket.SocketUser=\"{{.User}}\"")]),
        ],
        host_resolver: json!({ "hosts": { "host.docker.internal": "host.lima.internal" } }),
        port_forwards: [BTreeMap::from([("guestSocket", SOCKET), ("hostSocket", forward.as_str())])],
        cpus: *cpus,
        memory: memory.map(|Size(bytes)| whole(bytes.get()).to_string()),
    };
    let mut printed = serde_json::to_string(&spec)?;
    printed.push('\n');
    Ok(printed)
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
        Installing,
    }
    const UNIX_PATH_MAX: usize = 104;
    const LONGEST_SOCK: &str = "ssh.sock.1234567890123456";
    let guest = match listing.filter(|printed| !printed.trim_ascii().is_empty()) {
        None if !needs => return Ok(None),
        None => Guest::Make,
        Some(printed) => {
            let Listed { status, cpus: listed, memory: held, param: Param { release } } = read(printed)?;
            let running = match status {
                Status::Running => true,
                Status::Stopped | Status::Broken if !needs => return Ok(None),
                Status::Stopped | Status::Broken => false,
                Status::Installing => return Err(DockerError::GuestInstalling { instance: LIMA_INSTANCE }),
            };
            let Docker { cpus, memory, start: _ } = docker;
            let edits = [
                cpus.filter(|count| count.get() != listed).map(|count| format!(".cpus = {count}")),
                memory.map(|Size(stated)| stated.get()).map(whole).filter(|&bytes| bytes != held).map(|bytes| format!(".memory = \"{bytes}\"")),
                match release.parse::<Version>() {
                    Ok(version) if version == RELEASE => None,
                    Ok(_) | Err(semver::Error { .. }) => Some(format!(".param.release = \"{RELEASE}\"")),
                },
            ];
            Guest::Made { running, edits: edits.into_iter().flatten().try_into_nonempty_iter().map(NonEmptyIterator::collect) }
        }
    };
    let socket = EngineHome::User(home).path(Location::Guest).join(LONGEST_SOCK);
    let bytes = home.as_os_str().len();
    let tail = socket.as_os_str().len().saturating_sub(bytes);
    (socket.as_os_str().len() < UNIX_PATH_MAX).then_some(Some(guest)).ok_or_else(|| DockerError::Home { home: home.to_owned(), bytes, longest: (UNIX_PATH_MAX - 1).saturating_sub(tail) })
}

#[must_use]
pub fn steps(guest: &Guest) -> Vec<Vec<&str>> {
    match guest {
        Guest::Make => vec![vec!["start", "--name", LIMA_INSTANCE, "--tty=false", "-"]],
        Guest::Made { running: true, edits: None } => Vec::new(),
        Guest::Made { running: false, edits: None } => vec![START.to_vec()],
        Guest::Made { running, edits: Some(edits) } => {
            let edit = iter::chain(["edit", "--tty=false"], edits.iter().flat_map(|change| ["--set", change.as_str()])).chain([LIMA_INSTANCE]).collect();
            iter::chain(running.then(|| vec!["stop", LIMA_INSTANCE]), [edit, START.to_vec()]).collect()
        }
    }
}

pub fn agent(home: &Path) -> Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, DockerError> {
    const LOCKF: Program = Program::absolute("/usr/bin/lockf");
    let text = |own| EngineHome::User(home).path(own).into_os_string().into_string().map_err(|unread| DockerError::NonUtf8Path { path: PathBuf::from(unread) });
    let (limactl, lima, bin, lock) = (text(Location::Limactl)?, text(Location::Directory(Directory::Lima))?, text(Location::Directory(Directory::Bin))?, text(Location::GuestLock)?);
    let id = Id::try_from(literal!(Name, "lima")).map_err(|refusal| DockerError::Refused(nev![refusal]))?;
    Ok(Daemon {
        id,
        command: CommandLine { program: LOCKF, arguments: iter::chain(["-k".to_owned(), lock, limactl], START.map(str::to_owned)).collect() },
        scope: Scope::User,
        env: BTreeMap::from([(literal!(VariableName, "LIMA_HOME"), lima), (literal!(VariableName, "PATH"), search_path(PathBuf::from(bin), OsStr::new(Os::Macos.default_path()))?.into_string().map_err(|path| DockerError::NonUtf8Path { path: path.into() })?)]),
        keep: Keep { start: Start::Login, restart: Restart::Always, .. },
        on: (),
        ..
    })
}

fn whole(bytes: u64) -> u64 { bytes.max(1 << 20).div_euclid(1 << 20) << 20 }

pub async fn listing(home: &Path, path: &OsStr) -> Result<Option<Vec<u8>>, DockerError> {
    let instance = EngineHome::User(home).path(Location::Guest);
    if fs_err::tokio::try_exists(&instance).await? {
        let runner = EngineHome::User(home).path(Location::Limactl);
        if !fs_err::tokio::try_exists(&runner).await? {
            return Err(DockerError::GuestRunner { instance, runner });
        }
        let mut command = limactl(home, path)?();
        let output = command.args(["list", "--format", "json", LIMA_INSTANCE]).output().await.map_err(|source| unrun(&command, source))?;
        ended(&command, output.status, &output.stderr)?;
        Ok((!output.stdout.trim_ascii().is_empty()).then_some(output.stdout))
    } else {
        Ok(None)
    }
}

pub async fn running(docker: &crate::endpoint::Docker) -> Result<Vec<String>, DockerError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    let mut names = Vec::with_capacity(listed.iter().filter_map(|held| held.names.as_ref()).map(Vec::len).sum());
    names.extend(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|mut name| {
        name.drain(..name.len() - name.trim_start_matches('/').len());
        name
    }));
    Ok(names)
}

pub async fn prepared(home: &Path) -> Result<String, NEVec<DockerError>> {
    let release: Option<(&str, [u8; 32])> = cfg_select! {
        all(target_os = "macos", target_arch = "aarch64") =>
            Some(("https://github.com/lima-vm/lima/releases/download/v2.3.1/lima-2.3.1-Darwin-arm64.tar.gz", hex_literal::hex!("79d2b6c357cfd1c4a93ead440d7f545c5b5e159d1c2090c4a2b418cfa4198bc1"))),
        all(target_os = "macos", target_arch = "x86_64") =>
            Some(("https://github.com/lima-vm/lima/releases/download/v2.3.1/lima-2.3.1-Darwin-x86_64.tar.gz", hex_literal::hex!("56a2c9f6a78267d333ebd48da3e254898dc5dce81eb16757e8908404de909baf"))),
        _ => None,
    };
    let (url, sha256) = release.ok_or(DockerError::GuestPlatform)?;
    let script = EngineHome::User(home).path(Location::Install);
    fs_err::tokio::create_dir_all(EngineHome::User(home).path(Location::Directory(Directory::Lima))).await.map_err(DockerError::from)?;
    let unpacked = installed(url, sha256, Packed::Tarball { root: EngineHome::User(home).path(Location::Data), member: "./bin/limactl" });
    let scripted = async {
        installed(SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() }).await?;
        fs_err::tokio::read_to_string(script).await.map_err(DockerError::from)
    };
    let (lima, install) = future::join(unpacked, scripted).await;
    Validated::from(lima).map2(Validated::from(install), |(), text| text).ok()
}

pub async fn carried(guest: &Guest, file: &str, home: &Path, path: &OsStr) -> Result<(), DockerError> {
    let input = match guest {
        Guest::Make => Stdio::piped,
        Guest::Made { running: true, edits: None } => return Ok(()),
        Guest::Made { .. } => Stdio::null,
    };
    let open = limactl(home, path)?;
    let ran = async |step: &[&str]| {
        let mut command = open();
        let mut child = command.args(step).stdin(input()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|source| unrun(&command, source))?;
        let fed = OptionFuture::from(child.stdin.take().map(async move |mut stdin| stdin.write_all(file.as_bytes()).await));
        let (output, written) = future::join(child.wait_with_output(), fed).await;
        let output = output?;
        ended(&command, output.status, &output.stderr)?;
        written.transpose()?;
        Ok::<_, DockerError>(())
    };
    stream::iter(steps(guest).into_iter().map(Ok))
        .try_for_each(async |step| match ran(&step).await {
            Err(failure) if matches!(guest, Guest::Made { running: true, edits: Some(_) }) && step.first() == Some(&"edit") => match ran(&START).await {
                Ok(()) => Err(failure),
                Err(restore) => Err(DockerError::GuestRecovery { failure: Box::new(failure), restore: Box::new(restore) }),
            },
            outcome => outcome,
        })
        .await
}

fn search_path(bin: PathBuf, path: &OsStr) -> Result<OsString, DockerError> {
    env::join_paths(iter::chain([bin.clone()], env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty()))).map_err(|source| DockerError::InvalidSearchPath { path: bin, source })
}

fn limactl(home: &Path, path: &OsStr) -> Result<impl Fn() -> Command, DockerError> {
    let user = EngineHome::User(home);
    let program = user.path(Location::Limactl);
    let lima = user.path(Location::Directory(Directory::Lima));
    let search = search_path(user.path(Location::Directory(Directory::Bin)), path)?;
    Ok(move || {
        let mut command = Command::new(&program);
        command.env("LIMA_HOME", &lima).env("PATH", &search).stdin(Stdio::null()).kill_on_drop(true);
        command
    })
}

fn unrun(command: &Command, source: io::Error) -> DockerError { DockerError::Unrun { command: format!("{:?}", command.as_std()), source } }

fn ended(command: &Command, status: ExitStatus, stderr: &[u8]) -> Result<(), DockerError> { status.success().ok_or_else(|| DockerError::ended(format!("{:?}", command.as_std()), status, stderr)) }
