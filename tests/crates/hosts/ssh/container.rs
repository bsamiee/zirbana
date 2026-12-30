use core::{error::Error, net::SocketAddr, num::NonZero, time::Duration};
use std::io;

use futures::future::join_all;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use zirbana_docker_tests::{Launch, Network, SystemContainer, build_image, docker, image, mount_disk, unique_name};
use zirbana_ssh::authentication::public_key;
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{Client, ClientConfig, SshError, wait_for_login};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = r#"ARG BASE
FROM $BASE AS server
RUN case "$(command -v apt-get dnf)" in \
        */apt-get) apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends libpam-systemd openssh-server sudo systemd-sysv ;; \
        */dnf) dnf --assumeyes --setopt=install_weak_deps=False install e2fsprogs findutils openssh-server sudo systemd util-linux ;; \
    esac \
    && ln -sf /dev/null /etc/systemd/system/systemd-sysctl.service \
    && chmod u+r /etc/shadow
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]

FROM server AS enrolled
RUN useradd --create-home --shell /bin/bash trial \
    && printf '%s\n' 'Defaults:trial secure_path=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin' 'trial ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/trial

FROM server AS ordered
COPY <<'SETTINGS' /etc/cloud/cloud.cfg.d/99-container.cfg
datasource_list: [NoCloud]
datasource: { NoCloud: { fs_label: null } }
locale: false
network: { config: disabled }
preserve_hostname: true
SETTINGS
COPY <<'IDENTITY' /var/lib/cloud/seed/nocloud/meta-data
instance-id: first
IDENTITY
RUN case "$(command -v apt-get dnf)" in \
        */apt-get) DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends --option Dpkg::Options::=--force-confold cloud-init lsb-release ;; \
        */dnf) dnf --assumeyes --setopt=install_weak_deps=False install cloud-init ;; \
    esac \
    && rm -f /etc/ssh/ssh_host_*
CMD ["/bin/sh", "-c", "cd /var/lib/cloud/seed/nocloud && printf %s \"$USER_DATA\" >user-data && printf %s \"$VENDOR_DATA\" >vendor-data && unset USER_DATA VENDOR_DATA && exec /sbin/init"]
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Order<'case> {
    pub system: &'case str,
    pub user: &'case str,
    pub port: NonZero<u16> = const { NonZero::new(22).unwrap() },
    pub vendor_data: &'case str = "",
}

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
        let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
        let (name, address) = boot(system, "enrolled", &[&["--publish=127.0.0.1::22"], mounts].concat())?;
        let host_key = PublicKey::from_openssh(&docker(&["exec", "--interactive", &name, "sh", "-c", ENROLL], &login.public_key().to_openssh()?)?)?;
        let trust = Trust::Keys(HostKeys { keys: vec![host_key.clone()], .. });
        let port = NonZero::try_from(address.port())?;
        let options = ClientConfig { host: address.ip().to_string().into(), port, user: "trial".into(), auth: login.into(), trust, timeout: Duration::from_secs(10), .. };
        let container = Self { name, options, host_key };
        let client = container.connect().await?;
        Ok((container, client))
    }

    pub async fn order(Order { system, user, port, vendor_data }: Order<'_>, user_data: impl FnOnce(&str) -> String) -> Result<(Self, Client), Box<dyn Error>> {
        const FIRST_BOOT: Duration = Duration::from_secs(60);
        let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
        let user_data = user_data(&login.public_key().to_openssh()?);
        let options = [format!("--publish=127.0.0.1::{port}"), format!("--env=USER_DATA={user_data}"), format!("--env=VENDOR_DATA={vendor_data}")];
        let (name, address) = boot(system, "ordered", &options.each_ref().map(String::as_str))?;
        let (host, port, trust) = (address.ip().to_string().into(), NonZero::try_from(address.port())?, Trust::FirstUse { revoked: Vec::new() });
        let options = ClientConfig { host, port, user: user.into(), auth: login.into(), trust, timeout: Duration::from_secs(10), .. };
        let is_early = |error: &SshError| error.is_login_refused() || error.is_retryable();
        let report = || docker(&["exec", &name, "sh", "-c", "cloud-init status --long || :"], "").unwrap_or_else(|error| error.to_string());
        let client = wait_for_login(FIRST_BOOT, || Client::open(options.clone()), is_early).await.map_err(|error| format!("{error}\n{}", report()))?;
        let host_key = client.host_key().clone();
        let trust = Trust::Keys(HostKeys { keys: vec![host_key.clone()], .. });
        Ok((Self { name, options: ClientConfig { trust, ..options }, host_key }, client))
    }

    pub async fn restart(&mut self) -> Result<Client, Box<dyn Error>> {
        docker(&["wait", &self.name], "")?;
        docker(&["start", &self.name], "")?;
        self.booted().await
    }

    pub async fn reboot(&mut self) -> Result<Client, Box<dyn Error>> {
        docker(&["restart", "--timeout=60", &self.name], "")?;
        self.booted().await
    }

    async fn booted(&mut self) -> Result<Client, Box<dyn Error>> {
        self.exec(&["sh", "-c", "until systemctl is-active --quiet multi-user.target; do sleep 0.1; done"])?;
        self.options.port = NonZero::try_from(published(&self.name)?.port())?;
        Ok(self.connect().await?)
    }

    pub async fn connect(&self) -> Result<Client, SshError> { Client::open(self.options.clone()).await }

    pub fn mount_disk(&self, format: &[&str], path: &str) -> io::Result<String> {
        const DISK: &str = "/disk";
        self.exec(&["truncate", "--size=512M", DISK])?;
        self.exec(&[format, &[DISK]].concat())?;
        mount_disk(&self.name, DISK, path)?;
        self.exec(&["blkid", "-p", "-s", "UUID", "-o", "value", DISK])
    }

    pub fn configure(&self, setting: &str, authority: &str) -> io::Result<()> {
        const CONFIGURE: &str = r#"printf '%s\n' "$1" > /etc/ssh/sshd_config.d/trial.conf && printf '%s\n' "$2" > /etc/ssh/authority.pub && systemctl restart ssh.service"#;
        self.exec(&["sh", "-c", CONFIGURE, "sh", setting, authority]).map(drop)
    }

    pub fn exec(&self, command: &[&str]) -> io::Result<String> { docker(&[&["exec", self.name.as_str()], command].concat(), "") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn launch_systems<const COUNT: usize>(network: &Network, hostnames: [&str; COUNT], options: &[String]) -> Result<[(SystemContainer, Client); COUNT], Box<dyn Error>> {
    let login = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let authorized_key = login.public_key().to_openssh()?;
    let systems = SystemContainer::launch(network, hostnames.map(|hostname| Launch { hostname, authorized_key: &authorized_key, options }))?;
    let opening = systems.map(async |system| {
        let host_key = system.exec(&["cut", "-d ", "-f1,2", "/etc/ssh/ssh_host_ed25519_key.pub"], "")?;
        let trust = Trust::Keys(HostKeys { keys: vec![public_key(&host_key)?], .. });
        let client = Client::open(ClientConfig { host: system.address.to_string().into(), user: "root".into(), auth: login.clone().into(), trust, .. }).await?;
        Ok::<_, Box<dyn Error>>((system, client))
    });
    join_all(opening).await.into_iter().collect::<Result<Vec<_>, _>>()?.try_into().map_err(|_| "a machine is missing".into())
}

fn boot(system: &str, stage: &str, options: &[&str]) -> Result<(String, SocketAddr), Box<dyn Error>> {
    let name = unique_name("zirbana-ssh")?;
    let server = build_image(&format!("zirbana-tests-ssh-{system}-{stage}"), IMAGE, &["--build-arg", &format!("BASE={}", image(system)?), "--target", stage])?;
    let run = ["run", "--detach", "--name", &name, "--privileged", "--cgroupns=private", "--tmpfs=/run", "--tmpfs=/run/lock", "--tmpfs=/tmp"];
    docker(&[run.as_slice(), options, &[server.as_str()]].concat(), "")?;
    let address = published(&name)?;
    Ok((name, address))
}

fn published(name: &str) -> Result<SocketAddr, Box<dyn Error>> {
    let ports = docker(&["port", name], "")?;
    let (_, address) = ports.split_once(" -> ").ok_or_else(|| format!("{name} publishes no port"))?;
    Ok(address.parse()?)
}
