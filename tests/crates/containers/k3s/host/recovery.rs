use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use nonempty_collections::nev;
use tokio::time::{sleep, timeout};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::{Endpoint, Network, Outage, Service};
use zirbana_k3s::configuration::{NodeName, ObjectStorage, Tokens};
use zirbana_k3s::membership::{Action, Reason};
use zirbana_k3s::snapshots::{Recovery, Stage};
use zirbana_k3s::{K3sError, Members, connect};
use zirbana_k3s_tests::{Hosts, NEWER, converge, policy, tokens};
use zirbana_object_storage::REGION;

use crate::host::{read_marks, stop_before, voters, write_mark};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(5);

const INVOCATION: &str = "systemctl show --property=InvocationID --value k3s";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn create_bucket(network: &Network) -> Result<(ObjectStorage, Endpoint), Box<dyn Error + Send + Sync>> {
    const KEY: AccessKey<'static> = AccessKey { id: "admin", secret: "admin-trial", session_token: None };
    let service = Service::seaweedfs(KEY.id, KEY.secret)?;
    let joined = network.join(&service.container)?;
    zirbana_object_storage::Endpoint::new(&service.url(), REGION).open(KEY)?.s3().create_bucket().bucket("snapshots").send().await?;
    let endpoint = format!("http://{}:{}", joined.address, service.port).parse()?;
    let storage = ObjectStorage { endpoint, region: REGION.to_owned(), bucket: "snapshots".to_owned(), folder: "trial".to_owned(), access_key: KEY.id.to_owned(), secret_key: KEY.secret.into(), .. };
    Ok((storage, joined))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_cluster_comes_back_from_its_bucket_after_all_of_its_servers_were_lost() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (mut hosts, policy) = (Hosts::launch(["a"], &[NEWER]).await?, policy());
    let (storage, _joined) = create_bucket(&hosts.network).await?;
    let (topology, first, second) = (hosts.topology(&["a"], NEWER, Some(&storage))?, tokens("first")?, tokens("second")?);
    let members = Members { topology: &topology, tokens: &first, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    write_mark(members, "kept").await?;
    let snapshot = members.take_snapshot("trial").await?;
    write_mark(members, "late").await?;
    converge(Members { tokens: &second, ..members }).await?;

    hosts.replace("a").await?;
    hosts.add(["b"]).await?;
    let (topology, fenced, asked) = (hosts.topology(&["a", "b"], NEWER, Some(&storage))?, BTreeSet::from(["a".into(), "b".into()]), Recovery::new(snapshot, None));
    let members = Members { topology: &topology, tokens: &second, machines: &hosts.machines, fenced: &fenced, recovery: Some(&asked), policy: &policy, .. };
    assert_matches!(members.converge(WITHIN).finish().await, Err(K3sError::UnknownToken { .. }));

    let known = Tokens { former: vec![first.declared.clone()], ..second.clone() };
    let members = Members { tokens: &known, ..members };
    stop_before(members, |action| matches!(action, Action::Resume { .. })).await?;
    let begun = Recovery { stage: Stage::Begun, ..asked.clone() };
    let mut recovery = Members { recovery: Some(&begun), ..members }.converge(WITHIN);
    let restored = loop {
        if let Action::Resume { recovery, .. } = recovery.next().await??.ok_or("the cluster settled before")? {
            break recovery.clone();
        }
    };
    let members = Members { recovery: restored.as_ref(), ..members };
    converge(members).await?;
    assert_eq!(members.volumes().await?, Vec::new());
    assert_eq!((voters(members).await?, read_marks(members).await?), (["a", "b"].map(NodeName::from).into(), BTreeSet::from(["kept".to_owned()])));
    Ok(())
}

#[tokio::test]
async fn a_recovery_reads_the_snapshot_and_asks_for_each_host_before_it_stops_the_cluster() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (hosts, policy) = (Hosts::launch(["a", "b"], &[NEWER]).await?, policy());
    let (topology, both) = (hosts.topology(&["a"], NEWER, None)?, hosts.topology(&["a", "b"], NEWER, None)?);
    let members = Members { topology: &topology, tokens: &tokens("first")?, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    let (snapshot, running) = (members.take_snapshot("trial").await?, hosts.sh("a", INVOCATION)?);
    let asked = Recovery::new(snapshot.clone(), None);

    let (members, stopped) = (Members { topology: &both, recovery: Some(&asked), ..members }, BTreeSet::from(["b".into()]));
    hosts.sh("a", &format!("cd /var/lib/rancher/k3s/server/db/snapshots; cp '{0}' /srv/whole; truncate --size=$(($(stat -c %s '{0}') / 2)) '{0}'", snapshot.name))?;
    let refused = Members { fenced: &stopped, ..members }.converge(WITHIN).finish().await;
    assert_matches!(refused, Err(K3sError::Damaged { .. }), "half a snapshot");

    hosts.sh("a", &format!("cp /srv/whole '/var/lib/rancher/k3s/server/db/snapshots/{}'", snapshot.name))?;
    assert_eq!(members.converge(WITHIN).finish().await?, Err(Reason::Unfenced("b".into())), "a host that never ran K3s may stand in for one that still does");
    assert_eq!(hosts.sh("a", INVOCATION)?, running, "nothing was stopped");
    Ok(())
}

#[tokio::test]
async fn a_recovery_that_a_silent_host_prevents_gives_the_cluster_back() -> Result<(), Box<dyn Error + Send + Sync>> {
    const STEADY: Duration = Duration::from_secs(20);
    let (hosts, policy) = (Hosts::launch(["a", "b"], &[NEWER]).await?, policy());
    let (topology, both) = (hosts.topology(&["a"], NEWER, None)?, hosts.topology(&["a", "b"], NEWER, None)?);
    let members = Members { topology: &topology, tokens: &tokens("first")?, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;

    let (asked, fenced, server) = (Recovery::new(members.take_snapshot("trial").await?, None), BTreeSet::from(["b".into()]), hosts.machine("a")?);
    let mut recovery = Members { topology: &both, fenced: &fenced, recovery: Some(&asked), ..members }.converge(WITHIN);
    assert_matches!(recovery.next().await??, Some(Action::Halt { .. }));
    hosts.system("b")?.interrupt(Outage::PowerLoss).map(drop)?;
    let former = hosts.sh("a", INVOCATION)?;
    let returning = async {
        let answering = async {
            while hosts.sh("a", INVOCATION).is_ok_and(|running| running == former) || !matches!(connect(nev![server.clone()]).await, Ok(cluster) if cluster.version().await.is_ok()) {
                sleep(Duration::from_secs(1)).await;
            }
        };
        timeout(Duration::from_mins(2), answering).await.map_err(|_| "the cluster never answered again")?;
        let running = hosts.sh("a", INVOCATION)?;
        sleep(STEADY).await;
        assert_eq!(hosts.sh("a", INVOCATION)?, running, "K3s runs on while the other host stays silent");
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    };
    tokio::select! {
        returned = returning => returned,
        next = recovery.next() => Err(format!("nothing could be restored, yet {next:?}").into()),
    }
}
