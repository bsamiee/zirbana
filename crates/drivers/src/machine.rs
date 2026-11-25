//! The machine driver, row 02 of `docs/ARCHITECTURE.md` section 02.2: a machine's baseline read and converged over its one SSH connection.
//!
//! It reads what `zirbana_planner::machine::baseline` plans from, and carries out each step it plans: Docker's own install script fetched here at
//! its pin with its hash checked and run there at the pinned release (decision 203), the login user added to group `docker` and the machine
//! reached again, and Git from the machine's own package manager, the one Docker's script installs through. Each command that needs root runs
//! through `sudo -n`, as `root` and a user with passwordless sudo alike (`docs/DESIGN.md` section 07.2).

use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::machine::{Held, Step};

use crate::docker::DriverError;
use crate::fetch::fetched;
use crate::ssh::{self, Machine, MachineError, succeeded};

/// What a machine holds of its baseline: the release its Docker daemon answers, its login user's id and groups, and Git.
pub async fn held(machine: &Machine) -> Result<Held, MachineError> {
    const USER: &str = "id -u && id -nG";
    let docker = ssh::ran(machine, "sudo -n docker version --format '{{.Server.Version}}'", &b""[..]).await?;
    let user = succeeded(machine, USER, ssh::ran(machine, USER, &b""[..]).await?)?;
    let git = ssh::ran(machine, "command -v git", &b""[..]).await?;
    // `id -u` prints the id on the first line, and `id -nG` the groups on the second.
    let mut lines = user.out.split(|byte| *byte == b'\n');
    Ok(Held {
        docker: (docker.status == 0).then(|| String::from_utf8_lossy(&docker.out).trim().to_owned()),
        root: lines.next() == Some(b"0"),
        grouped: lines.next().is_some_and(|groups| groups.split(u8::is_ascii_whitespace).any(|group| group == b"docker")),
        git: git.status == 0,
    })
}

/// Carries out each step of a machine's baseline in order, and gives the connection that holds what they made.
///
/// That is the same one, or a new one once the user joined group `docker`, since a connection keeps the groups its login gave it
/// (`docs/DESIGN.md` section 07.1).
///
/// Docker's script is fetched once a step needs it, staged on the machine under a name `mktemp` draws, run there as root with `--version`, and
/// removed whatever it ended with, its standard input closed so no package manager it runs reads from it. Git comes from `apt-get` where the
/// machine holds it and from `dnf` otherwise, the two families Docker's script installs on.
pub async fn converged(mut machine: Machine, steps: &[Step]) -> Result<Machine, DriverError> {
    for step in steps {
        match step {
            Step::Docker => {
                let mut script = Vec::new();
                fetched(SCRIPT, SCRIPT_SHA256, &mut script).await?;
                let line = format!(r#"staged=$(mktemp) && cat > "$staged" && sudo -n sh "$staged" --version {RELEASE} < /dev/null; ended=$?; rm -f "$staged"; exit $ended"#);
                succeeded(&machine, &line, ssh::ran(&machine, &line, script.as_slice()).await?)?;
            }
            Step::Group => {
                let line = shlex::try_join(["sudo", "-n", "usermod", "-aG", "docker", &machine.user]).map_err(MachineError::from)?;
                succeeded(&machine, &line, ssh::ran(&machine, &line, &b""[..]).await?)?;
                machine = ssh::again(&machine).await?;
            }
            Step::Git => {
                let line = "if command -v apt-get > /dev/null; then sudo -n apt-get update -qq && sudo -n env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git; \
                            else sudo -n dnf install -y -q git; fi < /dev/null";
                succeeded(&machine, line, ssh::ran(&machine, line, &b""[..]).await?)?;
            }
        }
    }
    Ok(machine)
}
