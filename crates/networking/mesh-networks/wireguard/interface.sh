# --- [VALUES] ---------------------------------------------------------------------------

set -e
export LC_ALL=C PATH="$PATH:/usr/sbin:/sbin"
umask 077
action=$1 folder=${0%/*}
interface=${folder##*/}
shift

# --- [OPERATIONS] -----------------------------------------------------------------------

exists() { test -e "/sys/class/net/$interface"; }

save() { wg showconf "$interface" >"$folder/.state" && mv -- "$folder/.state" "$folder/state"; }

greet() {
    wg show "$interface" persistent-keepalive | while read -r peer interval; do
        for seconds in off 1 "$interval"; do wg set "$interface" peer "$peer" persistent-keepalive "$seconds"; done
    done
}

start() {
    port=$1 mtu=$2
    shift 2
    exists || ip link add dev "$interface" type wireguard
    former=$(wg show "$interface" public-key)
    test "$former" != '(none)' || wg setconf "$interface" "$folder/state" 2>/dev/null || :
    { printf '[Interface]\nListenPort = %s\nPrivateKey = ' "$port" && cat "$folder/key" "$folder/peers"; } | wg syncconf "$interface" /dev/stdin
    test ! -e "$folder/relay.nft" || nft --file "$folder/relay.nft"
    ip -oneline -4 address show dev "$interface" | while read -r _ _ _ address _; do
        case " $* " in *" $address "*) ;; *) ip address delete "$address" dev "$interface" ;; esac
    done
    for address do ip address replace "$address" dev "$interface"; done
    ip link set dev "$interface" mtu "$mtu" up
    test "$(wg show "$interface" public-key)" = "$former" || greet
    save
}

stop() {
    nft delete table netdev "$interface" 2>/dev/null || :
    ! exists || { save; ip link delete dev "$interface"; }
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

"$action" "$@"
