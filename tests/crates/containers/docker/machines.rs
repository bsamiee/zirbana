use core::iter;
use std::io;

use crate::images::{digest, reference};
use crate::{BUSYBOX, build_image, prepare};

// --- [VALUES] --------------------------------------------------------------------------

const MACHINE: &str = concat!(
    r#"ARG BASE
FROM $BASE
ADD --chmod=644 https://download.docker.com/linux/debian/gpg /etc/apt/keyrings/docker.asc
COPY <<'SOURCES' /etc/apt/docker.list
deb [signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian trixie stable
SOURCES
COPY <<'SETTINGS' /etc/ssh/sshd_config.d/machine.conf
UsePAM no
SETTINGS
COPY <<'SOCKET' /etc/tmpfiles.d/docker.conf
L /run/docker.sock - - - - /srv/docker/docker.sock
SOCKET
COPY <<'SETTINGS' /etc/systemd/system/systemd-sysctl.service.d/network.conf
[Service]
ExecStart=
ExecStart=/usr/lib/systemd/systemd-sysctl --prefix=/net
SETTINGS
COPY <<'SERVICE' /etc/systemd/system/docker.service
[Unit]
After=containerd.service
Requires=containerd.service

[Service]
Type=notify
ExecStart=/usr/bin/dockerd --containerd=/run/containerd/containerd.sock --host=unix:///srv/docker/engine.sock
ExecStartPost=/bin/chmod 666 /srv/docker/engine.sock
ExecReload=/bin/kill -HUP $MAINPID
Restart=always
RestartSec=100ms
LimitNOFILE=infinity
Delegate=yes
KillMode=process

[Install]
WantedBy=multi-user.target
SERVICE
COPY --chmod=755 <<'BOOT' /usr/local/sbin/boot
"#,
    include_str!("boot.sh"),
    r#"BOOT
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends ca-certificates \
    && mv /etc/apt/docker.list /etc/apt/sources.list.d/ && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends \
        containerd.io docker-buildx-plugin 'docker-ce=5:29.10.2*' 'docker-ce-cli=5:29.10.2*' \
        curl iproute2 iptables ktls-utils nfs-common nfs-kernel-server nftables openssh-server procps socat sudo systemd-sysv wireguard-tools \
    && rm -f /etc/ssh/ssh_host_* && mkdir -p /srv/docker && ln -s engine.sock /srv/docker/docker.sock \
    && systemctl disable nfs-server.service tlshd.service && systemctl enable containerd.service docker.service ssh.service \
    && systemctl mask docker.socket getty.target nfs-blkmap.service systemd-modules-load.service \
    && rm -f /var/lib/dbus/machine-id && : >/etc/machine-id
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/local/sbin/boot"]
"#
);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Volume {
    Images,
    K3s,
}

impl Volume {
    pub fn prepare(self) -> io::Result<String> {
        const IMAGES: [&str; 11] = ["cloudflared", "curl", "kube_proxy", "node", "postgres", "redis", "registry", "seaweedfs", "static_web_server", "traefik", "valkey"];
        let machine = machine_image()?;
        let (kind, path, written_by, contents) = match self {
            Self::Images => ("images", "/srv/images", Some(machine.as_str()), iter::chain(IMAGES.try_map(reference)?, [BUSYBOX.to_owned()]).collect()),
            Self::K3s => ("k3s", "/srv/clusters", None, ["v1.36.8+k3s1", "v1.37.4+k3s1"].map(str::to_owned).to_vec()),
        };
        let volume = format!("zirbana-tests-{kind}-{}", digest(iter::chain(written_by, contents.iter().map(String::as_str))));
        prepare(&volume, include_str!("volumes.sh"), iter::chain([kind, &machine, &volume, include_str!("images.sh")], contents.iter().map(String::as_str)))?;
        Ok(format!("--volume={volume}:{path}:ro"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn machine_image() -> io::Result<String> {
    const COMPUTER: &str = r#"
        docker network prune --force --filter label=zirbana-tests --filter until=1h
        docker run --rm --privileged --entrypoint sysctl "$1" --quiet --write fs.inotify.max_user_instances=4096"#;
    let image = build_image("zirbana-tests-machine", MACHINE, &["--build-arg", &format!("BASE={}", reference("debian")?)])?;
    prepare("machines", COMPUTER, [&image])?;
    Ok(image)
}
