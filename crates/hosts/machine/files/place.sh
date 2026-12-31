# --- [VALUES] ---------------------------------------------------------------------------

words=$(dd bs="$1" count=1 iflag=fullblock status=none) && eval "$words" || exit
batch=$1 missing= last=
shift

# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [HOST]

case $(uname -s) in
    Linux)
        attributes() { stat -c "%a %u$group" -- "$1"; }
        persist_folder() { sync "$1"; }
        persist() { sort -zu | xargs -0r sh -c 'exec find "$@" '"$1"' \( -type f -o -type d \) -exec sync {} +' sh; }
        ;;
    *)
        attributes() { stat -f "%p %u$group" -- "$1"; }
        persist_folder() { :; }
        persist() { cat >/dev/null; sync; }
        ;;
esac

# --- [PATHS]

refuse() {
    printf '%s: %s\n' "$1" "$2" >&2
    exit 1
}

present() { test -e "$1" || test -L "$1"; }

is_folder() { test -d "$1" && test ! -L "$1"; }

create() {
    test -d "${1:-/}" && return
    create "${1%/*}"
    mkdir -p -- "$1"
    persist_folder "${1%/*}/"
}

reserve() { test -d "$1" || mkdir -m 700 -- "$1"; }

# --- [STEPS]

each() {
    step=$1 index=0
    shift
    for placed do
        eval "set -- $placed"
        index=$((index + 1))
        kind=$1 path=$2 outer=$3 mode=$4 owner=$5 detail=$6
        parent=${outer:-$path}
        parent=${parent%/*}
        staged=$parent/$batch.new/${path#"$parent/"} former=$parent/$batch.gone
        $step
    done
}

take() {
    dd bs=1048576 count=$(($1 / 1048576)) iflag=fullblock status=none
    test $(($1 % 1048576)) -eq 0 || dd bs=$(($1 % 1048576)) count=1 iflag=fullblock status=none
}

copy() {
    made=$staged
    case $staged in "$detail"/*)
        reserve "${detail%/*}/$batch.old"
        made=${detail%/*}/$batch.old/${path##*/};;
    esac
    { test ! -L "$detail" && cp -al -- "$detail" "$made" 2>/dev/null; } || {
        rm -rf -- "$made"
        cp -a -- "$detail" "$made"
    }
    test "$made" = "$staged" || mv -- "$made" "$staged"
    ! is_folder "$staged" || find "$staged" -name "$batch.*" -prune -exec rm -rf -- {} +
}

fetch() {
    digest=${detail%% *} url=${detail#* }
    case $(ls -ld -- "$path" 2>/dev/null) in -rwxr-xr-x*)
        case $(sha256sum < "$path") in "$digest"*)
            ln -- "$path" "$staged" 2>/dev/null || cp -p -- "$path" "$staged"
            return;;
        esac;;
    esac
    curl --fail --silent --show-error --location --connect-timeout 15 --speed-limit 1 --speed-time 30 --retry 3 --output "$staged" -- "$url"
    received=$(sha256sum < "$staged")
    test "${received%% *}" = "$digest" || refuse "$url" "SHA-256 ${received%% *} in place of $digest"
}

stage() {
    if test "$kind" = copy && ! present "$detail"; then
        absent -d -- "$detail"
        kind=absent missing="$missing $index "
    fi
    if test -n "$outer"; then
        within=${staged%/*}
        while test "${within##*/}" != "$batch.new"; do
            if test -L "$within"; then
                test "$kind" = absent || refuse "$path" 'Not a directory'
                return
            fi
            within=${within%/*}
        done
        ! present "$staged" || rm -rf -- "$staged"
    elif present "$path"; then
        test -w "$parent/" || reserve "$parent/$batch.new"
        case $kind in absent|copy) ;; *) ! is_folder "$path" || refuse "$path" 'Is a directory';; esac
    else
        absent -d -- "$path"
    fi
    test "$kind" != absent || return 0
    create "$parent"
    reserve "$parent/$batch.new"
    create "${staged%/*}"
    case $kind in
        link) ln -s -- "$detail" "$staged"; return;;
        copy) copy; return;;
        fetch) fetch;;
        file)
            take "$detail" > "$staged"
            read -r _ || refuse "$path" "received less than $detail bytes";;
    esac
    case $owner in
        '') ;;
        *:*) chown -- "$owner" "$staged";;
        *) chown -- "$owner:$(id -g -- "$owner" 2>/dev/null || echo 0)" "$staged";;
    esac
    chmod "$mode" "$staged"
}

same() {
    if test -L "$staged" && test -L "$path"; then
        test "$(readlink -- "$staged" && echo .)" = "$(readlink -- "$path" && echo .)"
    elif test -L "$staged" || test -L "$path" || ! test -f "$staged" || ! test -f "$path"; then
        return 1
    else
        case $kind$owner in file) group=;; *) group=' %g';; esac
        test "$staged" -ef "$path" || { test "$(attributes "$staged")" = "$(attributes "$path")" && cmp -s -- "$staged" "$path"; }
    fi
}

retire() {
    reserve "$1"
    mv -- "$path" "$1/"
}

commit() {
    test -z "$outer" || return 0
    test -z "$last" || test "$last" = "$parent" || test ! -d "$last/" || persist_folder "$last/"
    last=$parent
    case $missing in *" $index "*) kind=absent;; esac
    if ! present "$staged"; then
        test "$kind" = absent || test -d "$parent/" || refuse "$path" 'No such file or directory'
        present "$path" || return 0
        retire "$former"
    elif same; then
        return 0
    else
        if is_folder "$path" || { present "$path" && is_folder "$staged"; }; then retire "$former"; fi
        mv -f -- "$staged" "$parent/"
    fi
    printf '%s\0' "$path" || :
}

restore() { test -n "$outer" || ! present "$staged" || present "$path" || ! present "$former/${path##*/}" || mv -- "$former/${path##*/}" "$parent/"; }

# --- [FOLDERS]

above() { test ! -d "$parent/" || printf '%s\0' "$parent/"; }

beside() {
    for folder in "$parent/$batch.new" "${detail%/*}/$batch.old"; do
        test ! -d "$folder" || "$@" "$folder"
    done
}

removed() { test ! -d "$former" || "$@" "$former"; }

keep() { rmdir -- "$1" 2>/dev/null || :; }

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

trap : HUP INT TERM
(
    set -e
    each stage "$@"
    each 'beside printf %s\0' "$@" | persist ''
    trap '' HUP INT PIPE TERM
    each commit "$@"
)
status=$? discard=keep
trap '' HUP INT PIPE TERM
test "$status" -ne 0 || { discard='rm -rf --' && each above "$@" | persist -prune; } || status=$?
(
    set -e
    each restore "$@"
    each 'beside rm -rf --' "$@"
    each "removed $discard" "$@"
)
test "$?" -eq 0 && exit "$status"
