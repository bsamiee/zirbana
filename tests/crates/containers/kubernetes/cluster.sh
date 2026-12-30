#!/usr/bin/env bash
set -meuo pipefail

# --- [VALUES] ---------------------------------------------------------------------------

name=zirbana-tests.$NEXTEST_RUN_ID.kubernetes
tools=$(grep -oP '^debian = "\K[^"]+' tests/crates/containers/docker/images.toml)

IFS= read -rd '' install <<'INSTALL' || :
set -e
role=$1
release=$(ls -vd /srv/clusters/* | tail -n 1)
agent=/var/lib/rancher/k3s/agent
mkdir -p /etc/rancher/k3s "$agent/images" "$agent/etc/kubelet.conf.d"
ln -s "$(find "$release" -name 'k3s*' ! -name '*images*')" /usr/local/bin/k3s
ln -s ${2:-"$release"/*images*} "$agent/images/"
cat "/srv/cluster/$role.yaml" - >/etc/rancher/k3s/config.yaml <<CONFIG
node-label: topology.kubernetes.io/zone=$(hostname)
CONFIG
cat >"$agent/etc/kubelet.conf.d/90-tests.conf" <<KUBELET
apiVersion: kubelet.config.k8s.io/v1beta1
kind: KubeletConfiguration
nodeLeaseDurationSeconds: 4
nodeStatusUpdateFrequency: 1s
KUBELET
cat >/etc/systemd/system/k3s.service <<SERVICE
[Service]
Type=notify
ExecStart=/usr/local/bin/k3s $role
Delegate=yes
KillMode=process
LimitNOFILE=1048576
TasksMax=infinity
TimeoutStartSec=90
Restart=always
RestartSec=1s

[Install]
WantedBy=multi-user.target
SERVICE
systemctl enable --quiet k3s.service
systemctl start k3s.service || {
    journalctl --boot --no-pager --lines=60 --unit=k3s.service >&2
    exit 1
}
INSTALL

# --- [OPERATIONS] -----------------------------------------------------------------------

on() { docker exec --interactive "$name" "$@"; }

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

tests/crates/containers/docker/images.sh <(printf '%s\n' "$tools")
tests/crates/containers/docker/machines.sh clusters
. "$NEXTEST_ENV"

{
    tail --pid="$PPID" -f /dev/null
    docker rm --force --volumes "$name"
    timeout 60 bash -c 'until docker network rm --force "$0" && docker volume rm --force "$0"; do sleep 1; done' "$name"
} </dev/null &>/dev/null &

for range in 198.18 198.19; do
    docker network create --label=zirbana-tests --subnet "$range.0.0/16" "$name" >/dev/null && break
done
address=$range.0.2
docker run --detach --name "$name" --hostname server --network "$name" --ip "$address" --privileged --cgroupns=private \
    --tmpfs=/run --tmpfs=/run/lock --env=container=docker --env=AUTHORIZED_KEY=none \
    --volume=/var/lib/containerd --volume=/var/lib/docker --volume=/var/lib/rancher \
    --volume="$ZIRBANA_TESTS_CLUSTERS:/srv/clusters:ro" --volume="$name:/srv/cluster" "$ZIRBANA_TESTS_MACHINE" >/dev/null
on sh -c 'cat >/srv/cluster/install' <<<"$install"
on sh -c 'cat >/srv/cluster/server.yaml' <<SERVER
token: zirbana-trial
disable: [traefik, servicelb, metrics-server]
kube-apiserver-arg: [default-not-ready-toleration-seconds=2, default-unreachable-toleration-seconds=2]
kube-controller-manager-arg: [node-monitor-period=1s, node-monitor-grace-period=8s]
SERVER
on sh -c 'cat >/srv/cluster/agent.yaml' <<AGENT
server: https://$address:6443
token: zirbana-trial
node-taint: zirbana-tests=own:NoSchedule
AGENT
on timeout 60 sh -c 'until [ -S /run/systemd/private ]; do sleep 0.02; done; systemctl is-system-running --wait' >/dev/null
on sh -c 'mkdir -p /srv/small && mount -t tmpfs -o size=8m none /srv/small'
on sh /srv/cluster/install server
on k3s kubectl wait --for=create node/server --timeout=60s >/dev/null
on k3s kubectl wait --for=condition=Ready node/server --timeout=60s >/dev/null
on sh -c 'k3s ctr --namespace=k8s.io images export /srv/cluster/images.tar $(k3s ctr --namespace=k8s.io images list --quiet | grep -E "(busybox|pause):")' >/dev/null
docker save "${tools%@*}" | on k3s ctr --namespace=k8s.io images import --digests --base-name "${tools%%:*}" - >/dev/null
{
    printf 'ZIRBANA_TESTS_KUBERNETES_TOOLS='
    on k3s ctr --namespace=k8s.io images list --quiet "name~=${tools%%:*}@" | head -n 1
    printf 'ZIRBANA_TESTS_KUBERNETES_IMAGE='
    on k3s ctr --namespace=k8s.io images list --quiet 'name~=busybox@'
    printf 'ZIRBANA_TESTS_KUBECONFIG='
    on k3s kubectl config view --raw --output=json | sed "s/127\.0\.0\.1/$address/" | tr -d '\n'
    echo
} >>"$NEXTEST_ENV"
