#!/usr/bin/env bash

# --- [VALUES] ---------------------------------------------------------------------------

kind=$1 machine=$2 volume=$3 pull=$4
contents=("${@:5}")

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

fill_k3s() {
    printf '%s\0' "${contents[@]}" | xargs -0 -P 2 -I{} \
        docker run --rm --volume "$volume:/prepared" --entrypoint bash "$machine" -c "$(declare -f download); set -e; download {}"
}

fill_images() {
    trap 'docker rm --force --volumes "$0"' EXIT
    docker run --detach --name "$0" --privileged --cgroupns=private --tmpfs=/run --tmpfs=/run/lock --env=container=docker \
        --volume="$volume:/var/lib/containerd" --volume=/var/lib/docker "$machine"
    timeout 60 docker exec "$0" sh -c 'until docker version; do sleep 0.1; done' &>/dev/null
    docker exec "$0" bash -euo pipefail -c "$pull" images "${contents[@]}"
    docker exec "$0" systemctl stop docker.service containerd.service
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

exec 9>"/tmp/$volume.lock"
flock 9
docker run --rm --volume "$volume:/prepared:ro" --entrypoint test "$machine" -e /prepared/complete || {
    "fill_$kind"
    docker run --rm --volume "$volume:/prepared" --entrypoint touch "$machine" /prepared/complete
    docker volume ls --quiet --filter "name=^zirbana-tests-$kind-" | while read -r filled; do
        ls /tmp/zirbana-tests.*/"$filled.lock" &>/dev/null || docker volume rm "$filled"
    done || :
}
