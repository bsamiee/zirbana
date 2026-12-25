set -o noglob -o pipefail
IFS='
'

engine() { curl --silent --fail --unix-socket /var/run/docker.sock "$@"; }

list() {
    collection=$1 filter=$2
    shift 2
    engine --get "http://engine/$collection" --data all=1 --data-urlencode "filters=$filter" "$@"
}

flatten() {
    grep -Eo '"([^"\\]|\\.)*":?|[][{}]' | awk '
        /":$/ { key = $0; next }
        /^[[{]$/ { outer[depth++] = path; path = path key; key = ""; next }
        /^[]}]$/ { path = outer[--depth]; key = ""; next }
        { print path key $0 }'
}

at() { sed -n "s/^$1\"\([[:alnum:]][[:alnum:]_.\/:@-]*\)\"$/\1/p"; }

remove() { engine --request DELETE "http://engine/$1" >/dev/null; }

remove_listed() {
    held=$(list "$1" "$3" | flatten) || quiet=0
    for name in $(echo "$held" | at "$2"); do
        remove "${1%/json}/$name$4" &
    done
}

end_containers() {
    held=$(list containers/json "$1" | flatten) || quiet=0
    mounted=$(echo "$mounted$IFS$(echo "$held" | at '"Mounts":"Name":')" | sort -u)
    for id in $(echo "$held" | at '"Id":'); do
        case $id in "$HOSTNAME"*) continue ;; esac
        quiet=0
        {
            engine --request POST "http://engine/containers/$id/stop${STOP:+?t=$STOP}"
            remove "containers/$id?force=1&v=1"
        } &
    done
    wait
}

remove_anonymous() { engine "http://engine/volumes/$1" | flatten | grep -q '^"Labels":"com.docker.volume.anonymous":' && remove "volumes/$1"; }

while read -r filter; do
    case $filter in
        '{"label":["'* | '{"name":["'*) collection=containers/json ;;
        '{"reference":["'*) collection=images/json ;;
        *) collection= ;;
    esac
    engine --output /dev/null "http://engine/containers/${HOSTNAME:?}/json" && list "$collection" "$filter" --output /dev/null
    status=$?
    case $status$collection in
        0containers/json) objects=$objects$IFS$filter ;;
        0images/json) images=$images$IFS$filter ;;
    esac
    echo $status
done

until [ "$quiet" = 4 ]; do
    quiet=$((quiet + 1))
    for filter in $objects; do end_containers "$filter"; done
    for filter in $objects; do
        remove_listed networks '"Id":' "$filter"
        remove_listed volumes '"Volumes":"Name":' "$filter"
    done
    for filter in $images; do remove_listed images/json '"RepoTags":' "$filter" '?force=1'; done
    for volume in $mounted; do remove_anonymous "$volume" & done
    wait
    sleep 1
done
