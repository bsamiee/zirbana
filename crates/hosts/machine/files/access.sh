# --- [OPERATIONS] -----------------------------------------------------------------------

command -v sha256sum >/dev/null || sha256sum() { shasum -a 256 "$@"; }

absent() {
    reason=$(ls "$@" 2>&1 >/dev/null) && return 1
    case $reason in *': No such file or directory'|*': Not a directory'|*': Too many levels of symbolic links'|*': Symbolic link loop') return 0;; esac
    printf '%s\n' "$reason" >&2
    exit 1
}
