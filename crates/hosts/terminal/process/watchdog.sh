# --- [VALUES] ---------------------------------------------------------------------------

export LC_ALL=C
steps=$1 step=$2 descriptor=$3 device=$4 inode=$5

# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SIGNALS]

send() {
    signal=$1
    shift
    for process; do
        kill -s "$signal" "$process" || { ps -p "$process" >/dev/null && sudo -n kill -s "$signal" "$process"; }
    done
}

# --- [TREE]

started() { ps -o lstart= -p "$1"; }

holders() {
    test -n "$registered" && test "$(started "$root")" = "$registered" && echo "$root"
    /usr/sbin/lsof -nP -d "$descriptor" -FpDi | awk -v dev="D$device" -v ino="i$inode" '
        /^p/ { pid=substr($0, 2); device=inode=0 }
        $0 == dev { device=1 }
        $0 == ino { inode=1 }
        device && inode { print pid; device=inode=0 }
    '
}

children() {
    ps -A -o pid= -o ppid= | while read -r pid parent; do
        case $tree in
            *" $pid "*) ;;
            *" $parent "*) echo "$pid" ;;
        esac
    done
}

freeze() {
    tree=
    set -- $(holders)
    while test $# -gt 0; do
        send STOP "$@"
        tree=" $* $tree"
        set -- $(children)
    done
    test -n "$tree"
}

is_running() { ps -o stat= -p "$(echo $tree | tr ' ' ',')" | grep -qv '^Z'; }

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

trap '' HUP INT QUIT TERM
trap 'steps=0' USR1
read -r root && registered=$(started "$root")
read -r request
case $request in
    done) exit 0 ;;
    kill) ;;
    *)
        while read -r request; do test "$request" = kill && kill -s USR1 $$; done <&0 &
        reader=$!
        trap 'kill -s KILL "$reader"' EXIT
        freeze || exit 0
        send TERM $tree
        send CONT $tree
        while test "$steps" -gt 0 && is_running; do
            sleep "$step"
            steps=$((steps - 1))
        done
        ;;
esac
freeze || exit 0
send KILL $tree
