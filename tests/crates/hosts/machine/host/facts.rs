use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::facts::storage::Filesystem;
use zirbana_machine::facts::{Activity, Host};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

// --- [FIXTURES] ------------------------------------------------------------------------

fn counts(host: Host) -> Result<BTreeMap<String, u128>, Arc<MachineError>> {
    let hundredths = |seconds: f64| Duration::from_secs_f64(seconds + 0.005).as_millis() / 10;
    let Activity { uptime_seconds, cpu_seconds, disks, interfaces, .. } = host.activity;
    let mut counts = BTreeMap::from([("uptime".to_owned(), hundredths(uptime_seconds.0?))]);
    counts.extend(cpu_seconds.0?.into_iter().map(|(mode, spent)| (mode.to_owned(), hundredths(spent))));
    counts.extend(disks.0?.into_iter().flat_map(|(name, disk)| {
        let stated = [("reads", disk.reads), ("read_bytes", Some(disk.read_bytes)), ("writes", disk.writes), ("written_bytes", Some(disk.written_bytes))];
        stated.map(|(count, value)| (format!("{name}/{count}"), u128::from(value.unwrap_or_default())))
    }));
    counts.extend(interfaces.0?.into_iter().flat_map(|(name, link)| {
        let stated = [("rx_bytes", link.received_bytes), ("rx_errors", link.receive_errors), ("tx_bytes", link.sent_bytes), ("tx_errors", link.send_errors)];
        stated.map(|(count, value)| (format!("{name}/{count}"), u128::from(value)))
    }));
    for (resource, pressure) in host.pressure {
        let stalled = pressure.0?;
        counts.extend([("some", Some(stalled.some)), ("full", stalled.full)].into_iter().filter_map(|(scope, record)| Some((format!("{resource}/{scope}"), u128::from(record?.total)))));
    }
    Ok(counts)
}

fn unread(host: &Host) -> serde_json::Result<BTreeSet<String>> {
    let report = serde_json::to_value(host)?;
    let facts = ["", "/activity", "/pressure"].into_iter().flat_map(|group| {
        let held = report.pointer(group).and_then(Value::as_object).into_iter().flatten();
        held.map(move |(name, fact)| (format!("{group}/{name}"), fact))
    });
    Ok(facts.filter(|(_, fact)| fact.get("error").is_some()).map(|(name, _)| name).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_reports_what_its_kernel_states_and_counts_at_that_moment() -> Result<(), Box<dyn Error>> {
    const STATED: &str = r#"
        . /etc/os-release
        printf '%s\n' "$(uname -r)" "$(dpkg --print-architecture)" "$ID $VERSION_ID" "$(cat /proc/sys/kernel/random/boot_id)" "$(getconf _NPROCESSORS_ONLN)"
        echo "$(($(getconf _PHYS_PAGES) * $(getconf PAGE_SIZE)))""#;
    const COUNTED: &str = r#"
        read -r up _ </proc/uptime; echo "uptime ${up%.*}${up#*.}"
        read -r _ user nice system _ </proc/stat; printf 'user %s\nnice %s\nsystem %s\n' "$user" "$nice" "$system"
        for link in /sys/class/net/*/; do
            name=${link%/}
            for count in rx_bytes rx_errors tx_bytes tx_errors; do echo "${name##*/}/$count $(cat "$link/statistics/$count")"; done
        done
        for disk in /sys/class/block/*; do
            read -r reads _ read _ writes _ written _ <"$disk/stat"
            name=${disk##*/}
            printf '%s\n' "$name/reads $reads" "$name/read_bytes $((read * 512))" "$name/writes $writes" "$name/written_bytes $((written * 512))"
        done
        for scope in cpu/some memory/some memory/full io/some io/full; do sed -n "s|^${scope#*/} .*total=|$scope |p" "/proc/pressure/${scope%/*}"; done"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let counted = async || {
        let printed = String::from_utf8(machine.exec(shell(COUNTED, [""; 0]), &[], Privilege::User).await?)?;
        let lines = printed.lines().map(|line| {
            let (name, count) = line.rsplit_once(' ').ok_or("a line without a count")?;
            Ok((name.to_owned(), count.parse::<u128>()?))
        });
        lines.collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()
    };
    let stated = String::from_utf8(machine.exec(shell(STATED, [""; 0]), &[], Privilege::User).await?)?;
    let before = counted().await?;
    let host = Host::observe(&machine).await?;
    let after = counted().await?;

    let distribution = host.distribution.0.clone()?;
    let named = [distribution.id, distribution.version].map(Option::unwrap_or_default).join(" ");
    let (boot, cpus, memory) = (host.boot_id.0.clone()?, host.cpus.0.clone()?, host.memory.0.clone()?);
    assert_eq!(format!("{}\n{}\n{named}\n{boot}\n{cpus}\n{}\n", host.kernel, host.architecture, memory.total), stated);
    let root = Filesystem::observe(&machine, Path::new("/")).await?;
    let capacity = host.activity.filesystems.0.clone()?.into_iter().find(|filesystem| filesystem.mount == Path::new("/")).map(|filesystem| filesystem.capacity_bytes);
    assert_eq!(capacity, Some(root.capacity_bytes));

    let found = counts(host)?;
    assert!(before.keys().any(|name| name.ends_with("/tx_bytes")), "the kernel counts the traffic of an interface: {before:?}");
    let count = |held: &BTreeMap<String, u128>, name: &str| held.get(name).copied().unwrap_or_default();
    let around = before.iter().map(|(name, &earlier)| (name, earlier, count(&found, name), count(&after, name)));
    let strays = around.filter(|&(_, earlier, read, later)| !(earlier..=later).contains(&read)).collect::<Vec<_>>();
    assert!(strays.is_empty(), "each count lies between the one before and the one after: {strays:?}");
    Ok(())
}

#[tokio::test]
async fn a_source_that_cannot_be_read_takes_its_own_facts_alone() -> Result<(), Box<dyn Error>> {
    const SOURCES: [(&str, &str, &[&str]); 14] = [
        ("closed", "/usr/lib/os-release", &["/distribution"]),
        ("closed", "/proc/sys/kernel/random/boot_id", &["/bootId"]),
        ("closed", "/proc/stat", &["/cpus", "/activity/cpuSeconds"]),
        ("closed", "/proc/meminfo", &["/memory"]),
        ("closed", "/proc/loadavg", &["/load"]),
        ("closed", "/proc/pressure/cpu", &["/pressure/cpu"]),
        ("closed", "/proc/pressure/memory", &["/pressure/memory"]),
        ("closed", "/proc/pressure/io", &["/pressure/io"]),
        ("closed", "/proc/uptime", &["/activity/uptimeSeconds"]),
        ("closed", "/proc/diskstats", &["/activity/disks"]),
        ("closed", "/usr/bin/df", &["/activity/filesystems"]),
        ("garbled", "/proc/sys/kernel/random/boot_id", &["/bootId"]),
        ("garbled", "/proc/meminfo", &["/memory"]),
        ("garbled", "/proc/pressure/io", &["/pressure/io"]),
    ];
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(shell("install -m 000 /dev/null /srv/closed && echo garbled >/srv/garbled", [""; 0]), &[], Privilege::Root).await?;
    assert_eq!(unread(&Host::observe(&machine).await?)?, BTreeSet::new(), "a whole host states every fact");
    for (content, source, want) in SOURCES {
        machine.exec(["mount", "--bind", &format!("/srv/{content}"), source], &[], Privilege::Root).await?;
        let lost = unread(&Host::observe(&machine).await?)?;
        machine.exec(["umount", source], &[], Privilege::Root).await?;
        assert_eq!(lost, want.iter().copied().map(str::to_owned).collect::<BTreeSet<_>>(), "{content} `{source}`");
    }
    Ok(())
}

#[tokio::test]
async fn a_filesystem_has_writable_bytes_exactly_when_it_takes_one() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(["mkdir", "/srv/small"], &[], Privilege::Root).await?;
    for (options, is_writable) in [("size=64k", true), ("size=64k,ro", false), ("size=64k,nr_inodes=1", false)] {
        machine.exec(["mount", "-t", "tmpfs", "-o", options, "small", "/srv/small"], &[], Privilege::Root).await?;
        let filesystem = Filesystem::observe(&machine, Path::new("/srv/small")).await?;
        let written = machine.run(shell("echo byte >/srv/small/file", [""; 0]), &[], Privilege::Root).await?.status == ExitStatus::Exited(0);
        machine.exec(["umount", "/srv/small"], &[], Privilege::Root).await?;
        let stated = filesystem.writable_bytes().is_some_and(|bytes| bytes > 0);
        assert_eq!((filesystem.capacity_bytes, stated, written), (65_536, is_writable, is_writable), "{options}: {filesystem:?}");
        assert_eq!(filesystem.mount.0?.source, "small");
    }
    Ok(())
}
