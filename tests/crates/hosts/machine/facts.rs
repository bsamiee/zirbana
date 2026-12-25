use core::assert_matches;
use core::error::Error;
use core::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
#[cfg(feature = "opentelemetry")]
use itertools::Itertools;
#[cfg(feature = "opentelemetry")]
use opentelemetry_proto::tonic::common::v1::any_value;
#[cfg(feature = "opentelemetry")]
use opentelemetry_proto::tonic::metrics::v1::{metric::Data, number_data_point::Value};
use serde_json::json;
use zirbana_machine::facts::network::Interface;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_machine::facts::{Host, PressureResource};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::with_host;
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_partial_linux_report_retains_independent_capacity_and_network_observations() -> Result<(), Box<dyn Error>> {
    with_host(linux, async |client| {
        let name = client.host().to_owned();
        let machine = Machine::from(client);
        let (observed, filesystem, interfaces) = tokio::join!(Host::observe(&machine), Filesystem::observe(&machine, Path::new("/srv/data")), Interface::observe(&machine));
        let observed = observed?;
        assert_matches!(observed.boot_id.0.as_ref().map_err(Arc::as_ref),
            Err(MachineError::Malformed { host: observed, subject, source: Some(_) }) if observed == &name && subject == "reply to `cat /proc/sys/kernel/random/boot_id`");
        assert_matches!(observed.pressure.get(&PressureResource::Io).and_then(|pressure| pressure.0.as_ref().err()).map(Arc::as_ref),
            Some(MachineError::Command { host: observed, source: CommandError { command, status: ExitStatus::Exited(4), stderr } })
                if observed == &name && command == "cat /proc/pressure/io" && stderr == "pressure accounting unavailable");
        let report = serde_json::to_string(&observed)?.parse::<serde_json::Value>()?;
        assert_eq!(
            ["architecture", "operatingSystem", "kernel", "cpus", "memory", "distribution", "load"].map(|key| report.get(key).unwrap_or(&serde_json::Value::Null)),
            [
                &json!("arm64"),
                &json!("linux"),
                &json!("6.19.12-edge"),
                &json!(3),
                &json!({"totalBytes":8_389_632,"availableBytes":0,"swap":{"totalBytes":4096,"freeBytes":1024}}),
                &json!({"id":"edge","version":"39.2","name":"Edge Linux"}),
                &json!([0.5, 1.25, 0.75]),
            ],
        );
        assert_eq!(report.pointer("/pressure/cpu").ok_or("missing cpu pressure")?, &json!({"some":{"avg10":4.2,"avg60":7.5,"avg300":1.2,"total":360_009}}));
        assert_eq!(
            report.pointer("/pressure/memory").ok_or("missing memory pressure")?,
            &json!({
                "some":{"avg10":2.7,"avg60":1.64,"avg300":6.1,"total":2242},
                "full":{"avg10":0.2,"avg60":0.03,"avg300":0.41,"total":1997},
            })
        );
        assert_eq!(
            report.get("activity").ok_or("missing activity")?,
            &json!({
                "uptimeSeconds": 4210.57,
                "cpuSeconds": {"user":1.8,"nice":0.01,"system":0.02,"idle":9.0,"iowait":0.3},
                "disks": {"vda":{"reads":120,"readBytes":1_024_000,"writes":7,"writtenBytes":8192}},
                "interfaces": {"eth7":{"receivedBytes":9001,"receiveErrors":2,"sentBytes":512,"sendErrors":1}},
                "filesystems": [
                    {"device":"/dev/vda1","kind":"ext4","mount":"/","options":"rw,relatime","capacityBytes":1_024_000,"freeBytes":409_600,"availableBytes":358_400,"totalInodes":64,"freeInodes":9},
                    {"device":"disk#1","kind":"xfs","mount":"/my data","options":"ro,nosuid","capacityBytes":8192,"freeBytes":4096,"availableBytes":4096,"totalInodes":0,"freeInodes":0},
                    {"device":"/dev/loop0","kind":"squashfs","mount":"/snap/core/1","options":"ro,errors=continue","capacityBytes":131_072,"freeBytes":0,"availableBytes":0,"totalInodes":7,"freeInodes":0},
                    {"device":"/dev/vdb2","kind":"ext4","mount":"/srv/data","options":"ro,nosuid,errors=remount-ro","capacityBytes":4096,"freeBytes":0,"availableBytes":0,"totalInodes":1,"freeInodes":1},
                ],
            })
        );
        assert!(observed.to_string().ends_with(" · / 63% full"), "a read-only image is always full: {observed}");
        assert_matches!(report.pointer("/bootId/error"), Some(serde_json::Value::String(message)) if message.contains(&name));
        assert_matches!(report.pointer("/pressure/io/error"), Some(serde_json::Value::String(message)) if message.contains("pressure accounting unavailable"));

        let filesystem = filesystem?;
        assert_eq!(filesystem.writable_bytes(), 0, "the read-only mount has a known writable capacity of zero");
        assert_eq!(
            serde_json::to_value(filesystem)?,
            json!({
                "device": "/dev/vdb2", "kind": "ext4", "mount": "/srv/data", "options": "ro,nosuid,errors=remount-ro",
                "capacityBytes": 1_064_960, "freeBytes": 372_736, "availableBytes": 299_008, "totalInodes": 64, "freeInodes": 64
            })
        );
        let interfaces = interfaces?;
        assert_eq!(interfaces.iter().flat_map(Interface::routable_addresses).collect::<Vec<_>>(), ["192.0.2.73".parse::<IpAddr>()?, "2001:db8::19".parse()?],);
        assert_eq!(
            serde_json::to_value(interfaces)?,
            json!([
                {"index":4,"name":"eth7","mtu":1450,"state":"UP","addresses":[
                    {"network":"192.0.2.73/25","scope":"global"}, {"network":"2001:db8::19/64","scope":"global"},
                    {"network":"2001:db8::17/64","scope":"global","tentative":true}, {"network":"2001:db8::71/64","scope":"global","dadFailed":true},
                    {"network":"fe80::23/64","scope":"link"}, {"network":"2001:db8::21/64","scope":"global","temporary":true}
                ]},
                {"index":9,"name":"tun8","mtu":null,"state":"UNKNOWN","addresses":[],"link":{"kind":"tun"}},
            ])
        );
        Ok(())
    })
    .await
}

#[cfg(feature = "opentelemetry")]
#[tokio::test]
async fn host_counters_state_the_boot_they_count_from() -> Result<(), Box<dyn Error>> {
    with_host(linux, async |client| {
        let observed = "2026-12-23T10:00:00Z".parse::<jiff::Timestamp>()?;
        let host = Host::observe(&Machine::from(client)).await?;
        let sums = host.metrics(observed).filter_map(|metric| match metric.data {
            Some(Data::Sum(sum)) => Some(sum),
            _ => None,
        });
        let booted = u64::try_from(observed.as_nanosecond())? - 4_210_570_000_000;
        let starts = sums.flat_map(|sum| sum.data_points.into_iter().map(move |point| (sum.is_monotonic, point.start_time_unix_nano))).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(starts.into_iter().collect::<Vec<_>>(), [(false, 0), (true, booted)], "a restart between two samples shows in the start, and a level has none");
        Ok(())
    })
    .await
}

#[cfg(feature = "opentelemetry")]
#[tokio::test]
async fn host_metrics_carry_the_names_units_and_states_dashboards_read() -> Result<(), Box<dyn Error>> {
    with_host(linux, async |client| {
        let host = Host::observe(&Machine::from(client)).await?;
        let points = host.metrics("2026-12-23T10:00:00Z".parse()?).flat_map(|metric| {
            let points = match metric.data {
                Some(Data::Sum(sum)) => sum.data_points,
                Some(Data::Gauge(gauge)) => gauge.data_points,
                _ => Vec::new(),
            };
            points.into_iter().map(move |point| {
                let attributes = point.attributes.into_iter().filter_map(|attribute| match attribute.value?.value? {
                    any_value::Value::StringValue(text) => Some(format!("{}={text}", attribute.key)),
                    any_value::Value::IntValue(whole) => Some(format!("{}={whole}", attribute.key)),
                    _ => None,
                });
                let state = attributes.collect::<Vec<_>>().join(",");
                let value = match point.value {
                    Some(Value::AsInt(whole)) => whole.to_string(),
                    Some(Value::AsDouble(fraction)) => fraction.to_string(),
                    None => String::new(),
                };
                format!("{} {} {state} {value}", metric.name, metric.unit)
            })
        });
        assert_eq!(
            points.filter(|point| !point.contains("system.filesystem.mode=ro")).sorted().collect::<Vec<_>>(),
            [
                "system.cpu.linux.pressure.some_time s  0.360009",
                "system.cpu.load_average.15m {thread}  0.75",
                "system.cpu.load_average.1m {thread}  0.5",
                "system.cpu.load_average.5m {thread}  1.25",
                "system.cpu.logical.count {cpu}  3",
                "system.cpu.time s cpu.mode=idle 9",
                "system.cpu.time s cpu.mode=iowait 0.3",
                "system.cpu.time s cpu.mode=nice 0.01",
                "system.cpu.time s cpu.mode=system 0.02",
                "system.cpu.time s cpu.mode=user 1.8",
                "system.disk.io By system.device=vda,disk.io.direction=read 1024000",
                "system.disk.io By system.device=vda,disk.io.direction=write 8192",
                "system.disk.operations {operation} system.device=vda,disk.io.direction=read 120",
                "system.disk.operations {operation} system.device=vda,disk.io.direction=write 7",
                "system.filesystem.limit By system.device=/dev/vda1,system.filesystem.mountpoint=/,system.filesystem.type=ext4,system.filesystem.mode=rw 1024000",
                "system.filesystem.usage By system.device=/dev/vda1,system.filesystem.mountpoint=/,system.filesystem.type=ext4,system.filesystem.mode=rw,system.filesystem.state=free 358400",
                "system.filesystem.usage By system.device=/dev/vda1,system.filesystem.mountpoint=/,system.filesystem.type=ext4,system.filesystem.mode=rw,system.filesystem.state=reserved 51200",
                "system.filesystem.usage By system.device=/dev/vda1,system.filesystem.mountpoint=/,system.filesystem.type=ext4,system.filesystem.mode=rw,system.filesystem.state=used 614400",
                "system.memory.limit By  8389632",
                "system.memory.linux.available By  0",
                "system.memory.linux.pressure.full_time s  0.001997",
                "system.memory.linux.pressure.some_time s  0.002242",
                "system.memory.usage By system.memory.state=available 0",
                "system.memory.usage By system.memory.state=used 8389632",
                "system.memory.utilization 1 system.memory.state=available 0",
                "system.memory.utilization 1 system.memory.state=used 1",
                "system.network.errors {error} network.interface.name=eth7,network.io.direction=receive 2",
                "system.network.errors {error} network.interface.name=eth7,network.io.direction=transmit 1",
                "system.network.io By network.interface.name=eth7,network.io.direction=receive 9001",
                "system.network.io By network.interface.name=eth7,network.io.direction=transmit 512",
                "system.paging.usage By system.paging.state=free 1024",
                "system.paging.usage By system.paging.state=used 3072",
                "system.paging.utilization 1 system.paging.state=free 0.25",
                "system.paging.utilization 1 system.paging.state=used 0.75",
                "system.uptime s  4210.57",
            ],
        );
        Ok(())
    })
    .await
}

// --- [NATIVE_REPLIES] ------------------------------------------------------------------

fn linux(command: &str) -> (u32, Vec<u8>) {
    const TABLE: &str = r"28 1 253:1 / / rw,relatime shared:1 - ext4 /dev/vda1 rw
31 28 253:1 /srv/www /exported ro,relatime - ext4 /dev/vda1 rw
33 28 0:21 / /proc rw - proc proc rw
35 28 7:0 / /snap/core/1 ro - squashfs /dev/loop0 ro,errors=continue
40 28 0:44 / /srv/remote rw - nfs4 files:/export rw,hard
41 28 0:45 / /srv/unreadable rw - fuse.portal portal rw
52 28 253:9 / /my\040data ro,nosuid - xfs disk\0431 rw
90 28 253:17 / /srv/data rw,relatime shared:2 - xfs /dev/vdb1 rw
93 90 253:19 / /srv/data/below rw - ext4 /dev/vdb3 rw
96 90 253:18 / /srv/data rw,nosuid - ext4 /dev/vdb2 ro,errors=remount-ro";
    let words = shlex::split(command).unwrap_or_default();
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    let around = ["4096 260 91 73 64 -1", "/srv/data", TABLE].map(|field| [field, "\0"].concat()).concat();
    let (status, output) = match command {
        "ip -json -details address show" => (
            0,
            r#"[
            {"ifindex":4,"ifname":"eth7","mtu":1450,"operstate":"UP","flags":["UP","LOWER_UP"],"addr_info":[
                {"local":"192.0.2.73","prefixlen":25,"scope":"global"},{"local":"2001:db8::19","prefixlen":64,"scope":"global"},
                {"local":"2001:db8::17","prefixlen":64,"scope":"global","tentative":true},{"local":"2001:db8::71","prefixlen":64,"scope":"global","dadfailed":true},
                {"local":"fe80::23","prefixlen":64,"scope":"link"},{"local":"2001:db8::21","prefixlen":64,"scope":"global","temporary":true}
            ]},
            {"ifindex":6,"ifname":"eth3","flags":["BROADCAST"],"addr_info":[{"local":"192.0.2.92","prefixlen":25,"scope":"global"}]},
            {"ifindex":9,"ifname":"tun8","flags":["UP"],"operstate":"OTHER","linkinfo":{"info_kind":"tun"}}
        ]"#,
        ),
        _ => match words.as_slice() {
            ["cat", "/proc/self/mountinfo"] => (0, TABLE),
            ["sh", "-c", _, "sh", "/srv/data"] => (0, around.as_str()),
            ["sh", "-c", _, "sh", "/", "/proc", "/srv/unreadable", "/snap/core/1", "/my data", "/srv/data"] =>
                (0, "4 4096 2 1 1 0 0\n0 1024 1000 400 350 64 9\n1 4096 0 0 0 0 0\n5 4096 1 0 0 1 1\n3 131072 1 0 0 7 0\n"),
            ["sh", "-c", _, "sh", "12", probes @ ..] => return (0, probes.iter().flat_map(|probe| answered(probe)).collect()),
            _ => (127, command),
        },
    };
    (status, output.as_bytes().to_vec())
}

fn answered(probe: &str) -> Vec<u8> {
    let (status, output) = match probe {
        "uname -srm" => (0, "Linux 6.19.12-edge aarch64\n"),
        "test -e /etc/os-release || exec cat /usr/lib/os-release; exec cat /etc/os-release" => (0, "ID=edge\nVERSION_ID=39.2\nPRETTY_NAME=\"Edge Linux\"\n"),
        "cat /proc/sys/kernel/random/boot_id" => (0, "unknown-boot\n"),
        "cat /proc/stat" => (0, "cpu  180 1 2 900 30\ncpu0 30 0 1 300 10\ncpu3 50 1 1 300 10\ncpu19 100 0 0 300 10\nintr 8290\nctxt 77\nbtime 1797740000\nprocesses 91\n"),
        "cat /proc/meminfo" => (0, "MemTotal:       8193 kB\nMemFree:        1087 kB\nMemAvailable:      0 kB\nSwapTotal:         4 kB\nSwapFree:          1 kB\n"),
        "cat /proc/loadavg" => (0, "0.50 1.25 0.75 1/83 3969\n"),
        "cat /proc/pressure/cpu" => (0, "some avg10=4.20 avg60=7.50 avg300=1.20 total=360009\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"),
        "cat /proc/pressure/memory" => (0, "some avg10=2.70 avg60=1.64 avg300=6.10 total=2242\nfull avg10=0.20 avg60=0.03 avg300=0.41 total=1997\n"),
        "cat /proc/uptime" => (0, "4210.57 9000.12\n"),
        "cat /proc/diskstats" => (0, " 253 0 vda 120 0 2000 40 7 0 16 3 0 9 12 0 0 0 0\n   7 0 loop0 0 0 0 0 0 0 0 0 0 0 0\n"),
        "cat /proc/net/dev" => (
            0,
            concat!(
                "Inter-|   Receive                                                |  Transmit\n",
                " face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n",
                "  eth7: 9001 12 2 0 0 0 0 0 512 4 1 0 0 0 0 0\n"
            ),
        ),
        "cat /proc/pressure/io" => (4, "pressure accounting unavailable\n"),
        _ => (127, probe),
    };
    let [stdout, stderr] = if status == 0 { [output, ""] } else { ["", output.trim_end()] };
    let encoded = STANDARD.encode(format!("{stdout}\0{stderr}\0{status}"));
    [encoded.as_bytes(), b"\0"].concat()
}
