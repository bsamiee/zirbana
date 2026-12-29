# --- [VALUES] ---------------------------------------------------------------------------

words=$(cat) && eval "$words" || exit
reader=$1 own=${2:-$(id -u)} user=
shift 2

# --- [OPERATIONS] -----------------------------------------------------------------------

case $(uname -s) in
    Darwin) status() { stat -L -f '%p:%u:%Su:%g:%Sg' -- "$1"; };;
    *) status() { stat -L -c '%a:%u:%U:%g:%G' -- "$1"; };;
esac

ownership() {
    attributes=$(status "$1")
    name=${attributes#*:*:} name=${name%%:*}
    test "$name" = "$user" || { user=$name login=$(id -g -- "$name" 2>/dev/null || echo 0); }
    printf '%s:%s:%s' "$attributes" "$login" "$own"
}

contents() {
    test "$reader" != : || return 0
    test -r "$1" || denied "$1"
    "$reader" < "$1"
}

node() {
    test -L "$1" || ! absent "$1" || return 0
    printf '%s\0' "$1"
    test ! -L "$1" || readlink -- "$1"
    if test -f "$1" || test "$1" -ef /dev/null; then
        printf '\0file\0'
        ownership "$1"
        printf '\0'
        contents "$1"
    elif test -d "$1"; then
        printf '\0folder\0\0'
    elif test -e "$1"; then
        printf '\0other\0\0'
    else
        printf '\0missing\0\0'
    fi
    printf '\0'
}

paths() { for path do node "$path"; done; }

folders() {
    prefix=$1
    shift
    for folder do
        absent "$folder/." && continue
        test -r "$folder" || denied "$folder"
        for path in "$folder"/* "$folder"/.*; do
            case ${path##*/} in "$prefix"*) node "$path";; esac
        done
    done
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

set -e
"$@"
