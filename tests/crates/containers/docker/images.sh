#!/usr/bin/env bash
acquire() {
    for pause in 0 1 2 4 8; do
        sleep "$pause"
        { docker image inspect "$1" &>/dev/null || docker pull --quiet "$1" >/dev/null; } && docker tag "$1" "${1%@*}" && return
    done
}
export -f acquire
printf '%s\n' "$@" | xargs -P 6 -I{} bash -c 'acquire "$1"' bash {}
