//! The baseline of a machine under `'machine'`, row 02 of `docs/ARCHITECTURE.md` section 02.2: what one converge path over SSH brings a rented
//! and an owned machine to (`docs/DESIGN.md` sections 07.1 and 07.2).
//!
//! Docker Engine at the release the engine pins by Docker's own script (decision 203), the login user in group `docker` with a new connection
//! after it, and Git, which Docker's builder fetches a build's input with. The engine's own copy and the `tend` system timer are the
//! [`crate::plan::Install`] of system scope (decisions 205, 251, 488, 489, and 514), and a declared daemon's units the supervisor's plan of that
//! machine: each is read back from the machine by the next plan, as `docker version`, the groups of `id -nG`, `command -v git`, and the bytes of
//! each file the engine writes, so no record beside them restates what the machine says.

use semver::Version;

use crate::access::RELEASE;

/// What a driver read of a machine's baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The release Docker's daemon answers, none where no daemon answers.
    pub docker: Option<String>,
    /// Whether `id -nG` lists group `docker` for the login user.
    pub grouped: bool,
    /// Whether `command -v git` finds Git.
    pub git: bool,
}

/// One step of a machine's baseline, in the order a converge carries them out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Docker's script at its pin, run at [`RELEASE`] over the release the machine held, none where no daemon answered.
    Docker {
        held: Option<String>,
    },
    /// The login user joins group `docker`, and the engine connects again, since a connection keeps the groups its login gave it.
    Group,
    Git,
}

/// The steps that bring a machine logged into as `user` from what it holds to its baseline.
///
/// Docker is installed where no daemon answers or one answers a release older than [`RELEASE`], or one of no release `semver` reads, and a
/// newer one stays, since the script leaves Docker's repository so a system upgrade raises it (decision 203). `root` reaches Docker's socket
/// with no group, and any other user joins `docker` where `id -nG` lists none.
#[must_use]
pub fn baseline(user: &str, held: &Held) -> Vec<Step> {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 203: a release `semver` reads no version of is installed over, as an older one is"))]
    let older = |release: &str| Version::parse(release).ok().zip(Version::parse(RELEASE).ok()).is_none_or(|(found, pinned)| found < pinned);
    let docker = held.docker.as_deref().is_none_or(older).then(|| Step::Docker { held: held.docker.clone() });
    let group = (user != "root" && !held.grouped).then_some(Step::Group);
    [docker, group, (!held.git).then_some(Step::Git)].into_iter().flatten().collect()
}
