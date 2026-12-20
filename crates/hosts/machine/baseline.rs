use semver::Version;
use zirbana_docker::access::{GROUP, Provision, RELEASE, provisioned};
use zirbana_ssh::exec::Privilege;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;

use crate::error::MachineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Root,
    Grouped,
    Direct,
    Ungrouped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Docker(Provision),
    Git,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerInstallation {
    pub release: Version,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Baseline {
    pub docker: Option<DockerInstallation>,
    pub login: Login,
    pub git: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Baseline {
    pub async fn observe(machine: &Connection) -> Result<Self, MachineError> {
        const PROBE: &str = concat!(
            r#"u=$(id -u) || exit $?; g=; [ "$u" = 0 ] || g=$(id -nG) || exit $?; "#,
            r#"v=; r=0; d=0; command -v docker >/dev/null 2>&1 && { rc=0; "#,
            r#"v=$(docker version --format "{{if .Server}}{{.Server.Version}}{{else}}{{.Client.Version}}{{end}}") || rc=$?; [ -n "$v" ] || exit "$rc"; "#,
            r#"[ "$rc" -eq 0 ] && d=1; { [ "$d" -eq 1 ] || systemctl is-active --quiet docker.service docker.socket 2>/dev/null; } && r=1; }; "#,
            r#"command -v git >/dev/null 2>&1 && k=1 || k=0; printf "%s\0" "$u" "$g" "$v" "$r" "$d" "$k""#,
        );
        let output = machine.exec(["sh", "-c", PROBE], b"", Privilege::Login).await?;
        let malformed = |field| MachineError::Reading { host: machine.host().to_owned(), field };
        let fields = str::from_utf8(&output).map_err(|_| malformed("machine baseline"))?;
        let mut fields = fields.strip_suffix('\0').ok_or_else(|| malformed("machine baseline"))?.split('\0');
        let [user, groups, release, running, direct, git] = fields.next_chunk().map_err(|_| malformed("machine baseline"))?;
        fields.next().is_none().ok_or_else(|| malformed("machine baseline"))?;
        let uid = user.trim_ascii().parse::<u32>().map_err(|source| MachineError::Uid { host: machine.host().to_owned(), printed: user.to_owned(), source })?;
        let flag = |value, field| match value {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err(malformed(field)),
        };
        let running = flag(running, "Docker service state")?;
        let docker = match release.trim_ascii() {
            "" => None,
            release => Some(DockerInstallation {
                release: Version::parse(release).map_err(|source| MachineError::DockerRelease { host: machine.host().to_owned(), printed: release.to_owned(), source })?,
                running,
            }),
        };
        let direct = flag(direct, "Docker connection")?;
        Ok(Self {
            docker,
            login: match uid {
                0 => Login::Root,
                _ if groups.split_ascii_whitespace().any(|group| group == GROUP) => Login::Grouped,
                _ if direct => Login::Direct,
                _ => Login::Ungrouped,
            },
            git: flag(git, "Git presence")?,
        })
    }

    #[must_use]
    pub fn preparation(&self) -> Preparation {
        let docker = match &self.docker {
            Some(DockerInstallation { release, running }) if release.cmp_precedence(&RELEASE).is_ge() => (!running).then_some(Change::Docker(Provision::Start)),
            None | Some(DockerInstallation { release: _, running: _ }) => Some(Change::Docker(Provision::Install)),
        };
        let join = match self.login {
            Login::Ungrouped => Some(Change::Docker(Provision::Join)),
            Login::Root | Login::Grouped | Login::Direct => None,
        };
        Preparation([docker, join, (!self.git).then_some(Change::Git)].into_iter().flatten().collect())
    }
}

pub async fn install_git(machine: &Connection) -> Result<(), SshError> {
    const INSTALL: &str = concat!(
        r#"command -v git >/dev/null 2>&1 && exit 0; manager=$(command -v apt-get || command -v dnf || command -v yum || command -v apk || command -v zypper || command -v pacman); "#,
        r#"case "${manager##*/}" in apt-get) apt-get update -qq && DEBIAN_FRONTEND=noninteractive exec apt-get install -y -qq git;; "#,
        r#"dnf|yum) exec "$manager" install -y -q git;; apk) exec apk add git;; "#,
        r#"zypper) exec zypper --non-interactive install git;; pacman) exec pacman --noconfirm --needed -S git;; "#,
        r#"*) printf '%s\n' 'Git is missing and this Linux package manager is unsupported' >&2; exit 1;; esac"#,
    );
    match machine.run(["sh", "-c", "command -v git"], &[], Privilege::Login).await?.status {
        0 => Ok(()),
        _ => machine.exec(["sh", "-c", INSTALL], &[], Privilege::Root).await.map(drop),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preparation(Vec<Change>);

impl Preparation {
    pub fn changes(&self) -> &[Change] { &self.0 }

    pub async fn apply(&self, mut machine: Connection) -> Result<Connection, MachineError> {
        for (index, &change) in self.0.iter().enumerate() {
            machine = match change {
                Change::Docker(provision) => provisioned(machine, provision).await.map_err(MachineError::from),
                Change::Git => install_git(&machine).await.map(|()| machine).map_err(MachineError::from),
            }
            .map_err(|source| MachineError::Preparation { change, completed: self.0[..index].to_vec(), source: Box::new(source) })?;
        }
        Ok(machine)
    }
}
