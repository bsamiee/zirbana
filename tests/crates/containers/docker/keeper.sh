engine() { curl --silent --unix-socket /var/run/docker.sock "$@"; }

remove() {
    collection=$1 key=$2
    shift 2
    for filter; do
        case $collection$filter in 'images/json{"label"'*) continue ;; esac
        engine --get "http://engine/$collection" --data all=1 --data-urlencode "filters=$filter"
    done | grep -o "\"$key\"[^\"]*" | sed 's/.*"//' | sort -u | {
        while read -r name; do
            echo "$name"
            engine --request DELETE "http://engine/${collection%/json}/$name?force=1&v=1" >/dev/null &
        done
        wait
    }
}

while read -r filter; do
    set -- "$@" "$filter"
    engine --write-out '\n' http://engine/_ping
done

until [ "$quiet" = ... ]; do
    found=$(
        remove containers/json 'Id":' "$@"
        remove networks 'Id":' "$@"
        remove volumes 'Name":' "$@"
        remove images/json 'RepoTags":\[' "$@"
    )
    case $found in
        "") quiet=$quiet. ;;
        *) quiet= ;;
    esac
    sleep 1
done
