use zirbana_planner::docker::access::{GROUP, RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::machine::{Held, Login, Step};

use crate::docker::DriverError;
use crate::fetch::fetched;
use crate::ssh::{self, Machine, MachineError, succeeded};

pub async fn held(machine: &Machine) -> Result<Held, MachineError> {
    const USER: &str = "id -u && id -nG";
    let docker = ssh::ran(machine, "sudo -n docker version --format '{{.Server.Version}}'", &b""[..]).await?;
    let user = succeeded(machine, USER, ssh::ran(machine, USER, &b""[..]).await?)?;
    let git = ssh::ran(machine, "command -v git", &b""[..]).await?;
    let mut lines = user.out.split(|byte| *byte == b'\n');
    let (root, grouped) = (lines.next() == Some(b"0"), lines.next().is_some_and(|groups| groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes())));
    let login = match (root, grouped) {
        (true, _) => Login::Root,
        (false, true) => Login::Grouped,
        (false, false) => Login::Ungrouped,
    };
    Ok(Held { docker: (docker.status == 0).then(|| String::from_utf8_lossy(&docker.out).trim().to_owned()), login, git: git.status == 0 })
}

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
                let line = shlex::try_join(["sudo", "-n", "usermod", "-aG", GROUP, &machine.user]).map_err(MachineError::from)?;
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
