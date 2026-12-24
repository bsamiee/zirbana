engine() { curl --silent --unix-socket /var/run/docker.sock "$@"; }

remove() {
    collection=$1 key=$2
    shift 2
    for filter; do
        case $collection$filter in 'images/json{"label"'*) continue ;; esac
        engine --get "http://engine/$collection" --data all=1 --data-urlencode "filters=$filter"
    done | grep -o "\"$key\"[^\"]*" | sed 's/.*"//' | sort -u | {
        while read -r name; do
            case $name in "${HOSTNAME:?}"*) continue ;; esac
            echo "$name"
            {
                case $collection in containers/json) engine --request POST "http://engine/containers/$name/stop${STOP:+?t=$STOP}" ;; esac
                engine --request DELETE "http://engine/${collection%/json}/$name?force=1&v=1"
            } >/dev/null &
        done
        wait
    }
}

while read -r ${SILENCE:+-t "$SILENCE"} filter; do
    case $filter in ?*) set -- "$@" "$filter" ;; esac
    engine --fail --output /dev/null http://engine/_ping
    echo $?
done

until [ "$still" = ... ]; do
    found=$(
        remove containers/json 'Id":' "$@"
        remove networks 'Id":' "$@"
        remove volumes 'Name":' "$@"
        remove images/json 'RepoTags":\[' "$@"
    )
    case $found in
        "$last") still=$still. ;;
        *) still= ;;
    esac
    last=$found
    sleep 1
done
