set -e
step=$1
cd -- "$2"
shift 2

hold() {
    trap 'kill -s KILL -- -1 2>/dev/null || :; rm -rf --one-file-system -- .incomplete' EXIT
    trap 'exit' TERM
    while [ "$(timeout "$1" head -c 1)" = . ]; do :; done
}

list() { for folder in */; do [ ! -d "$folder" ] || printf '%s\0' "${folder%/}"; done; }

probe() { [ -z "$(ls -A -- "$1" 2>/dev/null)" ] || printf occupied; }

measure() { df --block-size=1 --output=size,avail -- .; }

archive() {
    folder=$1
    shift
    exec tar --create --file=- --directory="$folder" --numeric-owner --acls --xattrs --sparse --anchored "$@" .
}

clear() {
    while [ -s /tmp/filling ] && kill -s KILL "$(cat /tmp/filling)" 2>/dev/null; do sleep 0.1; done
    rm -rf --one-file-system -- .incomplete /tmp/filling
}

fill() {
    clear
    mkdir -- .incomplete
    chmod g-s -- .incomplete
    echo $$ >/tmp/filling
    exec tar --extract --file=- --directory=.incomplete --numeric-owner --same-owner --same-permissions --acls --xattrs --xattrs-include='*' --warning=no-timestamp --new-volume-script=false
}

settle() {
    echo $$ >/tmp/filling
    sync --file-system -- .incomplete
    mv -T -- .incomplete "$1"
    sync -- .
    rm -f /tmp/filling
}

remove() {
    clear
    [ ! -e "$1" ] || mv -T -- "$1" .incomplete
    rm -rf --one-file-system -- .incomplete
}

discard() {
    for stage in taken settling restored; do [ ! -d "$1.$stage" ] || { printf taken && exit; }; done
    remove "$1"
}

exchange() {
    clear
    [ ! -d "$1" ] || mv -T -- "$1" "$1.taken"
    [ ! -d "$1.taken" ] || {
        for entry in * .[!.]* ..?*; do
            case $entry in "$1.taken" | lost+found) ;; *) rm -rf --one-file-system -- "$entry" ;; esac
        done
        rm -rf --one-file-system -- "$1.taken/lost+found"
        sync --file-system -- .
        mv -T -- "$1.taken" "$1.settling"
    }
    [ ! -d "$1.settling" ] || {
        for entry in "$1.settling"/* "$1.settling"/.[!.]* "$1.settling"/..?*; do
            { [ ! -e "$entry" ] && [ ! -L "$entry" ]; } || mv -t . -- "$entry"
        done
        sync --file-system -- .
        mv -T -- "$1.settling" "$1.restored"
    }
    sync -- .
    [ -d "$1.restored" ] || { echo 'nothing was staged to replace the files of this claim' >&2 && exit 1; }
}

[ "$step" = hold ] || [ "$0" = "$HOLDER" ] || { echo 'another caller has the claim open' >&2 && exit 129; }
"$step" "$@"
