directory=$1
[ -f "$directory/incoming" ] || exit 1
mkdir -p -- "$directory/former"
for path in appendonlydir appendonly.aof dump.rdb; do
    [ ! -e "$path" ] || {
        [ ! -e "$directory/former/$path" ] || exit 1
        mv -- "$path" "$directory/former/"
    }
done
mv -- "$directory/incoming" appendonly.aof
