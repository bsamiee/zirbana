use core::error::Error;
use core::time::Duration;
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends dbus-user-session libpam-systemd openssh-server sudo systemd-sysv \
    && useradd --create-home --shell /bin/bash trial && printf 'trial ALL=(ALL) NOPASSWD:ALL\\n' > /etc/sudoers.d/trial \
    && ln -s /dev/null /etc/systemd/system/systemd-sysctl.service
STOPSIGNAL SIGRTMIN+3
CMD [\"/sbin/init\"]
";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Running {
    id: String,
    image: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        for arguments in [["rm", "--force", "--volumes", self.id.as_str()].as_slice(), &["image", "rm", &self.image]] {
            drop(docker(arguments, ""));
        }
    }
}

#[derive(Debug)]
pub struct Container {
    running: Running,
    pub options: ClientConfig,
    pub host_key: PublicKey,
}

impl Container {
    pub async fn start() -> Result<(Self, Client), Box<dyn Error>> {
        const ENROLL: &str = "
            until systemctl is-active --quiet multi-user.target; do sleep 0.1; done
            install -d -m 700 -o trial /home/trial/.ssh
            install -m 600 -o trial /dev/stdin /home/trial/.ssh/authorized_keys
            cat /etc/ssh/ssh_host_ed25519_key.pub";
        let image = docker(&["build", "--quiet", "-"], IMAGE)?;
        let id = docker(&["run", "--detach", "--privileged", "--cgroupns=private", "--tmpfs=/run", "--tmpfs=/run/lock", "--tmpfs=/tmp", "--publish=127.0.0.1::22", &image], "")?;
        let running = Running { id, image };
        let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
        let host_key = PublicKey::from_openssh(&docker(&["exec", "--interactive", &running.id, "sh", "-c", ENROLL], &login.public_key().to_openssh()?)?)?;
        let port = docker(&["port", &running.id, "22/tcp"], "")?.rsplit(':').next().ok_or("docker published no port")?.parse()?;
        let options = ClientConfig::new("127.0.0.1".into(), port, "trial".into(), Auth::Key(Arc::new(login)), HostKeyPolicy::Known(host_key.clone()));
        let container = Self { running, options: ClientConfig { timeout: Some(Duration::from_secs(10)), ..options }, host_key };
        let client = container.connect().await?;
        Ok((container, client))
    }

    pub async fn connect(&self) -> Result<Client, SshError> { Client::open(self.options.clone()).await }

    pub fn exec(&self, command: &[&str]) -> io::Result<String> { docker(&[&["exec", self.running.id.as_str()], command].concat(), "") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn docker(arguments: &[&str], input: &str) -> io::Result<String> {
    let mut child = Command::new("docker").args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    child.stdin.take().map(|mut stdin| stdin.write_all(input.as_bytes())).transpose()?;
    let output = child.wait_with_output()?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_ascii().to_owned();
    if output.status.success() { Ok(text(&output.stdout)) } else { Err(io::Error::other(format!("docker {}: {}", arguments.join(" "), text(&output.stderr)))) }
}
