use semver::Version;

use crate::docker::access::RELEASE;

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
    Group,
    Git,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub docker: Option<String>,
    pub login: Login,
    pub git: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn baseline(held: &Held) -> Vec<Step> {
    let docker = match held.docker.as_deref().map(Version::parse) {
        None | Some(Err(semver::Error { .. })) => Some(Step::Docker),
        Some(Ok(found)) => found.cmp_precedence(&RELEASE).is_lt().then_some(Step::Docker),
    };
    let group = match held.login {
        Login::Ungrouped => Some(Step::Group),
        Login::Root | Login::Grouped => None,
    };
    let git = (!held.git).then_some(Step::Git);
    [docker, group, git].into_iter().flatten().collect()
}
