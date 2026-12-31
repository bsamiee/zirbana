# --- [VALUES] ---------------------------------------------------------------------------

words=$(cat) && eval "$words" || exit
reader=$1 own=${2:-$(id -u)} list=$3 prefix=$4 user=
shift 4

# --- [OPERATIONS] -----------------------------------------------------------------------

case $(uname -s) in
    Darwin) status() { stat -L -f '%p:%u:%Su:%g:%Sg' -- "$1"; };;
    *) status() { stat -L -c '%a:%u:%U:%g:%G' -- "$1"; };;
esac

file() {
    attributes=$(status "$1") && content=$(test "$reader" = : || "$reader" < "$1") || return
    name=${attributes#*:*:} name=${name%%:*}
    test "$name" = "$user" || { user=$name login=$(id -g -- "$name" 2>/dev/null || echo 0); }
    kind=file attributes=$attributes:$login:$own
}

node() {
    test -e "$1" || test -L "$1" || ! absent -d -- "$1" || return 0
    kind=missing attributes='' content=''
    if test -f "$1" || test "$1" -ef /dev/null; then
        file "$1" || { absent -d -- "$1" && return 0; exit 1; }
    elif test -d "$1"; then
        kind=folder
    elif test -e "$1"; then
        kind=other
    else
        absent -Ld -- "$1" || :
    fi
    printf '%s\0' "$1"
    test ! -L "$1" || readlink -- "$1"
    printf '\0%s\0%s\0%s\0' "$kind" "$attributes" "$content"
}

paths() { for path do node "$path"; done; }

folders() {
    for folder do
        absent -- "$folder/." && continue
        for path in "$folder"/* "$folder"/.*; do
            case ${path##*/} in "$prefix"*) node "$path";; esac
        done
    done
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

set -e
"$list" "$@"
