use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use zirbana_docker_tests::Outage;
use zirbana_k3s::Members;
use zirbana_k3s::configuration::NodeName;
use zirbana_k3s::membership::{Action, Reason, Step};
use zirbana_k3s_tests::{Hosts, NEWER, converge, policy};

use crate::host::{read_marks, voters, write_mark};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_cluster_keeps_its_data_through_another_token_the_loss_of_a_server_and_the_departure_of_another() -> Result<(), Box<dyn Error + Send + Sync>> {
    const SERVERS: [&str; 3] = ["a", "b", "c"];
    const LEFT: &str = "`b` left etcd";
    const RESTART: &str = r#"
        systemctl restart --no-block k3s
        timeout 90 bash -c "until journalctl --quiet --boot --unit=k3s | grep --quiet 'tombstone file has been detected but --server is empty'; do sleep 1; done""#;
    let (mut hosts, policy) = (Hosts::launch(SERVERS, &[NEWER]).await?, policy());
    let (first, second) = (hosts.topology(&SERVERS, NEWER, "first", None)?, hosts.topology(&SERVERS, NEWER, "second", None)?);
    let members = Members { topology: &first, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    write_mark(members, "kept").await?;

    let members = Members { topology: &second, ..members };
    converge(members).await?;
    hosts.system("b")?.reboot()?;
    converge(members).await?;

    let lost = BTreeSet::from([NodeName::from("c")]);
    let _outage = hosts.system("c")?.interrupt(Outage::PowerLoss)?;
    assert_eq!(members.converge(Duration::from_secs(30), async |_| ()).await?, Err(Reason::Unanswered(lost.clone())));

    hosts.replace("c").await?;
    let topology = hosts.topology(&SERVERS, NEWER, "second", None)?;
    let members = Members { topology: &topology, machines: &hosts.machines, policy: &policy, .. };
    assert_eq!(members.converge(Duration::from_mins(2), async |_| ()).await?, Err(Reason::Unfenced("c".into())), "the former `c` may still run");
    converge(Members { fenced: &lost, ..members }).await?;
    assert_eq!((voters(members).await?, read_marks(members).await?), (SERVERS.map(NodeName::from).into(), BTreeSet::from(["kept".to_owned()])));

    let without = hosts.topology(&["a", "c"], NEWER, "second", None)?;
    let members = Members { topology: &without, ..members };
    let before = async |step: &Step| match step {
        Step::Run(command) if matches!(command.action(), Action::Remove(_)) => Err(LEFT.into()),
        Step::Run(_) | Step::Wait(_) | Step::Settled => Ok::<Option<String>, Box<dyn Error + Send + Sync>>(None),
    };
    let left = members.converge(Duration::from_mins(5), before).await;
    assert_eq!(left.map_err(|failure| failure.to_string()), Err(LEFT.to_owned()));
    hosts.sh("b", RESTART)?;
    converge(members).await?;
    assert_eq!((voters(members).await?, read_marks(members).await?), (["a", "c"].map(NodeName::from).into(), BTreeSet::from(["kept".to_owned()])), "K3s on `b` never joined again by itself");
    Ok(())
}
