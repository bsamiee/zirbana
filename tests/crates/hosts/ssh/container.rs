use core::{error::Error, net::SocketAddr, num::NonZero, time::Duration};
use std::io;

use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana_docker_tests::{docker, image, unique_name};
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{Client, ClientConfig, SshError};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = r#"ARG BASE
FROM $BASE
RUN case "$(command -v apt-get dnf)" in \
        */apt-get) apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends libpam-systemd openssh-server sudo systemd-sysv ;; \
        */dnf) dnf --assumeyes --setopt=install_weak_deps=False install e2fsprogs findutils openssh-server sudo systemd util-linux ;; \
    esac \
    && useradd --create-home --shell /bin/bash trial \
    && printf '%s\n' 'Defaults:trial secure_path=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin' 'trial ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/trial \
    && ln -sf /dev/null /etc/systemd/system/systemd-sysctl.service \
    && chmod u+r /etc/shadow
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Container {
    name: String,
    pub options: ClientConfig,
    pub host_key: PublicKey,
}

impl Container {
    pub async fn start() -> Result<(Self, Client), Box<dyn Error>> { Self::on("debian").await }

    pub async fn on(system: &str) -> Result<(Self, Client), Box<dyn Error>> { Self::launch(system, &[]).await }

    pub async fn sharing_mounts(path: &str) -> Result<(Self, Client), Box<dyn Error>> {
        Self::launch("debian", &["--mount", &format!("type=bind,src={path},dst={path},bind-propagation=rshared")]).await
    }

    async fn launch(system: &str, mounts: &[&str]) -> Result<(Self, Client), Box<dyn Error>> {
        const ENROLL: &str = "
            until systemctl is-active --quiet multi-user.target; do sleep 0.1; done
            install -d -m 700 -o trial /home/trial/.ssh
            install -m 600 -o trial /dev/stdin /home/trial/.ssh/authorized_keys
            cat /etc/ssh/ssh_host_ed25519_key.pub";
        let name = unique_name("zirbana-ssh")?;
        docker(&["build", "--progress=plain", "--build-arg", &format!("BASE={}", image(system)?), "--label", &name, "--tag", &name, "-"], IMAGE)?;
        let run = ["run", "--detach", "--name", &name, "--privileged", "--cgroupns=private", "--tmpfs=/run", "--tmpfs=/run/lock", "--tmpfs=/tmp", "--publish=127.0.0.1::22"];
        docker(&[run.as_slice(), mounts, &[name.as_str()]].concat(), "")?;
        let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
        let host_key = PublicKey::from_openssh(&docker(&["exec", "--interactive", &name, "sh", "-c", ENROLL], &login.public_key().to_openssh()?)?)?;
        let address = docker(&["port", &name, "22/tcp"], "")?.parse::<SocketAddr>()?;
        let trust = Trust::Keys(HostKeys { keys: vec![host_key.clone()], .. });
        let port = NonZero::try_from(address.port())?;
        let options = ClientConfig { host: address.ip().to_string().into(), port, user: "trial".into(), auth: login.into(), trust, timeout: Duration::from_secs(10), .. };
        let container = Self { name, options, host_key };
        let client = container.connect().await?;
        Ok((container, client))
    }

    pub async fn restart(&mut self) -> Result<Client, Box<dyn Error>> {
        docker(&["wait", &self.name], "")?;
        docker(&["start", &self.name], "")?;
        self.exec(&["sh", "-c", "until systemctl is-active --quiet multi-user.target; do sleep 0.1; done"])?;
        self.options.port = NonZero::try_from(docker(&["port", &self.name, "22/tcp"], "")?.parse::<SocketAddr>()?.port())?;
        Ok(self.connect().await?)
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
