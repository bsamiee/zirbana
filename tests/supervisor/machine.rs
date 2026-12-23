use core::assert_matches;
use core::error::Error;
use core::net::IpAddr;
use std::io;
use std::path::Path;
use std::sync::Arc;

use rstest::rstest;
use semver::Version;
use serde_json::{Value, json};
use zirbana_machine::MachineError;
use zirbana_machine::access::{DockerChange, DockerMembership, DockerState, prepare_docker};
use zirbana_machine::host::{Host, PressureResource};
use zirbana_machine::network::Interface;
use zirbana_machine::storage::Filesystem;
use zirbana_ssh::SshError;

use super::ssh::with_host;

const MINIMUM: Version = Version::new(39, 7, 1);

#[rstest]
#[case::bare_user(None, false, false, false, DockerMembership::Missing, &[DockerChange::Install, DockerChange::Start, DockerChange::Join, DockerChange::Reconnect])]
#[case::bare_root(None, false, false, false, DockerMembership::Root, &[DockerChange::Install, DockerChange::Start])]
#[case::distribution_build(Some("39.7.1+distribution.7"), true, true, true, DockerMembership::Active, &[])]
#[case::stopped_supported(Some("39.7.1"), false, true, false, DockerMembership::Active, &[DockerChange::Start])]
#[case::running_with_an_old_login(Some("39.7.1"), false, true, true, DockerMembership::Pending, &[DockerChange::Reconnect])]
#[case::running_without_group_membership(Some("39.7.1"), false, true, true, DockerMembership::Missing, &[DockerChange::Join, DockerChange::Reconnect])]
#[case::working_access_through_another_policy(Some("39.7.1"), true, true, true, DockerMembership::Missing, &[])]
#[case::stopped_obsolete(Some("38.12.4"), false, true, false, DockerMembership::Active, &[DockerChange::Install, DockerChange::Start])]
#[case::reachable_prerelease(Some("39.7.1-rc.1"), true, true, true, DockerMembership::Active, &[DockerChange::Install, DockerChange::Start])]
#[case::newer_daemon_without_a_cli(Some("40.0.0"), false, false, true, DockerMembership::Active, &[DockerChange::Install, DockerChange::Start])]
fn docker_preparation_orders_the_missing_prerequisites(
    #[case] release: Option<&str>,
    #[case] reachable: bool,
    #[case] cli: bool,
    #[case] service_active: bool,
    #[case] membership: DockerMembership,
    #[case] want: &[DockerChange],
) -> Result<(), semver::Error> {
    let state = DockerState { release: release.map(Version::parse).transpose()?, reachable, cli, service_active, membership };
    assert_eq!(state.changes(&MINIMUM), want, "{state:?}");
    Ok(())
}

#[tokio::test]
async fn failed_group_enrollment_reports_the_daemon_start_that_completed() -> Result<(), Box<dyn Error>> {
    let mut active = false;
    let reply = move |command: &str| match command {
        command if command.contains("docker version --format") && command.ends_with(" sh docker fixture") =>
            (0, format!("{MINIMUM}\0{reachable}\0{cli}\0{active}\0missing\0", reachable = 0, cli = 1, active = u8::from(active)).into_bytes()),
        command if command.contains("systemctl enable --now docker.service") => {
            active = true;
            (0, Vec::new())
        }
        command if active && command.contains("usermod -aG") && command.ends_with(" sh docker fixture") => (72, b"group database is read-only\n".to_vec()),
        command => (127, command.as_bytes().to_vec()),
    };
    with_host(reply, async |mut host| {
        let observed = DockerState::observe(&host, "docker").await?;
        assert_eq!(observed, DockerState { release: Some(MINIMUM), reachable: false, cli: true, service_active: false, membership: DockerMembership::Missing });
        let changes = observed.changes(&MINIMUM);
        assert_eq!(changes, [DockerChange::Start, DockerChange::Join, DockerChange::Reconnect]);
        let failed_host = host.host().to_owned();
        let prepared = prepare_docker(&mut host, &changes, &MINIMUM, "docker", async || Err::<Vec<u8>, _>(io::Error::other("the installed version already meets the baseline"))).await;
        assert_matches!(prepared, Err(MachineError::Preparation { change: DockerChange::Join, completed, source })
            if completed == [DockerChange::Start]
                && matches!(source.as_ref(), MachineError::Ssh(SshError::Exited { host: target, status: 72, said, .. }) if target == &failed_host && said == "group database is read-only\n"));
        assert_eq!(DockerState::observe(&host, "docker").await?, DockerState { service_active: true, ..observed });
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_partial_linux_report_retains_independent_capacity_and_network_observations() -> Result<(), Box<dyn Error>> {
    with_host(linux, async |host| {
        let (observed, filesystem, interfaces) = tokio::join!(Host::observe(&host), Filesystem::observe(&host, Path::new("/srv/data")), Interface::observe(&host));
        let observed = observed?;
        assert_matches!(observed.boot_id.0.as_ref().map_err(Arc::as_ref),
            Err(MachineError::Reading { host: observed, field, source: Some(_) }) if observed == host.host() && field == "boot identity");
        assert_matches!(observed.pressure.get(&PressureResource::Io).and_then(|pressure| pressure.0.as_ref().err()).map(Arc::as_ref),
            Some(MachineError::Ssh(SshError::Exited { host: observed, command, status: 4, said }))
                if observed == host.host() && command == "cat /proc/pressure/io" && said == "pressure accounting unavailable\n");
        let report = serde_json::to_value(observed)?;
        assert_eq!(
            ["architecture", "operatingSystem", "kernel", "cpus", "memory", "distribution", "load"].map(|key| report.get(key).unwrap_or(&Value::Null)),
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
        assert_matches!(report.pointer("/bootId/error"), Some(Value::String(message)) if message.contains(host.host()));
        assert_matches!(report.pointer("/pressure/io/error"), Some(Value::String(message)) if message.contains("pressure accounting unavailable"));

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

// --- [NATIVE_REPLIES] ------------------------------------------------------------------

fn linux(command: &str) -> (u32, Vec<u8>) {
    let words = shlex::split(command).unwrap_or_default();
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    let capacity = "c431 4096 260 91 73 64 51 ext2/ext3\n";
    let mount = r#"{"filesystems":[{"target":"/srv/data","source":"/dev/vdb2","options":"ro,nosuid"}]}"#;
    let (status, output) = match command {
        "ip -json -details address show up" => (
            0,
            r#"[
            {"ifindex":4,"ifname":"eth7","mtu":1450,"operstate":"UP","flags":["UP","LOWER_UP"],"addr_info":[
                {"local":"192.0.2.73","prefixlen":25,"scope":"global"},{"local":"2001:db8::19","prefixlen":64,"scope":"global"},
                {"local":"2001:db8::17","prefixlen":64,"scope":"global","tentative":true},{"local":"2001:db8::71","prefixlen":64,"scope":"global","dadfailed":true},
                {"local":"fe80::23","prefixlen":64,"scope":"link"},{"local":"2001:db8::21","prefixlen":64,"scope":"global","temporary":true}
            ]},
            {"ifindex":9,"ifname":"tun8","operstate":"OTHER","linkinfo":{"info_kind":"tun"}}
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
