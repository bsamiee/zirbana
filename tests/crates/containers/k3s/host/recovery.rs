use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::{Endpoint, Network, Outage, Service};
use zirbana_k3s::configuration::{NodeName, ObjectStorage, Tokens};
use zirbana_k3s::membership::{Action, Reason};
use zirbana_k3s::snapshots::{Recovery, Stage};
use zirbana_k3s::{K3sError, Members};
use zirbana_k3s_tests::{Hosts, NEWER, converge, policy, tokens};
use zirbana_object_storage::REGION;

use crate::host::{MARKS, stop_before, voters};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(5);
const INVOCATION: &str = "systemctl show --property=InvocationID --value k3s";

// --- [FIXTURES] ------------------------------------------------------------------------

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
    hosts.sh("a", "k3s kubectl create configmap kept")?;
    let snapshot = members.take_snapshot("trial").await?;
    hosts.sh("a", "k3s kubectl create configmap late")?;
    converge(Members { tokens: &second, ..members }).await?;

    hosts.replace("a").await?;
    hosts.add(["b"]).await?;
    let (topology, fenced, asked) = (hosts.topology(&["a", "b"], NEWER, Some(&storage))?, BTreeSet::from(["a".into(), "b".into()]), Recovery::new(snapshot, None));
    let members = Members { topology: &topology, tokens: &second, machines: &hosts.machines, fenced: &fenced, recovery: Some(&asked), policy: &policy, .. };
    assert_matches!(members.converge(WITHIN).finish().await, Err(K3sError::UnknownToken { .. }));

    let known = Tokens { former: vec![first.declared.clone()], ..second.clone() };
    let members = Members { tokens: &known, ..members };
    stop_before(members, |action| matches!(action, Action::Start { .. })).await?;
    let begun = Recovery { stage: Stage::Begun, ..asked.clone() };
    let mut recovery = Members { recovery: Some(&begun), ..members }.converge(WITHIN);
    while !matches!(recovery.next().await??.ok_or("the cluster settled before")?, Action::Start { .. }) {}
    let members = Members { recovery: recovery.recovery(), ..members };
    converge(members).await?;
    assert_eq!(members.volumes().await?, Vec::new());
    assert_eq!((voters(members).await?, hosts.sh("a", MARKS)?.as_str()), (["a", "b"].map(NodeName::from).into(), "configmap/kept"));
    Ok(())
}

#[tokio::test]
async fn a_recovery_stops_the_cluster_for_a_whole_snapshot_alone_and_gives_it_back_when_a_host_falls_silent() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (hosts, policy) = (Hosts::launch(["a", "b"], &[NEWER]).await?, policy());
    let (topology, both) = (hosts.topology(&["b"], NEWER, None)?, hosts.topology(&["a", "b"], NEWER, None)?);
    let members = Members { topology: &topology, tokens: &tokens("first")?, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    let (snapshot, running) = (members.take_snapshot("trial").await?, hosts.sh("b", INVOCATION)?);
    let (asked, other) = (Recovery::new(snapshot.clone(), None), BTreeSet::from(["a".into()]));
    let recovering = Members { topology: &both, recovery: Some(&asked), ..members };
    assert_eq!(recovering.converge(WITHIN).finish().await?, Err(Reason::Unfenced("a".into())), "a host that never ran K3s may stand in for one that still does");

    let recovering = Members { fenced: &other, ..recovering };
    hosts.sh("b", &format!("cd /var/lib/rancher/k3s/server/db/snapshots; cp '{0}' /srv/whole; truncate --size=$(($(stat -c %s '{0}') / 2)) '{0}'", snapshot.name))?;
    assert_matches!(recovering.converge(WITHIN).finish().await, Err(K3sError::Damaged { .. }), "half a snapshot");
    hosts.sh("b", &format!("cp /srv/whole '/var/lib/rancher/k3s/server/db/snapshots/{}'", snapshot.name))?;
    assert_eq!(hosts.sh("b", INVOCATION)?, running, "nothing was stopped");

    let mut recovery = recovering.converge(Duration::from_mins(3));
    assert_matches!(recovery.next().await??, Some(Action::Halt { first, .. }) if first == NodeName::from("b"), "`b` holds the snapshot, and `a` comes before it");
    let _outage = hosts.system("a")?.interrupt(Outage::PowerLoss)?;
    assert_eq!(recovery.finish().await?, Err(Reason::Unanswered(other.clone())));
    assert_ne!(hosts.sh("b", INVOCATION)?, running, "K3s was stopped before the other host fell silent");
    assert_eq!(voters(members).await?, ["b".into()].into());
    Ok(())
}
