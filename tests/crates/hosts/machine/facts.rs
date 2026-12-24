use core::assert_matches;
use core::error::Error;
use core::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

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

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_partial_linux_report_retains_independent_capacity_and_network_observations() -> Result<(), Box<dyn Error>> {
    with_host(linux, async |client| {
        let name = client.host().to_owned();
        let machine = Machine::from(client);
        let (observed, filesystem, interfaces) = tokio::join!(Host::observe(&machine), Filesystem::observe(&machine, Path::new("/srv/data")), Interface::observe(&machine));
        let observed = observed?;
        assert_matches!(observed.boot_id.0.as_ref().map_err(Arc::as_ref),
            Err(MachineError::Malformed { host: observed, subject, source: Some(_) }) if observed == &name && subject == "boot identity");
        assert_matches!(observed.pressure.get(&PressureResource::Io).and_then(|pressure| pressure.0.as_ref().err()).map(Arc::as_ref),
            Some(MachineError::Exited { host: observed, command, status: 4, stderr })
                if observed == &name && command == "cat /proc/pressure/io" && stderr == "pressure accounting unavailable\n");
        let report = serde_json::to_value(observed)?;
        assert_eq!(
            ["architecture", "operatingSystem", "kernel", "cpus", "memory", "distribution", "load"].map(|key| report.get(key).unwrap_or(&serde_json::Value::Null)),
            [
                &json!("arm64"),
                &json!("linux"),
                &json!("6.19.12-edge"),
                &json!(3),
                &json!({"totalBytes":8_389_632,"availableBytes":0}),
                &json!({"id":"edge","version":"39.2","name":"Edge Linux"}),
                &json!([0.87, 1.42, 0.33]),
            ],
        );
        assert_eq!(report.pointer("/pressure/cpu").ok_or("missing cpu pressure")?, &json!({"some":{"avg10":4.2,"avg60":7.5,"avg300":1.2,"totalMicroseconds":360_009}}));
        assert_eq!(
            report.pointer("/pressure/memory").ok_or("missing memory pressure")?,
            &json!({
                "some":{"avg10":2.7,"avg60":1.64,"avg300":6.1,"totalMicroseconds":2242},
                "full":{"avg10":0.2,"avg60":0.03,"avg300":0.41,"totalMicroseconds":1997},
            })
        );
        assert_matches!(report.pointer("/bootId/error"), Some(serde_json::Value::String(message)) if message.contains(&name));
        assert_matches!(report.pointer("/pressure/io/error"), Some(serde_json::Value::String(message)) if message.contains("pressure accounting unavailable"));

        let filesystem = filesystem?;
        assert_eq!(filesystem.writable_bytes(), Some(0), "the read-only mount has a known writable capacity of zero");
        assert_eq!(
            serde_json::to_value(filesystem)?,
            json!({
                "id": 0xc431, "kind": "ext2/ext3", "capacityBytes": 1_064_960, "freeBytes": 372_736,
                "availableBytes": 299_008, "totalInodes": 64, "freeInodes": 51,
                "mount": {"target":"/srv/data", "source":"/dev/vdb2", "options":"ro,nosuid"}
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
                let state = point.attributes.into_iter().map(|attribute| (attribute.key, attribute.value.and_then(|value| value.value))).next();
                let state = state.and_then(|(key, value)| if let Some(any_value::Value::StringValue(text)) = value { Some(format!("{key}={text}")) } else { None });
                let value = match point.value {
                    Some(Value::AsInt(whole)) => whole.to_string(),
                    Some(Value::AsDouble(fraction)) => fraction.to_string(),
                    None => String::new(),
                };
                format!("{} {} {} {value}", metric.name, metric.unit, state.unwrap_or_default())
            })
        });
        assert_eq!(
            points.collect::<Vec<_>>(),
            [
                "system.cpu.logical.count {cpu}  3",
                "system.memory.limit By  8389632",
                "system.memory.usage By system.memory.state=used 8389632",
                "system.memory.usage By system.memory.state=available 0",
                "system.memory.utilization 1 system.memory.state=used 1",
                "system.memory.utilization 1 system.memory.state=available 0",
                "system.memory.linux.available By  0",
                "system.cpu.linux.pressure.some_time s  0.360009",
                "system.memory.linux.pressure.some_time s  0.002242",
                "system.memory.linux.pressure.full_time s  0.001997",
                "system.linux.pressure.average 1 system.linux.pressure.resource=cpu 0.042",
                "system.linux.pressure.average 1 system.linux.pressure.resource=cpu 0.075",
                "system.linux.pressure.average 1 system.linux.pressure.resource=cpu 0.012",
                "system.linux.pressure.average 1 system.linux.pressure.resource=memory 0.027000000000000003",
                "system.linux.pressure.average 1 system.linux.pressure.resource=memory 0.016399999999999998",
                "system.linux.pressure.average 1 system.linux.pressure.resource=memory 0.061",
                "system.linux.pressure.average 1 system.linux.pressure.resource=memory 0.002",
                "system.linux.pressure.average 1 system.linux.pressure.resource=memory 0.0003",
                "system.linux.pressure.average 1 system.linux.pressure.resource=memory 0.0040999999999999995",
            ],
        );
        Ok(())
    })
    .await
}

// --- [NATIVE_REPLIES] ------------------------------------------------------------------

fn linux(command: &str) -> (u32, Vec<u8>) {
    let words = shlex::split(command).unwrap_or_default();
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    let capacity = "c431 4096 260 91 73 64 51 ext2/ext3\n";
    let mount = r#"{"filesystems":[{"target":"/srv/data","source":"/dev/vdb2","options":"ro,nosuid"}]}"#;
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
            ["sh", "-c", _, "sh", stat, find, "/srv/data"] if stat.starts_with("exec stat -f ") && find.starts_with("exec findmnt ") =>
                return (0, format!("{ok}\0{capacity}\0\0{ok}\0{mount}\n\0\0", ok = 0).into_bytes()),
            ["sh", "-c", _, "sh", commands @ ..] => {
                let reads = commands
                    .iter()
                    .map(|probe| match *probe {
                        "uname -srm" => Some("0\0Linux 6.19.12-edge aarch64\n\0\0"),
                        "test -e /etc/os-release || exec cat /usr/lib/os-release; exec cat /etc/os-release" => Some("0\0ID=edge\nVERSION_ID=39.2\nPRETTY_NAME=\"Edge Linux\"\n\0\0"),
                        "cat /proc/sys/kernel/random/boot_id" => Some("0\0unknown-boot\n\0\0"),
                        "cat /proc/stat" => Some("0\0cpu 180 1 2\ncpu0 30 2 5\ncpu3 50 1 1\ncpu19 100 7 4\nintr 8290\n\0\0"),
                        "cat /proc/meminfo" => Some("0\0MemTotal:       8193 kB\nMemFree:        1087 kB\nMemAvailable:      0 kB\n\0\0"),
                        "cat /proc/loadavg" => Some(concat!("0\0", "0.87 1.42 0.33 1/83 3969\n\0\0")),
                        "cat /proc/pressure/cpu" => Some("0\0some avg10=4.20 avg60=7.50 avg300=1.20 total=360009\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n\0\0"),
                        "cat /proc/pressure/memory" => Some("0\0some avg10=2.70 avg60=1.64 avg300=6.10 total=2242\nfull avg10=0.20 avg60=0.03 avg300=0.41 total=1997\n\0\0"),
                        "cat /proc/pressure/io" => Some("4\0\0pressure accounting unavailable\n\0"),
                        _ => None,
                    })
                    .collect::<Option<String>>();
                return reads.map_or_else(|| (127, command.as_bytes().to_vec()), |reads| (0, reads.into_bytes()));
            }
            _ => (127, command),
        },
    };
    (status, output.as_bytes().to_vec())
}
