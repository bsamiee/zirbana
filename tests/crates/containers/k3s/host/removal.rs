use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use tokio::net::TcpStream;
use tokio::time::sleep;
use zirbana_docker_tests::image;
use zirbana_k3s::members::halt;
use zirbana_k3s::{K3sError, Members};
use zirbana_k3s_tests::{Hosts, NEWER, converge, policy, tokens};
use zirbana_kubernetes_tests::{FOLDER, deadline, get_page, on_node, program, project, start};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn containers_outlive_k3s_until_their_host_is_halted_and_docker_stays_when_k3s_goes() -> Result<(), Box<dyn Error + Send + Sync>> {
    const LEFT: &str = r#"
        rules=$(iptables-save && ip6tables-save)
        grep -E '(KUBE|CNI|FLANNEL)-' <<<"$rules" || :
        ip -brief link | grep -oE '^(cni0|flannel[^ ]*|kube-ipvs0)' || :
        ls -d /usr/local/bin/k3s /etc/rancher /run/k3s /var/lib/kubelet /var/lib/cni 2>/dev/null || :
        find /var/lib/rancher ! -type d ! -path '*/db/snapshots/*'
        find /etc/systemd/system -name 'k3s*'"#;
    let (hosts, policy) = (Hosts::launch(["a"], &[NEWER]).await?, policy());
    let topology = hosts.topology(&["a"], NEWER, None)?;
    let members = Members { topology: &topology, tokens: &tokens("first")?, machines: &hosts.machines, policy: &policy, .. };
    hosts.sh("a", &format!("docker run --quiet --detach --publish 8090:80 {}", image("static_web_server")?))?;
    converge(members).await?;
    let snapshot = members.take_snapshot("kept").await?;
    let namespace = members.connect().await?.namespace("beat", project("shop")?);
    namespace.create(deadline()).await?;
    let version = namespace.version("beat", "r1");
    let beating = program(&hosts.busybox("a")?, "beat=0; while :; do beat=$((beat + 1)); echo $beat >/host/beat; sleep 0.1; done");
    start(&version, on_node("a", version.workload(&beating)), 1).await?;

    let beat = async || {
        let earlier = hosts.sh("a", &format!("cat {FOLDER}/beat"))?;
        sleep(Duration::from_secs(1)).await;
        Ok::<_, Box<dyn Error + Send + Sync>>(earlier != hosts.sh("a", &format!("cat {FOLDER}/beat"))?)
    };
    hosts.sh("a", "systemctl stop k3s")?;
    assert!(beat().await?, "K3s leaves its containers running");
    halt(hosts.machine("a")?, policy.grace).await?;
    assert!(!beat().await?, "the host counts as stopped");

    members.uninstall().await?;
    assert_eq!(hosts.sh("a", LEFT)?, "");
    hosts.sh("a", &format!("test -s '/var/lib/rancher/k3s/server/db/snapshots/{}'", snapshot.name))?;
    get_page(TcpStream::connect((hosts.system("a")?.address, 8090)).await?).await?;
    hosts.provide_releases("a")?;
    converge(members).await
}

#[tokio::test]
async fn neither_a_mounted_volume_nor_a_foreign_k3s_is_passed_over() -> Result<(), Box<dyn Error + Send + Sync>> {
    const FOREIGN: &str = "[Service]\nExecStart=/bin/sleep infinity";
    let (hosts, policy) = (Hosts::launch(["a"], &[NEWER]).await?, policy());
    let topology = hosts.topology(&["a"], NEWER, None)?;
    hosts.sh("a", "mkdir -p /run/k3s/held && mount -t tmpfs none /run/k3s/held && systemd-run --quiet --unit=holder --working-directory=/run/k3s/held sleep infinity")?;
    assert_matches!(halt(hosts.machine("a")?, policy.grace).await, Err(K3sError::StillRunning { left, .. }) if left.iter().eq(["mount /run/k3s/held"]));
    hosts.sh("a", "systemctl stop holder")?;
    halt(hosts.machine("a")?, policy.grace).await?;

    hosts.system("a")?.exec(&["sh", "-ec", "cat >/etc/systemd/system/k3s.service"], FOREIGN)?;
    let refused = Members { topology: &topology, tokens: &tokens("first")?, machines: &hosts.machines, policy: &policy, .. }.converge(Duration::from_mins(1)).finish().await;
    assert_matches!(refused, Err(K3sError::Foreign { path, .. }) if path.ends_with("k3s.service"));
    assert_eq!(hosts.sh("a", "cat /etc/systemd/system/k3s.service")?, FOREIGN);
    Ok(())
}
