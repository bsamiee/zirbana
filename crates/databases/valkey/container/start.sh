cd "$1"
for former in restore-*/former; do
    [ ! -d "$former" ] || [ ! -e "${former%/*}/incoming" ] || {
        echo "${former%/*} stopped while it exchanged the data. Install it again" >&2
        exit 1
    }
done
kept=${4%-server}.acl
users=$kept
[ -s "$users" ] || users=/dev/null
[ -z "$3" ] || {
    rm -f -- "$3"
    set -- "$@" --dbfilename "$3"
    [ -f "$2.started" ] || [ ! -f cache.engine ] || [ "$(cat cache.engine)" = "$kept" ] || users=/dev/null
}
awk 'NR == FNR { seeded[$1,$2] = 1 } NR == FNR ? NF > 3 || $2 == "default" : !(($1,$2) in seeded)' "$2" "$users" > "$kept.next"
mv "$kept.next" "$kept"
[ -z "$3" ] || {
    : > "$2.started"
    printf '%s\n' "$kept" > cache.engine.next
    mv cache.engine.next cache.engine
}
shift 3
chown -R "${1%-server}" .
exec docker-entrypoint.sh "$@"
