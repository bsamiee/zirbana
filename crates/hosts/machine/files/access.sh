# --- [OPERATIONS] -----------------------------------------------------------------------

command -v sha256sum >/dev/null || sha256sum() { shasum -a 256 "$@"; }

denied() {
    printf '%s: Permission denied\n' "$1" >&2
    exit 77
}

absent() {
    test ! -e "$1" || return 1
    case $1 in /*) above=$1;; *) above=$PWD/$1;; esac
    while above=${above%/*}; ! test -d "${above:-/}"; do :; done
    test -x "${above:-/}" || denied "$1"
}
