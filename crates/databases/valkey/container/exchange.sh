mkdir -p -- "$1/former"
for path in appendonlydir appendonly.aof dump.rdb; do
    [ ! -e "$path" ] || {
        [ ! -e "$1/former/$path" ] || exit 1
        mv -- "$path" "$1/former/"
    }
done
mv -- "$1/incoming" appendonly.aof
