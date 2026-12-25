set -o noglob -o pipefail
IFS='
'

engine() { curl --silent --fail --unix-socket /var/run/docker.sock "$@"; }

list() { engine --url-query all=1 --url-query "filters=$2" "http://engine/$1" | sed -E 's/\{("([^"\\]|\\.)*"[:,]?)*\}//g'; }

field() { grep -o "\"$1\":\"[^\"]*" | cut -d '"' -f 4; }

remove() { engine --output /dev/null --request DELETE "http://engine/$1"; }

remove_listed() {
    listed=$(list "$1" "$2") || quiet=0
    for name in $(echo "$listed" | field "$3"); do remove "$1/$name" & done
}

end_containers() {
    listed=$(list containers/json "$1") || quiet=0
    mounted=$(echo "$mounted$IFS$(echo "$listed" | field Name)" | sort -u)
    for id in $(echo "$listed" | field Id | grep -v "^$HOSTNAME"); do
        quiet=0
        {
            engine --request POST "http://engine/containers/$id/stop${STOP:+?t=$STOP}"
            remove "containers/$id?force=1&v=1"
        } &
    done
    wait
}

while read -r filter; do
    case $filter in
        '{"reference"'*) collection=images/json ;;
        *) collection=containers/json ;;
    esac
    engine --output /dev/null "http://engine/containers/$HOSTNAME/json" && list $collection "$filter" >/dev/null
    status=$?
    [ $status = 0 ] && held="$held$IFS$collection $filter"
    echo $status
done

until [ "$quiet" = 4 ]; do
    quiet=$((quiet + 1))
    for line in $held; do
        filter=${line#* }
        case $line in
            images*)
                listed=$(list images/json "$filter") || quiet=0
                for tag in $(echo "$listed" | grep -o '"RepoTags":\[[^]]*' | grep -o '[^",[]*:[^",[]\+'); do remove "images/$tag?force=1" & done
                ;;
            *)
                end_containers "$filter"
                remove_listed networks "$filter" Id
                remove_listed volumes "$filter" Name
                ;;
        esac
    done
    for volume in $mounted; do engine "http://engine/volumes/$volume" | grep -q '"com.docker.volume.anonymous":' && remove "volumes/$volume" & done
    wait
    sleep 1
done
