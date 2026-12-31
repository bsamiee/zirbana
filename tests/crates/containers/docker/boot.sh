#!/bin/sh
set -e
groups=/sys/fs/cgroup
mkdir -p "$groups/init.scope"
until
    xargs -rn1 <"$groups/cgroup.procs" >"$groups/init.scope/cgroup.procs" 2>/dev/null
    sed 's/^/+/; s/ / +/g' "$groups/cgroup.controllers" 2>/dev/null >"$groups/cgroup.subtree_control"
do :; done
cat /proc/sys/kernel/random/uuid >/run/boot_id
mount --bind /run/boot_id /proc/sys/kernel/random/boot_id
images=/srv/images store=/var/lib/containerd snapshotter=io.containerd.snapshotter.v1.overlayfs
[ -e "$store/$snapshotter" ] || [ ! -e "$images/$snapshotter" ] || {
    mkdir -p "$store/$snapshotter/snapshots"
    cp -a "$images/io.containerd.metadata.v1.bolt" "$store/"
    cp -a "$images/$snapshotter/metadata.db" "$store/$snapshotter/"
    cp -as "$images/io.containerd.content.v1.content" "$store/"
    ln -s "$images/$snapshotter/snapshots/"* "$store/$snapshotter/snapshots/"
}
[ -e /etc/ssh/ssh_host_ed25519_key ] || {
    ssh-keygen -q -t ed25519 -N '' -C '' -f /etc/ssh/ssh_host_ed25519_key
    install -Dm600 /dev/null /root/.ssh/authorized_keys
    printf '%s\n' "$AUTHORIZED_KEY" >/root/.ssh/authorized_keys
}
unset AUTHORIZED_KEY
for partition in /etc/partitions/*; do [ ! -e "$partition" ] || nft --file "$partition"; done
[ ! -d /system ] || {
    for folder in "" /var /var/lib; do
        mkdir -p "/system$folder"
        find "$folder/" -mindepth 1 -maxdepth 1 ! -path /system \( ! -type d -o -empty \) -exec cp -a --remove-destination -t "/system$folder" {} +
        find "$folder/" -mindepth 1 -maxdepth 1 ! -path /system ! -path /var ! -path /var/lib -type d ! -empty -exec sh -ec 'for folder; do mkdir -p "/system$folder"; mount --rbind "$folder" "/system$folder"; done' sh {} +
    done
    mkdir -p /system/.former
    pivot_root /system /system/.former
    umount --lazy /.former
    rmdir /.former
}
exec /sbin/init
