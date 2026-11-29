use semver::Version;

use crate::docker::access::{GROUP, RELEASE};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Root,
    Grouped,
    Ungrouped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Docker,
    Start,
    Group,
    Git,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub login: Vec<u8>,
    pub release: Vec<u8>,
    pub running: u32,
    pub git: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Docker {
    pub release: String,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub docker: Option<Docker>,
    pub login: Login,
    pub git: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn held(read: &Read) -> Held {
    let Read { login: printed, release, running, git } = read;
    let mut lines = printed.split(|byte| *byte == b'\n');
    let login = match (lines.next(), lines.next()) {
        (Some(b"0"), _) => Login::Root,
        (_, Some(groups)) if groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes()) => Login::Grouped,
        (_, _) => Login::Ungrouped,
    };
    let release = String::from_utf8_lossy(release.trim_ascii()).into_owned();
    let docker = (!release.is_empty()).then_some(Docker { release, running: *running == 0 });
    Held { docker, login, git: *git == 0 }
}

#[must_use]
pub fn baseline(held: &Held) -> Vec<Step> {
    let docker = match held.docker.as_ref().map(|Docker { release, running }| (Version::parse(release), *running)) {
        None | Some((Err(semver::Error { .. }), _)) => Some(Step::Docker),
        Some((Ok(found), _)) if found.cmp_precedence(&RELEASE).is_lt() => Some(Step::Docker),
        Some((Ok(_), false)) => Some(Step::Start),
        Some((Ok(_), true)) => None,
    };
    let group = match held.login {
        Login::Ungrouped => Some(Step::Group),
        Login::Root | Login::Grouped => None,
    };
    let git = (!held.git).then_some(Step::Git);
    [docker, group, git].into_iter().flatten().collect()
}
