use core::error::Error;
use std::path::Path;

use itertools::Itertools;
use serde_json::Value;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Host;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_reports_what_its_kernel_states_and_counts_at_that_moment() -> Result<(), Box<dyn Error>> {
    const READINGS: &str = r#". /etc/os-release
        echo "/kernel $(uname -r)"; echo "/architecture $(dpkg --print-architecture)"; echo "/bootId $(cat /proc/sys/kernel/random/boot_id)"
        echo "/distribution/id $ID"; echo "/distribution/version $VERSION_ID"; echo "/cpus $(getconf _NPROCESSORS_ONLN)"
        awk '/^Mem[TA]/ {printf "/memory/%s %.0f\n", /Total/ ? "totalBytes" : "availableBytes", $2 * 1024}' /proc/meminfo
        echo "/activity/uptimeSeconds $(cut -d ' ' -f 1 /proc/uptime)"
        awk 'NR == 1 {printf "%s/user %.2f\n%s/system %.2f\n", at, $2 / 100, at, $4 / 100}' at=/activity/cpuSeconds /proc/stat
        echo "/activity/filesystems/0/capacityBytes $(($(stat -f -c '%S * %b' /)))"
        for scope in cpu/some memory/full; do sed -n "s|^${scope#*/} .*total=|/pressure/$scope/total |p" "/proc/pressure/${scope%/*}"; done
        for link in /sys/class/net/*/statistics; do
            name=${link%/*} name=/activity/interfaces/${name##*/}
            echo "$name/receivedBytes $(cat "$link/rx_bytes")"; echo "$name/receiveErrors $(cat "$link/rx_errors")"
            echo "$name/sentBytes $(cat "$link/tx_bytes")"; echo "$name/sendErrors $(cat "$link/tx_errors")"
        done
        for disk in /sys/class/block/*; do
            ! grep --quiet 1 "$disk/hidden" || continue
            awk '$1 + $5 {printf "%s/number %s\n%s/reads %.0f\n%s/writtenBytes %.0f\n", at, number, at, $1, at, $7 * 512}' \
                "at=/activity/disks/${disk##*/}" "number=$(cat "$disk/dev")" "$disk/stat"
        done"#;
    const ROUNDING: f64 = 0.006;
    let (container, _) = Container::start().await?;
    container.configure("MaxSessions 3", "")?;
    let machine = Machine::from(container.connect().await?);
    machine.root().exec(shell("cat /proc/meminfo >/srv/meminfo && mount --bind /srv/meminfo /proc/meminfo")).await?;
    let readings = async || Ok::<_, Box<dyn Error>>(String::from_utf8(machine.exec(shell(READINGS)).await?)?);
    let (before, host, after) = (readings().await?, Host::observe(&machine).await?, readings().await?);
    let report = serde_json::to_value(&host)?;
    let strays = before.lines().filter(|line| {
        let (fact, earlier) = line.split_once(' ').unwrap_or_default();
        let later = after.lines().find_map(|reading| reading.strip_prefix(fact)?.strip_prefix(' ')).unwrap_or_default();
        !match (report.pointer(fact), earlier.parse::<f64>(), later.parse::<f64>()) {
            (Some(Value::Number(read)), Ok(low), Ok(high)) => read.as_f64().is_some_and(|read| (low - ROUNDING..=high + ROUNDING).contains(&read)),
            (Some(Value::String(read)), ..) => read == earlier,
            _ => false,
        }
    });
    assert_eq!(strays.collect::<Vec<_>>(), [""; 0], "each fact lies between\n{before}\nand\n{after}\nin {report:#}");
    let devices = host.activity.filesystems.0?.into_iter().map(|filesystem| filesystem.device).filter(|device| device.starts_with("/dev/"));
    assert_eq!(devices.duplicates().collect::<Vec<_>>(), [""; 0], "a disk counts once in {report:#}");
    Ok(())
}

#[tokio::test]
async fn a_closed_source_loses_its_own_facts_alone_and_a_full_mount_takes_no_byte() -> Result<(), Box<dyn Error>> {
    const SOURCES: [(&str, &[&str]); 5] = [
        ("/srv/closed", &[]),
        ("/usr/lib/os-release", &["/distribution"]),
        ("/proc/stat", &["/cpus", "/activity/cpuSeconds"]),
        ("/proc/loadavg", &["/load"]),
        ("/usr/bin/stat", &["/activity/filesystems"]),
    ];
    const ODD_NAMES: &str = r#"
        for source in 'my #data' other; do
            target=$(test "$source" = other && printf '/srv/\377' || printf '/srv/a #b')
            mkdir -- "$target" && mount -t tmpfs "$source" "$target" || exit
        done"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.root().exec(shell("install -m 000 /dev/null /srv/closed")).await?;
    for (source, facts) in SOURCES {
        machine.root().exec(["mount", "--bind", "/srv/closed", source]).await?;
        let report = serde_json::to_value(Host::observe(&machine).await?)?;
        machine.root().exec(["umount", source]).await?;
        let lost = facts.iter().filter(|fact| report.pointer(&format!("{fact}/error")).is_some()).count();
        let every = report.to_string().matches(r#""error":"#).count();
        assert_eq!([lost, every], [facts.len(); 2], "without `{source}`: {report:#}");
    }
    for (options, is_writable) in [("size=64k", true), ("size=64k,ro", false), ("size=64k,nr_inodes=1", false), ("size=64k", true), ("remount,bind,ro", false)] {
        machine.root().exec(["mount", "-t", "tmpfs", "-o", options, "small", "/mnt"]).await?;
        let filesystem = Filesystem::observe(&machine, Path::new("/mnt")).await?;
        assert_eq!(filesystem.writable_bytes() > 0, is_writable, "{options}: {filesystem:?}");
    }
    machine.root().exec(shell(ODD_NAMES)).await?;
    let filesystem = Filesystem::observe(&machine, Path::new("/srv/a #b")).await?;
    assert_eq!((filesystem.device.as_str(), filesystem.mount.as_path()), ("my #data", Path::new("/srv/a #b")), "beside a mount whose name is no UTF-8");
    Ok(())
}
