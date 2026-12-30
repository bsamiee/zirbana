step=$1 mark=$2 removals=$3 replaces_folders=$4
shift 4

each() {
    action=$1 index=0
    shift
    for path do
        folder=${path%/*}/
        beside=$folder$mark.${path##*/}
        "$action" || return
        index=$((index + 1))
    done
}

exists() { test -e "$1" || test -h "$1"; }

check() {
    ! test -d "$path" || { "$replaces_folders" && test "$index" -ge "$removals"; } || { printf '%s: Is a directory\n' "$path" >&2 && false; }
}

keep() {
    case $(exists "$beside.former" || exists "$beside.absent" || ! test -d "$folder" || { test -d "$path" && echo folder; } || { exists "$path" && echo former; } || echo absent) in
        folder) mv -- "$path" "$beside.former" ;;
        former) ln -- "$path" "$beside.former" 2>/dev/null || cp -pP -- "$path" "$beside.former" ;;
        absent) : >"$beside.absent" ;;
    esac
}

change() {
    case $((index < removals)) in
        1) rm -f -- "$path" ;;
        0) mv -f -- "$beside.next" "$path" ;;
    esac
}

restore() {
    { ! exists "$beside.absent" || rm -f -- "$path" "$beside.absent"; } &&
        { ! test -d "$beside.former" || rm -f -- "$path"; } &&
        { ! exists "$beside.former" || { mv -f -- "$beside.former" "$path" && rm -f -- "$beside.former"; }; }
}

forget() {
    rm -rf -- "$beside.next" "$beside.former" "$beside.absent" &&
        { test "$index" -ge "$removals" || rmdir -p -- "$folder" 2>/dev/null || :; }
}

undo() { each restore "$@" && each forget "$@"; }

try() { each check "$@" && each keep "$@" && each change "$@" || { undo "$@" && false; }; }

case $step in
    change) try "$@" ;;
    replace) try "$@" && each forget "$@" ;;
    restore) undo "$@" ;;
    forget) each forget "$@" ;;
esac
