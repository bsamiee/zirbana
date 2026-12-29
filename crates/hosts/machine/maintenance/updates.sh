# --- [VALUES] ---------------------------------------------------------------------------

action=$1 directory=$2 unit=$3 host=$4 claim=${5-}
base=${directory%/*}
attempt=$directory/$unit
receipt=$attempt/result
identity=$host:$unit:$ID

# --- [OPERATIONS] -----------------------------------------------------------------------

save() {
    printf '%s %s %s %s %s\n' "$identity" "$services" "$invocation" "$1" "$2" >"$receipt.new"
    sync "$receipt.new"
    mv -fT "$receipt.new" "$receipt"
    sync "$attempt"
}

invalid() {
    printf 'Cannot read the update result for %s from %s\n' "$identity" "$receipt" >&2
    exit 1
}

release() {
    systemctl "$1" "$unit" || test "$(systemctl show --property=LoadState --value "$unit")" = not-found
}

absent() {
    case $action in
        inspect) ;;
        reset) release reset-failed;;
        *) invalid;;
    esac
    exit 0
}

active() {
    systemctl is-active --quiet "$1" && printf 1 || case $? in 3|4) printf 0;; *) exit 1;; esac
}

restore() {
    failed=0
    rm -f "$receipt.pins" || failed=1
    for service in containerd.service docker.service; do
        case $services:$service in 1?:containerd.service|?1:docker.service) ;; *) continue;; esac
        pid=$(systemctl show --property=MainPID --value "$service") || { failed=1; continue; }
        case $(readlink "/proc/$pid/exe" 2>/dev/null || :) in
            *' (deleted)') systemctl restart "$service" || failed=1;;
            *) systemctl start "$service" || failed=1;;
        esac
    done
    return "$failed"
}

run() {
    save "$step" running
    code=0
    "$@" 8<&- 9<&- || code=$?
    save "$step" "$code"
    test "$code" = 0 || exit "$code"
}

apt() { apt-get -y -o DPkg::Lock::Timeout=300 -o Dpkg::Options::=--force-confold "$@"; }

docker_packages() {
    package_query
    set -- docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-ce-rootless-extras docker-buildx-plugin \
        docker-model-plugin docker-sbx docker.io docker-compose-v2 moby-engine docker-cli containerd runc
    for package do
        installed "$package" && set -- "$@" "$package" || case $? in 1) ;; *) exit 2;; esac
        shift
    done
    case $manager:$# in
        *:0) save "$step" 0;;
        apt:*) run apt --no-remove --only-upgrade install -- "$@";;
        dnf:*) run dnf -y upgrade -- "$@";;
    esac
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

test "$host" = "$(cat /etc/machine-id)" || invalid
case $action in
    inspect)
        systemctl show --property=LoadState,ActiveState,Result,Job "$unit"
        printf '\0';;
esac
case $action in
    start) mkdir -p "$attempt";;
    *)
        for folder in "$base" "$directory" "$attempt"; do
            test -d "$folder" && continue
            test -x "${folder%/*}" && test ! -e "$folder" && test ! -L "$folder" || invalid
            absent
        done;;
esac
exec 9<"$attempt"
case $action in
    inspect) flock -sn -E 75 9 || case $? in 75) printf busy; exit 0;; *) exit 1;; esac;;
    end) flock -sn 9;;
    *) exec 8<"$directory"; flock -w 1 8; flock -w 1 9;;
esac
set -- security docker
case $manager in apt) set -- refresh configure repair-security security repair-docker docker;; esac

kind=$(find "$attempt" -maxdepth 1 -name "${receipt##*/}" -printf '%y')
case $kind in
    '')
        test "$action" = start || absent
        sync "${base%/*}" "$base" "$directory"
        containerd=$(active containerd.service)
        docker=$(active docker.service)
        services=$containerd$docker
        step=$1 outcome=ready;;
    f)
        read -r owner services invocation step outcome <"$receipt" || invalid
        test "$owner" = "$identity" || invalid
        printf '%s %s %s %s %s\n' "$owner" "$services" "$invocation" "$step" "$outcome" | cmp -s - "$receipt" || invalid
        case $services in [01][01]) ;; *) invalid;; esac
        test "${#invocation}" = 32 || invalid
        case $invocation in *[!0-9a-f]*) invalid;; esac
        case $step:$outcome in
            finished:0)
                case $action in
                    inspect) printf finished;;
                    start) ;;
                    end) release stop;;
                    reset) release reset-failed;;
                    *) invalid;;
                esac
                exit 0;;
        esac
        while test "$step" != "$1"; do shift; test "$#" -gt 0 || invalid; done
        case $outcome in ready|running|0|[1-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-5]) ;; *) invalid;; esac;;
    *) invalid;;
esac

case $action in
    inspect) printf '%s %s %s' "$invocation" "$step" "$outcome"; exit 0;;
    end) invalid;;
    reset|complete|retry)
        test "$action" = reset || test "$claim:running" = "$invocation:$step:$outcome" || invalid
        state=$(systemctl show --property=ActiveState --value "$unit")
        case $state in inactive|failed) ;; *) invalid;; esac
        restore
        case $action:$outcome in
            complete:running) save "$step" 0;;
            reset:running|reset:ready|reset:0) ;;
            *) save "$step" ready;;
        esac
        release reset-failed
        exit 0;;
esac
retry=
case $outcome in
    0) shift;;
    ready)
        retry=$step
        case $manager:$step in apt:security|apt:docker) set -- "repair-$step" "$@";; esac;;
    running) exit 1;;
    *) exit "$outcome";;
esac
invocation=${INVOCATION_ID:?}
trap 'result=$?; restore || :; exit "$result"' EXIT
export DEBIAN_FRONTEND=noninteractive
for step do
    case $manager:$step in
        apt:refresh) run apt -o APT::Update::Error-Mode=any update;;
        apt:configure|apt:repair-*)
            case $step in
                configure|"$retry") ;;
                *)
                    pending=$(find /var/lib/dpkg/updates -maxdepth 1 -name '[0-9]*' -print -quit)
                    case $retry:$pending in
                        docker:)
                            package_query
                            case $packages in *'half-configured '*|*'unpacked '*|*'triggers-awaited '*|*'triggers-pending '*) ;; *) continue;; esac;;
                        *:) continue;;
                    esac;;
            esac
            run dpkg --configure -a;;
        apt:security)
            case $ID in
                debian) security="o=Debian,n=$VERSION_CODENAME-security,l=Debian-Security";;
                ubuntu) security="o=Ubuntu,a=$VERSION_CODENAME-security,l=Ubuntu";;
            esac
            printf 'Package: *\nPin: release %s\nPin-Priority: 990\n\nPackage: *\nPin: release *\nPin-Priority: -1\n' "$security" >"$receipt.pins"
            run apt -o Dir::Etc::Preferences="$receipt.pins" -o APT::Default-Release= --no-remove --with-new-pkgs upgrade;;
        dnf:security) run dnf -y upgrade --security;;
        *:docker) docker_packages;;
    esac
done
trap - EXIT
restore
save finished 0
