#!/usr/bin/env bash
set -euo pipefail
(($#)) || set -- crates/containers/docker/containers/images.toml crates/infrastructure/placement/images.toml tests/crates/containers/docker/images.toml tests/host
acquire() {
    docker image inspect "$1" &>/dev/null && return
    for pause in 1 2 4 8; do
        docker pull --quiet "$1" >/dev/null && docker tag "$1" "${1%@*}" && return
        sleep "$pause"
    done
}
export -f acquire
grep -rhoE '[a-z0-9.-]+\.[a-z]+(/[a-z0-9._-]+)+(:[A-Za-z0-9._-]+)?@sha256:[0-9a-f]{64}' "$@" | sort -u |
    xargs -P 6 -I{} bash -c 'acquire "$1"' bash {}
