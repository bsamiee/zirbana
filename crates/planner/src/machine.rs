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
    Start,
    Group,
    Git,
}

// --- [MODELS] --------------------------------------------------------------------------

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
