cd "$1"
seeds=$2
disposable=$3
users=$4
shift 4
for restore in restore-*; do
    [ ! -e "$restore/undo" ] || [ "$restore" != "${restore%.next}" ] || {
        [ -e "$restore/incoming" ] || {
            rm -rf -- appendonlydir appendonly.aof dump.rdb
            : > "$restore/incoming"
        }
        for path in "$restore/former"/*; do
            [ ! -e "$path" ] || mv -- "$path" .
        done
        rm -rf -- "loading-${restore#restore-}" "$restore.next"
        mv -- "$restore" "$restore.next"
    }
done
for restore in restore-*; do
    [ ! -e "$restore/incoming" ] || [ ! -d "$restore/former" ] || [ -e "$restore/undo" ] || {
        loading=loading-${restore#restore-}
        for path in appendonlydir appendonly.aof dump.rdb loading-*; do
            [ ! -e "$path" ] || [ "$path" = "$loading" ] || mv -- "$path" "$restore/former/$path"
        done
        : > "$loading"
        mv -- "$restore/incoming" appendonly.aof
    }
done
[ -n "$disposable" ] || [ -e appendonlydir ] || [ -e appendonly.aof ] || [ ! -e dump.rdb ] || mv dump.rdb appendonly.aof
saved=$users
[ -s "$saved" ] || saved=/dev/null
[ -z "$disposable" ] || {
    rm -f -- "$disposable"
    [ -f "$seeds.started" ] || [ ! -f cache.engine ] || [ "$(cat cache.engine)" = "$users" ] || saved=/dev/null
}
awk 'NR == FNR { seeded[$1,$2] = 1 } NR == FNR ? NF > 3 || $2 == "default" : !(($1,$2) in seeded)' "$seeds" "$saved" > "$users.next"
sync "$users.next"
mv "$users.next" "$users"
[ -z "$disposable" ] || {
    : > "$seeds.started"
    printf '%s\n' "$users" > cache.engine.next
    mv cache.engine.next cache.engine
}
chown -R "${1%-server}" .
exec docker-entrypoint.sh "$@"
