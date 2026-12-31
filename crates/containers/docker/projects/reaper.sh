set -o noglob -o pipefail
IFS='
'

engine_request() { curl --silent --fail --unix-socket /var/run/docker.sock "$@"; }

list() { engine_request --url-query all=1 --url-query "filters=$2" "http://engine/$1" | sed -E 's/\{("([^"\\]|\\.)*"[:,]?)*\}//g'; }

field() { grep -o "\"$1\":\"[^\"]*" | cut -d '"' -f 4; }

remove() { engine_request --output /dev/null --request DELETE "http://engine/$1"; }

remove_listed() {
    listed=$(list "$1" "$2") || idle_rounds=0
    for name in $(echo "$listed" | field "$3"); do remove "$1/$name" & done
}

remove_containers() {
    listed=$(list containers/json "$1") || idle_rounds=0
    mounted=$(echo "$mounted$IFS$(echo "$listed" | field Name)" | sort -u)
    for id in $(echo "$listed" | field Id | grep -v "^$HOSTNAME"); do
        idle_rounds=0
        {
            engine_request --request POST "http://engine/containers/$id/stop${STOP:+?t=$STOP}"
            remove "containers/$id?force=1&v=1"
        } &
    done
    wait
}

register() {
    case $1 in
        '{"reference"'*) collection=images/json ;;
        *) collection=containers/json ;;
    esac
    engine_request --output /dev/null "http://engine/containers/$HOSTNAME/json" && list $collection "$1" >/dev/null && registered="$registered$IFS$collection $1"
}

patience=${RECONNECTION_TIMEOUT:+60}
while read -r ${patience:+-t$patience} filter; do
    patience=$RECONNECTION_TIMEOUT
    [ -z "$filter" ] || register "$filter"
    echo $?
done

(while read -r _; do echo 1; done <&3 &) 3<&0

(
    until [ "$idle_rounds" = 4 ]; do
        idle_rounds=$((idle_rounds + 1))
        for line in $registered; do
            filter=${line#* }
            case $line in
                images*)
                    listed=$(list images/json "$filter") || idle_rounds=0
                    for tag in $(echo "$listed" | grep -o '"RepoTags":\[[^]]*' | grep -o '[^",[]*:[^",[]\+'); do remove "images/$tag?force=1" & done
                    ;;
                *)
                    remove_containers "$filter"
                    remove_listed networks "$filter" Id
                    remove_listed volumes "$filter" Name
                    ;;
            esac
        done
        for volume in $mounted; do engine_request "http://engine/volumes/$volume" | grep '"com.docker.volume.anonymous":' >/dev/null && remove "volumes/$volume" & done
        wait
        sleep 1
    done
)
exit
