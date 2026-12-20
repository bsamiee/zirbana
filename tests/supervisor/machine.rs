use core::assert_matches;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::path::Path;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Config, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use semver::Version;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana_docker::access::{Provision, RELEASE};
use zirbana_machine::baseline::{Baseline, Change, DockerInstallation, Login};
use zirbana_machine::error::MachineError;
use zirbana_machine::host::{Filesystem, Host, PressureResource};
use zirbana_machine::interfaces::Interface;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;

#[rstest]
#[case::bare_user(None, Login::Ungrouped, false, &[Change::Docker(Provision::Install), Change::Docker(Provision::Join), Change::Git])]
#[case::bare_root(None, Login::Root, false, &[Change::Docker(Provision::Install), Change::Git])]
#[case::running_usable_distribution_build(Some((format!("{RELEASE}+distribution.7"), true)), Login::Grouped, true, &[])]
#[case::stopped_supported_release(Some((RELEASE.to_string(), false)), Login::Grouped, true, &[Change::Docker(Provision::Start)])]
#[case::usable_docker_group_membership_missing(Some((RELEASE.to_string(), true)), Login::Ungrouped, true, &[Change::Docker(Provision::Join)])]
#[case::direct_access_without_group_membership(Some((RELEASE.to_string(), true)), Login::Direct, false, &[Change::Git])]
#[case::stopped_obsolete_release(Some(("27.5.1".to_owned(), false)), Login::Grouped, true, &[Change::Docker(Provision::Install)])]
#[case::prerelease_precedes_the_final_release(Some((format!("{RELEASE}-rc.1"), true)), Login::Grouped, true, &[Change::Docker(Provision::Install)])]
#[case::newer_release_is_never_replaced(Some((format!("{}.0.0", RELEASE.major + 1), true)), Login::Root, true, &[])]
fn preparation_orders_only_missing_prerequisites(#[case] docker: Option<(String, bool)>, #[case] login: Login, #[case] git: bool, #[case] want: &[Change]) -> Result<(), semver::Error> {
    let docker = docker.map(|(release, running)| Version::parse(&release).map(|release| DockerInstallation { release, running })).transpose()?;
    let baseline = Baseline { docker, login, git };
    assert_eq!(baseline.preparation().changes(), want, "{baseline:?}");
    Ok(())
}

// --- [HOST_EVIDENCE] -------------------------------------------------------------------

#[tokio::test]
async fn a_partial_linux_report_retains_independent_capacity_and_network_observations() -> Result<(), Box<dyn core::error::Error>> {
    with_host(async |host| {
        let (observed, filesystem, interfaces) = tokio::join!(Host::observe(&host), Filesystem::observe(&host, Path::new("/srv/data")), Interface::observe(&host));
        let observed = observed?;
        assert_matches!(&observed.boot_id, Err(MachineError::BootIdentity { host: observed, .. }) if observed == host.host());
        assert_matches!(observed.pressure.get(&PressureResource::Io), Some(Err(MachineError::Ssh(SshError::Exited { host: observed, status: 4, said, .. })))
            if observed == host.host() && said == "pressure accounting unavailable\n");
        let report = serde_json::to_value(observed)?;
        assert_eq!(
            ["architecture", "operatingSystem", "kernel", "cpus", "memoryBytes", "availableMemoryBytes"].map(|key| &report[key]),
            [&json!("arm64"), &json!("Linux"), &json!("6.19.12-edge"), &json!(3), &json!(8_389_632), &json!(0)],
        );
        assert_eq!(report["pressure"]["cpu"], json!({"some":{"avg10":4.2,"avg60":7.5,"avg300":1.2,"totalMicroseconds":360009}}));
        assert_eq!(report["pressure"]["memory"], json!({
            "some":{"avg10":2.7,"avg60":1.64,"avg300":6.1,"totalMicroseconds":2242},
            "full":{"avg10":0.2,"avg60":0.03,"avg300":0.41,"totalMicroseconds":1997},
        }));
        assert_matches!(report["bootId"].get("error"), Some(Value::String(message)) if message.contains(host.host()));
        assert_matches!(report["pressure"]["io"].get("error"), Some(Value::String(message)) if message.contains("pressure accounting unavailable"));
        assert_eq!(filesystem?, Filesystem { id: 0xc431, capacity_bytes: 1_064_960, free_bytes: 372_736, available_bytes: 299_008 });
        assert_eq!(serde_json::to_value(interfaces?)?, json!([
            {"index":4,"name":"eth7","mtu":1450,"state":"UP","addresses":["192.0.2.73/25","2001:db8::19/64"]},
            {"index":9,"name":"tun8","mtu":null,"state":"UNKNOWN","addresses":[]},
        ]));
        Ok(())
    }).await
}

#[tokio::test]
async fn failed_git_preparation_reports_the_docker_start_that_completed() -> Result<(), Box<dyn core::error::Error>> {
    with_host(async |host| {
        let observed = Baseline::observe(&host).await?;
        assert_eq!(observed, Baseline { docker: Some(DockerInstallation { release: Version::new(39, 7, 1), running: false }), login: Login::Grouped, git: false });
        let expected_host = host.host().to_owned();
        let prepared = observed.preparation().apply(host).await;
        assert_matches!(prepared, Err(MachineError::Preparation { change: Change::Git, completed, source })
            if completed == [Change::Docker(Provision::Start)]
                && matches!(source.as_ref(), MachineError::Ssh(SshError::Exited { host, status: 72, said, .. }) if host == &expected_host && said == "package repository unavailable\n"));
        Ok(())
    }).await
}

// --- [SSH_FIXTURE]

struct Machine { login: PublicKey }

impl Handler for Machine {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, _: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        Ok(match key.public_key == &self.login { true => Auth::Accept, false => Auth::reject() })
    }

    async fn channel_open_session(&mut self, _: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(&mut self, channel: ChannelId, wire: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let (status, output) = match str::from_utf8(wire).unwrap_or_default() {
            "uname -srm" => (0, "Linux 6.19.12-edge aarch64\n"),
            "cat -- /proc/stat" => (0, "cpu 180 1 2\ncpu0 30 2 5\ncpu3 50 1 1\ncpu19 100 7 4\nintr 8290\n"),
            "cat -- /proc/meminfo" => (0, "MemTotal:       8193 kB\nMemFree:        1087 kB\nMemAvailable:      0 kB\n"),
            "cat -- /proc/sys/kernel/random/boot_id" => (0, "unknown-boot\n"),
            "cat -- /proc/pressure/cpu" => (0, "some avg10=4.20 avg60=7.50 avg300=1.20 total=360009\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"),
            "cat -- /proc/pressure/memory" => (0, "some avg10=2.70 avg60=1.64 avg300=6.10 total=2242\nfull avg10=0.20 avg60=0.03 avg300=0.41 total=1997\n"),
            "cat -- /proc/pressure/io" => (4, "pressure accounting unavailable\n"),
            "stat -f -c '%i %S %b %f %a' -- /srv/data" => (0, "c431 4096 260 91 73\n"),
            "ip -json address show up" => (0, r#"[
                {"ifindex":4,"ifname":"eth7","mtu":1450,"operstate":"UP","flags":["UP","LOWER_UP"],"addr_info":[
                    {"local":"192.0.2.73","prefixlen":25},{"local":"2001:db8::19","prefixlen":64},
                    {"local":"2001:db8::17","prefixlen":64,"tentative":true},{"local":"2001:db8::71","prefixlen":64,"dadfailed":true}
                ]},
                {"ifindex":9,"ifname":"tun8","operstate":"OTHER"}
            ]"#),
            "sh -c 'command -v git'" => (1, ""),
            command if command.starts_with("sh -c ") && command.contains("docker version --format") => (0, "1852\0adm docker\u{0}39.7.1\u{0}0\u{0}0\u{0}0\0"),
            command if command.ends_with(" systemctl enable --now docker.service") => (0, ""),
            command if command.starts_with("sh -c ") && command.contains("apt-get install -y -qq git") => (72, "package repository unavailable\n"),
            _ => (127, "fixture received an unexpected command\n"),
        };
        session.channel_success(channel)?;
        match status {
            0 => session.data(channel, output.as_bytes())?,
            _ => session.extended_data(channel, 1, output.as_bytes())?,
        }
        session.exit_status_request(channel, status)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

async fn with_host(test: impl AsyncFnOnce(Connection) -> Result<(), Box<dyn core::error::Error>>) -> Result<(), Box<dyn core::error::Error>> {
    let host = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let login = Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
    let presented = host.public_key().clone();
    let peer = Machine { login: login.public_key().clone() };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("SSH fixture has no bound port")?;
    let serve = async {
        let (socket, _) = listener.accept().await?;
        let (_, stream) = server::start_stream(Arc::new(Config { keys: vec![host], ..Config::default() }), socket, peer).await?;
        stream.await?;
        Err::<(), Box<dyn core::error::Error>>("SSH fixture disconnected before the test completed".into())
    };
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = async { test(Connection::authenticated("127.0.0.1", port, "fixture", login, Some(&presented)).await?).await } => result,
            result = serve => result,
        }
    }).await?
}
