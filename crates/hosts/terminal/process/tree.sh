# --- [VALUES] ---------------------------------------------------------------------------

export LC_ALL=C
grace=$1 elevation=$2 descriptor=$3 device=${4-} inode=${5-}
case $device in
    '') source=proc ;;
    *) source=tools ;;
esac

# --- [OPERATIONS] -----------------------------------------------------------------------

send() { $elevation kill -s "$@"; }

# --- [PROC]

identify() {
    stat=
    while IFS= read -r line; do stat=$line; done <"/proc/$1/stat" || return
    set -- ${stat##*\) }
    parent=$2 started=${20}
    test -n "$started"
}

holders_from_proc() {
    identify "$root" && test "$started" = "$registered" && echo "$root"
    for link in /proc/[0-9]*/fd/"$descriptor"; do
        test "$link" -ef "/proc/$$/fd/2" || continue
        path=${link#/proc/}
        echo "${path%%/*}"
    done
}

parents_from_proc() {
    for directory in /proc/[0-9]*; do
        identify "${directory##*/}" && echo "${directory##*/} $parent"
    done
}

# --- [TOOLS]

holders_from_tools() {
    /usr/sbin/lsof -nP -d "$descriptor" -FpDi | awk -v dev="D$device" -v ino="i$inode" '
        /^p/ { pid=substr($0, 2); device=inode=0 }
        $0 == dev { device=1 }
        $0 == ino { inode=1 }
        device && inode { print pid; device=inode=0 }
    '
}

parents_from_tools() { ps -A -o pid= -o ppid=; }

# --- [TREE]

children() {
    "parents_from_$source" | while read -r pid parent; do
        case $tree in
            *" $pid "*) ;;
            *" $parent "*) echo "$pid" ;;
        esac
    done
}

freeze() {
    tree=
    set -- $("holders_from_$source")
    while test $# -gt 0; do
        send STOP "$@"
        tree="$tree $* "
        set -- $(children)
    done
    test -n "$tree"
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

trap '' HUP INT QUIT TERM
read -r root && {
    identify "$root" && registered=$started
    read -r end
}
lost=$?
freeze || exit 0
test "$lost" = 0 || {
    send TERM $tree
    send CONT $tree
    sleep "$grace"
    freeze || exit 0
}
send KILL $tree
