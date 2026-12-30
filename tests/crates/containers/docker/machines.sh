#!/usr/bin/env bash
set -euo pipefail

# --- [VALUES] ---------------------------------------------------------------------------

IFS= read -rd '' definition <<'IMAGE' || :
FROM public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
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
#!/bin/sh
set -e
groups=/sys/fs/cgroup
mkdir -p "$groups/init.scope"
until
    xargs -rn1 <"$groups/cgroup.procs" >"$groups/init.scope/cgroup.procs" 2>/dev/null
    sed 's/^/+/; s/ / +/g' "$groups/cgroup.controllers" 2>/dev/null >"$groups/cgroup.subtree_control"
do :; done
cat /proc/sys/kernel/random/uuid >/run/boot_id
mount --bind /run/boot_id /proc/sys/kernel/random/boot_id
images=/srv/images store=/var/lib/containerd snapshotter=io.containerd.snapshotter.v1.overlayfs
[ -e "$store/$snapshotter" ] || [ ! -e "$images/$snapshotter" ] || {
    mkdir -p "$store/$snapshotter/snapshots"
    cp -a "$images/io.containerd.metadata.v1.bolt" "$store/"
    cp -a "$images/$snapshotter/metadata.db" "$store/$snapshotter/"
    cp -as "$images/io.containerd.content.v1.content" "$store/"
    ln -s "$images/$snapshotter/snapshots/"* "$store/$snapshotter/snapshots/"
}
[ -e /etc/ssh/ssh_host_ed25519_key ] || {
    ssh-keygen -q -t ed25519 -N '' -C '' -f /etc/ssh/ssh_host_ed25519_key
    install -Dm600 /dev/null /root/.ssh/authorized_keys
    printf '%s\n' "$AUTHORIZED_KEY" >/root/.ssh/authorized_keys
}
unset AUTHORIZED_KEY
for partition in /etc/partitions/*; do [ ! -e "$partition" ] || nft --file "$partition"; done
[ ! -d /system ] || {
    for folder in "" /var /var/lib; do
        mkdir -p "/system$folder"
        find "$folder/" -mindepth 1 -maxdepth 1 ! -path /system \( ! -type d -o -empty \) -exec cp -a --remove-destination -t "/system$folder" {} +
        find "$folder/" -mindepth 1 -maxdepth 1 ! -path /system ! -path /var ! -path /var/lib -type d ! -empty -exec sh -ec 'for folder; do mkdir -p "/system$folder"; mount --rbind "$folder" "/system$folder"; done' sh {} +
    done
    mkdir -p /system/.former
    pivot_root /system /system/.former
    umount --lazy /.former
    rmdir /.former
}
exec /sbin/init
BOOT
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
IMAGE

catalogs=(crates/containers/docker/containers/images.toml crates/infrastructure/placement/images.toml)
references=$({
    grep -hE '^(cloudflared|curl|kube_proxy|postgres|redis|seaweedfs|traefik|valkey) = ' "${catalogs[@]}"
    grep -rh '@sha256:' tests/host
    grep -E '^static_web_server|/node:' crates/containers/build/images.toml | tail -n 2
} | grep -oE '[a-z0-9.-]+\.[a-z]+(/[a-z0-9._-]+)+(:[A-Za-z0-9._-]+)?@sha256:[0-9a-f]{64}' | sort -u)

releases=(v1.36.8+k3s1 v1.37.4+k3s1)

digest() { sha256sum | cut -c1-16; }
image=zirbana-tests-machine:$(digest <<<"$definition")
declare -A volumes=(
    [images]=zirbana-tests-images-$(digest <<<"$definition$references")
    [clusters]=zirbana-tests-clusters-$(digest <<<"${releases[*]}")
)

# --- [OPERATIONS] -----------------------------------------------------------------------

download() {
    local release=$1 architecture binary
    [ ! -e "/prepared/$release" ] || return 0
    architecture=$(dpkg --print-architecture)
    binary=k3s${architecture#amd64}
    mkdir -p "/prepared/.$release"
    curl --fail --silent --show-error --location --retry 4 --parallel --remote-name-all --output-dir "/prepared/.$release" \
        "https://github.com/k3s-io/k3s/releases/download/${release/+/%2B}/${binary/arm64/-arm64}" \
        "https://github.com/k3s-io/k3s/releases/download/${release/+/%2B}/k3s-airgap-images-$architecture.tar.zst"
    chmod +x "/prepared/.$release/${binary/arm64/-arm64}"
    mv "/prepared/.$release" "/prepared/$release"
}

fill_clusters() {
    printf '%s\0' "${releases[@]}" | xargs -0 -P 2 -I{} \
        docker run --rm --volume "$1:/prepared" --entrypoint bash "$image" -c "$(declare -f download); set -e; download {}"
    docker run --rm --volume "$1:/prepared" --entrypoint touch "$image" /prepared/complete
}

fill_images() {
    local machine=$1-loading
    docker ps --all --quiet --filter 'name=^zirbana-tests-images-.*-loading$' | xargs -r docker rm --force --volumes >/dev/null
    docker run --detach --name "$machine" --privileged --cgroupns=private --tmpfs=/run --tmpfs=/run/lock --env=container=docker \
        --volume="$1:/var/lib/containerd" --volume=/var/lib/docker "$image" >/dev/null
    timeout 60 docker exec "$machine" sh -c 'until docker version; do sleep 0.1; done' >/dev/null 2>&1
    docker exec --interactive "$machine" bash -c "$(<tests/crates/containers/docker/images.sh)" images.sh /dev/stdin <<<"$references"
    docker exec "$machine" sh -c 'systemctl stop docker.service containerd.service && touch /var/lib/containerd/complete'
    docker rm --force --volumes "$machine" >/dev/null
}

prepare() {
    local volume=${volumes[$1]}
    docker run --rm --volume "$volume:/prepared:ro" --entrypoint test "$image" -e /prepared/complete || {
        "fill_$1" "$volume"
        docker volume ls --quiet --filter "name=^zirbana-tests-$1-" | grep -vxF "$volume" | xargs -r docker volume rm &>/dev/null || :
    }
    echo "ZIRBANA_TESTS_${1^^}=$volume" >>"$NEXTEST_ENV"
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

exec 9>/tmp/zirbana-tests-machine.lock
flock 9
docker network prune --force --filter label=zirbana-tests --filter until=1h >/dev/null
docker image inspect "$image" &>/dev/null || {
    docker build --quiet --tag "$image" - <<<"$definition" >/dev/null
    docker image ls --format '{{.Repository}}:{{.Tag}}' zirbana-tests-machine | grep -vxF "$image" | xargs -r docker image rm &>/dev/null || :
}
docker run --rm --privileged --entrypoint sysctl "$image" --quiet --write fs.inotify.max_user_instances=4096
echo "ZIRBANA_TESTS_MACHINE=$image" >>"$NEXTEST_ENV"
flock --unlock 9

for prepared in "$@"; do
    exec 9>"/tmp/${volumes[$prepared]}.lock"
    flock 9
    prepare "$prepared"
done
