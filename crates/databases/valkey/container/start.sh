cd "$1"
login=$2
appends=$3
users=$4
shift 4
case $appends in
yes)
    [ -s datasets ] || {
        [ -e appendonlydir ] || [ -e appendonly.aof ] || [ ! -e dump.rdb ] || mv dump.rdb appendonly.aof
        echo appendonlydir > datasets
    }
    read -r dataset _ < datasets
    set -- "$@" --appenddirname "$dataset"
    ;;
no)
    rm -f -- dump.rdb
    [ -e "$login.started" ] || [ "$PWD/$(ls -t -- *.acl 2>/dev/null | head -n 1)" = "$users" ] || rm -f -- "$users"
    : > "$login.started"
    ;;
esac
saved=$users
[ -s "$saved" ] || saved=/dev/null
awk 'NR == FNR { seeded[$1,$2] = FNR > 2 } NR == FNR ? FNR > 2 && (NF > 3 || $2 == "default") : !seeded[$1,$2]' "$login" "$saved" > "$users.next"
sync "$users.next"
mv "$users.next" "$users"
chown -R "${1%-server}" .
exec docker-entrypoint.sh "$@"
