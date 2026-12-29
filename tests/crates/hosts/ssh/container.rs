use core::{error::Error, net::SocketAddr, num::NonZero, time::Duration};
use std::{io, sync::Arc};

use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana_docker_tests::{docker, named};
use zirbana_ssh::{Client, ClientConfig, SshError, authentication::Auth, host_keys::HostKeyPolicy};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends libpam-systemd openssh-server sudo systemd-sysv \
    && useradd --create-home --shell /bin/bash trial && printf 'trial ALL=(ALL) NOPASSWD:ALL\\n' > /etc/sudoers.d/trial \
    && ln -s /dev/null /etc/systemd/system/systemd-sysctl.service
STOPSIGNAL SIGRTMIN+3
CMD [\"/sbin/init\"]
";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Container {
    name: String,
    pub options: ClientConfig,
    pub host_key: PublicKey,
}

impl Container {
    pub async fn start() -> Result<(Self, Client), Box<dyn Error>> { Self::launch(&[]).await }

    pub async fn sharing_mounts(path: &str) -> Result<(Self, Client), Box<dyn Error>> { Self::launch(&["--mount", &format!("type=bind,src={path},dst={path},bind-propagation=rshared")]).await }

    async fn launch(mounts: &[&str]) -> Result<(Self, Client), Box<dyn Error>> {
        const ENROLL: &str = "
            until systemctl is-active --quiet multi-user.target; do sleep 0.1; done
            install -d -m 700 -o trial /home/trial/.ssh
            install -m 600 -o trial /dev/stdin /home/trial/.ssh/authorized_keys
            cat /etc/ssh/ssh_host_ed25519_key.pub";
        let name = named("zirbana-ssh")?;
        docker(&["build", "--progress=plain", "--label", &name, "--tag", &name, "-"], IMAGE)?;
        let run = ["run", "--detach", "--name", &name, "--privileged", "--cgroupns=private", "--tmpfs=/run", "--tmpfs=/run/lock", "--tmpfs=/tmp", "--publish=127.0.0.1::22"];
        docker(&[run.as_slice(), mounts, &[name.as_str()]].concat(), "")?;
        let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
        let host_key = PublicKey::from_openssh(&docker(&["exec", "--interactive", &name, "sh", "-c", ENROLL], &login.public_key().to_openssh()?)?)?;
        let address = docker(&["port", &name, "22/tcp"], "")?.parse::<SocketAddr>()?;
        let policy = HostKeyPolicy { keys: vec![host_key.clone()], ..HostKeyPolicy::default() };
        let options = ClientConfig::new(address.ip().to_string().into(), NonZero::try_from(address.port())?, "trial".into(), Auth::Key(Arc::new(login)), policy);
        let container = Self { name, options: ClientConfig { timeout: Some(Duration::from_secs(10)), ..options }, host_key };
        let client = container.connect().await?;
        Ok((container, client))
    }

    pub async fn connect(&self) -> Result<Client, SshError> { Client::open(self.options.clone()).await }

    pub fn mount_ext4(&self, image: &str, path: &str) -> io::Result<String> {
        const MOUNT: &str = r#"
            truncate -s 32M "$1"
            mkfs.ext4 -q -F "$1"
            mount -o loop "$1" "$2"
            blkid -p -s UUID -o value "$1""#;
        self.exec(&["sh", "-ec", MOUNT, "sh", image, path])
    }

    pub fn configure(&self, setting: &str, authority: &str) -> io::Result<()> {
        const CONFIGURE: &str = r#"printf '%s\n' "$1" > /etc/ssh/sshd_config.d/trial.conf && printf '%s\n' "$2" > /etc/ssh/authority.pub && systemctl restart ssh.service"#;
        self.exec(&["sh", "-c", CONFIGURE, "sh", setting, authority]).map(drop)
    }

    pub fn exec(&self, command: &[&str]) -> io::Result<String> { docker(&[&["exec", self.name.as_str()], command].concat(), "") }

    pub fn pause(&self) -> io::Result<()> { docker(&["pause", &self.name], "").map(drop) }
}
