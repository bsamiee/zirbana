use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nonempty_collections::{IntoIteratorExt as _, NEVec, NonEmptyIterator, nev};
use semver::Version;
use serde::Deserialize;
use serde_json::json;
use zirbana_document::{CommandLine, Daemon, Docker, Id, Os, Program, Restart, Scope, Size, Start, literal, read};
use zirbana_plan::Keep;
use zirbana_plan::folder::{EngineHome, GUEST, Own, Subfolder, kept};

use crate::PlannerError;
use crate::docker::access::RELEASE;
use crate::docker::{FORWARDED, SOCKET};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const LISTED: [&str; 3] = ["list", "--json", GUEST];

const START: [&str; 3] = ["start", "--tty=false", GUEST];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    Make,
    Made { running: bool, edits: Option<NEVec<String>> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn file(docker: &Docker, processors: NonZero<usize>, memory: NonZero<u64>, script: &str) -> String {
    const IMAGES: &str = "template:_images/debian-13";
    const INSTALL: &str = "/usr/local/lib/zirbana/install.sh";
    let Docker { cpus, memory: stated, start: _ } = docker;
    let raise = format!(
        "#!/bin/sh\nset -eu\n\
         case \"$(dpkg-query -W -f '${{Version}}' docker-ce 2>/dev/null || true)\" in 5:\"$PARAM_release\"-*) exit 0 ;; esac\n\
         sh {INSTALL} --version \"$PARAM_release\"\n"
    );
    let file = json!({
        "vmType": "vz",
        "base": IMAGES,
        "cpus": cpus.map_or(processors.get(), |count| count.get().into()),
        "memory": whole(stated.map_or(memory.get() / 2, |Size(bytes)| bytes.get())).to_string(),
        "containerd": { "system": false, "user": false },
        "param": { "release": RELEASE.to_string() },
        "provision": [
            { "mode": "data", "path": INSTALL, "content": script, "permissions": "755" },
            { "mode": "system", "script": raise },
            {
                "mode": "yq",
                "path": "/etc/systemd/system/docker.socket.d/override.conf",
                "format": "ini",
                "expression": ".Socket.SocketUser=\"{{.User}}\"",
            },
        ],
        "hostResolver": { "hosts": { "host.docker.internal": "host.lima.internal" } },
        "portForwards": [{ "guestSocket": SOCKET, "hostSocket": format!("{{{{.Dir}}}}/{FORWARDED}") }],
    });
    format!("{file:#}\n")
}

pub fn guest(docker: &Docker, home: &Path, listing: Option<&[u8]>, needs: bool) -> Result<Option<Guest>, PlannerError> {
    #[derive(Deserialize)]
    struct Listed {
        status: Status,
        cpus: u16,
        memory: u64,
        param: Param,
    }
    #[derive(Deserialize)]
    struct Param {
        release: String,
    }
    #[derive(Deserialize)]
    enum Status {
        Running,
        Stopped,
        Broken,
    }
    const UNIX_PATH_MAX: usize = 104;
    const LONGEST_SOCK: &str = "ssh.sock.1234567890123456";
    let guest = match listing {
        None => Guest::Make,
        Some(printed) => {
            let Listed { status, cpus: listed, memory: held, param: Param { release } } = read(printed)?;
            let Docker { cpus, memory, start: _ } = docker;
            #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A listed release that reads as no version is one the pin raises, so its parse failure is itself the edit"))]
            let raised = match release.parse::<Version>() {
                Ok(version) => version != RELEASE,
                Err(semver::Error { .. }) => true,
            };
            let edits = [
                cpus.filter(|count| count.get() != listed).map(|count| format!(".cpus = {count}")),
                memory.map(|Size(stated)| stated.get()).map(whole).filter(|bytes| *bytes != held).map(|bytes| format!(".memory = \"{bytes}\"")),
                raised.then(|| format!(".param.release = \"{RELEASE}\"")),
            ];
            let running = match status {
                Status::Running => true,
                Status::Stopped | Status::Broken => false,
            };
            Guest::Made { running, edits: edits.into_iter().flatten().try_into_nonempty_iter().map(NonEmptyIterator::collect) }
        }
    };
    let acts = needs
        || match &guest {
            Guest::Make => false,
            Guest::Made { running, edits: _ } => *running,
        };
    if !acts {
        return Ok(None);
    }
    let (socket, bytes) = (kept(EngineHome::User(home), Own::Guest).join(LONGEST_SOCK), home.as_os_str().len());
    let tail = socket.as_os_str().len() - bytes;
    (socket.as_os_str().len() < UNIX_PATH_MAX).ok_or_else(|| PlannerError::Home { home: home.to_owned(), bytes, longest: UNIX_PATH_MAX - 1 - tail })?;
    Ok(Some(guest))
}

#[must_use]
pub fn steps(guest: &Guest) -> Vec<Vec<&str>> {
    match guest {
        Guest::Make => vec![vec!["start", "--name", GUEST, "--tty=false", "-"]],
        Guest::Made { running: true, edits: None } => Vec::new(),
        Guest::Made { running: false, edits: None } => vec![START.to_vec()],
        Guest::Made { running, edits: Some(edits) } => {
            let edit = iter::chain(["edit", "--tty=false"], edits.iter().flat_map(|change| ["--set", change.as_str()])).chain([GUEST]).collect();
            iter::chain(running.then(|| vec!["stop", GUEST]), [edit, START.to_vec()]).collect()
        }
    }
}

pub fn agent(home: &Path) -> Result<Daemon<Keep, Scope>, PlannerError> {
    const LOCKF: Program = Program::absolute("/usr/bin/lockf");
    let text = |own| kept(EngineHome::User(home), own).into_os_string().into_string().map_err(|unread| PlannerError::Path { path: PathBuf::from(unread) });
    let (limactl, lima, bin, lock) = (text(Own::Limactl)?, text(Own::In(Subfolder::Lima))?, text(Own::In(Subfolder::Bin))?, text(Own::GuestLock)?);
    let id = Id::try_from(literal!(Name, "lima")).map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(nev![refusal])))?;
    Ok(Daemon {
        id,
        command: CommandLine { program: LOCKF, arguments: iter::chain(["-k".to_owned(), lock, limactl], START.map(str::to_owned)).collect() },
        scope: Scope::User,
        env: BTreeMap::from([(literal!(VariableName, "LIMA_HOME"), lima), (literal!(VariableName, "PATH"), format!("{bin}:{}", Os::Macos.default_path()))]),
        keep: Keep { start: Start::Login, restart: Restart::Always, .. },
        on: (),
        ..
    })
}

fn whole(bytes: u64) -> u64 { bytes.max(bytesize::MIB) / bytesize::MIB * bytesize::MIB }
