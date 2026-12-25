use core::error::Error;
use core::iter;
use std::path::Path;

use itertools::Itertools;
use serde_json::Value;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::facts::Host;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_reports_what_its_kernel_states_and_counts_at_that_moment() -> Result<(), Box<dyn Error>> {
    const FREEZE: &str = "cat /proc/meminfo >/srv/meminfo && mount --bind /srv/meminfo /proc/meminfo";
    const STATED: &str = r#". /etc/os-release
        echo "/kernel $(uname -r)"; echo "/architecture $(dpkg --print-architecture)"; echo "/bootId $(cat /proc/sys/kernel/random/boot_id)"
        echo "/distribution/id $ID"; echo "/distribution/version $VERSION_ID"; echo "/cpus $(getconf _NPROCESSORS_ONLN)"
        while read -r field size _; do
            case $field in MemTotal:) echo "/memory/totalBytes $((size * 1024))";; MemAvailable:) echo "/memory/availableBytes $((size * 1024))";; esac
        done </proc/meminfo
        awk '{print "/activity/uptimeSeconds", $1}' /proc/uptime
        awk 'NR == 1 {printf "%s/user %.2f\n%s/nice %.2f\n%s/system %.2f\n", at, $2 / 100, at, $3 / 100, at, $4 / 100}' at=/activity/cpuSeconds /proc/stat
        for scope in cpu/some memory/some memory/full io/some io/full; do sed -n "s|^${scope#*/} .*total=|/pressure/$scope/total |p" "/proc/pressure/${scope%/*}"; done
        for link in /sys/class/net/*/statistics; do
            name=${link%/*} name=/activity/interfaces/${name##*/}
            echo "$name/receivedBytes $(cat "$link/rx_bytes")"; echo "$name/receiveErrors $(cat "$link/rx_errors")"
            echo "$name/sentBytes $(cat "$link/tx_bytes")"; echo "$name/sendErrors $(cat "$link/tx_errors")"
        done
        for disk in /sys/class/block/*; do
            awk '$1 + $5 {printf "%s/number %s\n%s/reads %.0f\n%s/readBytes %.0f\n%s/writes %.0f\n%s/writtenBytes %.0f\n", at, number, at, $1, at, $3 * 512, at, $5, at, $7 * 512}' "at=/activity/disks/${disk##*/}" "number=$(cat "$disk/dev")" "$disk/stat"
        done"#;
    const ROUNDING: f64 = 0.006;
    let (container, _) = Container::start().await?;
    container.configure("MaxSessions 3", "")?;
    let machine = Machine::from(container.connect().await?);
    machine.exec(shell(FREEZE, [""; 0]), &[], Privilege::Root).await?;
    let stated = async || Ok::<_, Box<dyn Error>>(String::from_utf8(machine.exec(shell(STATED, [""; 0]), &[], Privilege::User).await?)?);
    let (before, host, after) = (stated().await?, Host::observe(&machine).await?, stated().await?);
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
    assert!(before.contains("/sentBytes ") && before.contains("/writtenBytes "), "the kernel counts traffic: {before}");
    let filesystems = host.activity.filesystems.0?;
    let root = Filesystem::observe(&machine, Path::new("/")).await?;
    assert_eq!(filesystems.iter().find(|held| held.mount == Path::new("/")).map(|held| held.capacity_bytes), Some(root.capacity_bytes));
    assert_eq!(filesystems.iter().map(|held| &held.device).filter(|device| device.starts_with("/dev/")).duplicates().collect::<Vec<_>>(), [""; 0], "a disk counts once: {filesystems:?}");
    Ok(())
}

#[tokio::test]
async fn a_source_that_cannot_be_read_takes_its_own_facts_alone() -> Result<(), Box<dyn Error>> {
    const SOURCES: [(&str, &[&str]); 9] = [
        ("/usr/lib/os-release", &["/distribution"]),
        ("/proc/sys/kernel/random/boot_id", &["/bootId"]),
        ("/proc/stat", &["/cpus", "/activity/cpuSeconds"]),
        ("/proc/meminfo", &["/memory"]),
        ("/proc/loadavg", &["/load"]),
        ("/proc/pressure/io", &["/pressure/io"]),
        ("/proc/uptime", &["/activity/uptimeSeconds"]),
        ("/proc/diskstats", &["/activity/disks"]),
        ("/usr/bin/stat", &["/activity/filesystems"]),
    ];
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(shell("install -m 000 /dev/null /srv/closed", [""; 0]), &[], Privilege::Root).await?;
    for (source, want) in iter::once(("/srv/closed", [].as_slice())).chain(SOURCES) {
        machine.exec(["mount", "--bind", "/srv/closed", source], &[], Privilege::Root).await?;
        let report = serde_json::to_value(Host::observe(&machine).await?)?;
        machine.exec(["umount", source], &[], Privilege::Root).await?;
        let lost = SOURCES.iter().flat_map(|(_, facts)| *facts).copied().filter(|fact| report.pointer(&format!("{fact}/error")).is_some());
        assert_eq!(lost.collect::<Vec<_>>(), want, "without `{source}`: {report:#}");
    }
    Ok(())
}

#[tokio::test]
async fn a_filesystem_has_writable_bytes_exactly_when_the_topmost_mount_takes_one() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let folder = "/srv/two #words";
    machine.exec(["mkdir", folder], &[], Privilege::Root).await?;
    for (source, options, is_writable) in [("free", "size=64k", true), ("closed", "size=64k,ro", false), ("full", "size=64k,nr_inodes=1", false), ("again", "size=64k", true), ("again", "remount,bind,ro", false)] {
        machine.exec(["mount", "-t", "tmpfs", "-o", options, source, folder], &[], Privilege::Root).await?;
        let filesystem = Filesystem::observe(&machine, Path::new(folder)).await?;
        let written = machine.run(shell(r#"echo byte >"$1/file""#, [folder]), &[], Privilege::Root).await?.status == ExitStatus::Exited(0);
        assert_eq!((filesystem.capacity_bytes, filesystem.writable_bytes() > 0, written, filesystem.device.as_str()), (65_536, is_writable, is_writable, source));
    }
    Ok(())
}
