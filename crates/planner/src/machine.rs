use semver::Version;

use crate::access::RELEASE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub docker: Option<String>,
    pub root: bool,
    pub grouped: bool,
    pub git: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Docker,
    Group,
    Git,
}

#[must_use]
pub fn baseline(held: &Held) -> Vec<Step> {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 203: a release `semver` reads no version of is installed over, as an older one is"))]
    let older = |release: &str| Version::parse(release).ok().zip(Version::parse(RELEASE).ok()).is_none_or(|(found, pinned)| found < pinned);
    let docker = held.docker.as_deref().is_none_or(older).then_some(Step::Docker);
    let group = (!held.root && !held.grouped).then_some(Step::Group);
    [docker, group, (!held.git).then_some(Step::Git)].into_iter().flatten().collect()
}
