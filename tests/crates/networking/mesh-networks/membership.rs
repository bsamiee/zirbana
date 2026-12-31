use core::{assert_matches, time::Duration};
use std::collections::BTreeSet;
use std::sync::{Arc, nonpoison::Mutex};

use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Owner, ProviderError};
use zirbana_accounts_tests::{Cloud, Loss, Outcome, online, swept};
use zirbana_faults::Fault;
use zirbana_machine::Machine;
use zirbana_mesh_networks::{Detachment, Enrollment, Membership, Mesh, MeshError};
use zirbana_ssh_tests::with_host;

use crate::netbird::{ManagementApi, network_in};
use crate::tailscale::ControlPlane;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const ADDRESS: &str = "100.87.74.78";

#[derive(Debug, Clone)]
pub(crate) struct Client {
    pub(crate) id: String,
    pub(crate) login: String,
    pub(crate) network: String,
}

pub(crate) trait Site: Cloud + Clone + 'static {
    const INTERFACE: &'static str;

    const CLIENT: &'static str;

    fn network(&self) -> Result<Mesh, ProviderError>;

    fn execute(&self, command: &str) -> Option<(u32, Vec<u8>)>;

    fn members(&self) -> Vec<String>;

    fn usable_keys(&self) -> usize;

    fn occupy(&self, network: &str);

    fn evict(&self);

    fn commands(&self) -> Vec<String>;
}

fn enrollment() -> Enrollment<'static> { Enrollment { request: Uuid::new_v4(), name: "web", within: Duration::from_secs(5) } }

pub(crate) async fn on_host<Mocked: Site>(site: &Mocked, test: impl AsyncFnOnce(Machine) -> Outcome) -> Outcome { on_host_of(site, &Arc::default(), test).await }

async fn on_host_of<Mocked: Site>(site: &Mocked, users: &Arc<Mutex<BTreeSet<Uuid>>>, test: impl AsyncFnOnce(Machine) -> Outcome) -> Outcome {
    let address = json!({ "local": ADDRESS, "prefixlen": 32, "scope": "global" });
    let interfaces = json!([{ "ifindex": 7, "ifname": Mocked::INTERFACE, "flags": ["UP"], "mtu": 1280, "operstate": "UNKNOWN", "addr_info": [address] }]).to_string();
    let (site, users) = (site.clone(), Arc::clone(users));
    let profile = |user: &Uuid| format!("/etc/sysctl.d/{}.conf\0\0file\x00644:0:root:0:root:0:0\0\0", Owner::name(Mocked::CLIENT, *user));
    let execute = move |command: &str| match site.execute(command) {
        Some(answer) => answer,
        None if command.contains("folders()") => (0, users.lock().iter().map(profile).collect::<String>().into_bytes()),
        None if command.contains("address show") => (0, interfaces.clone().into_bytes()),
        None => (0, Vec::new()),
    };
    with_host(execute, async |client| test(client.into()).await).await
}

pub(crate) async fn join(network: &Mesh, machine: &Machine, enrollment: &Enrollment<'_>) -> Outcome<Membership> {
    match network.join(machine, enrollment).await {
        Err(MeshError::Exposed { membership, .. }) => Ok(*membership),
        outcome => Err(format!("a scripted host has no service manager to load the tables at boot, so the join cannot end otherwise: {outcome:?}").into()),
    }
}

async fn leave(network: &Mesh, request: Uuid, membership: Option<&Membership>, machine: &Machine) -> Outcome {
    match network.leave(request, membership, Some(machine)).await {
        Ok(_) | Err(MeshError::Firewall(_)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [JOINING]

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_join_repeated_after_a_lost_write_ends_with_one_member_and_no_key<Mocked: Site>(#[case] site: Mocked, #[values(Fault::LostReply, Fault::LostRequest)] fault: Fault) -> Outcome {
    online(site.clone(), async |internet| {
        let test = async |machine: Machine| {
            swept(fault, async |point| {
                internet.reset().await?;
                let (network, enrollment) = (site.network()?, enrollment());
                let first = internet.losing_writes(point, Loss::Closed, network.join(&machine, &enrollment)).await;
                let membership = join(&network, &machine, &enrollment).await?;
                assert_eq!((site.members().len(), site.usable_keys()), (1, 0), "{point}: after {first:?}");
                assert_eq!(membership.member.owner, Some(enrollment.request), "{point}: the member belongs to the request");
                assert_eq!(site.commands().iter().find(|command| command.contains("secret")), None, "{point}: the key stands in a command");
                Ok(())
            })
            .await
        };
        on_host(&site, test).await
    })
}

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_machine_that_was_deleted_at_the_control_plane_joins_again<Mocked: Site>(#[case] site: Mocked) -> Outcome {
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            let (network, enrollment) = (site.network()?, enrollment());
            join(&network, &machine, &enrollment).await?;
            site.evict();
            let membership = join(&network, &machine, &enrollment).await?;
            assert_eq!((site.members().len(), site.usable_keys()), (1, 0), "the client keeps the login of its deleted device");
            assert_eq!(membership.member.owner, Some(enrollment.request), "the member belongs to the request");
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_machine_in_another_network_is_refused_before_a_key_exists<Mocked: Site>(#[case] site: Mocked) -> Outcome {
    online(site.clone(), async |internet| {
        let test = async |machine: Machine| {
            site.occupy("other");
            assert_matches!(site.network()?.join(&machine, &enrollment()).await, Err(MeshError::Detached { reason: Detachment::Elsewhere(_), .. }));
            assert_eq!(internet.written(), 0, "the control plane received no key request");
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[test]
fn a_netbird_client_that_somebody_paused_in_another_network_keeps_its_settings() -> Outcome {
    let site = ManagementApi::default();
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            site.occupy("other");
            site.state.lock().client.iter_mut().for_each(|client| client.login = "down".to_owned());
            assert_matches!(site.network()?.join(&machine, &enrollment()).await, Err(MeshError::Detached { reason: Detachment::Elsewhere(_), .. }));
            assert_eq!(site.commands().iter().find(|command| command.contains("netbird up")), None, "the client is pointed at another server");
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[test]
fn a_netbird_member_enters_a_group_that_is_declared_later() -> Outcome {
    let site = ManagementApi::default();
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            let enrollment = enrollment();
            join(&site.network()?, &machine, &enrollment).await?;
            site.state.lock().objects.insert("groups/backed-up".to_owned(), json!({ "name": "backed-up" }));
            let grouped = join(&network_in(&["servers", "backed-up"])?, &machine, &enrollment).await?;
            let peer = site.state.lock().objects.get(&format!("peers/{}", grouped.member.identity.id)).cloned().ok_or("the member is gone")?;
            let groups = peer.get("groups").and_then(Value::as_array).into_iter().flatten().filter_map(|group| group.get("name")?.as_str().map(str::to_owned)).collect::<BTreeSet<_>>();
            let own = Owner::name("web", enrollment.request);
            assert_eq!(groups, ["backed-up".to_owned(), "servers".to_owned(), own].into());
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[test]
fn a_member_that_somebody_adds_to_a_group_while_a_machine_enters_it_stays_there() -> Outcome {
    let site = ManagementApi::default();
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            let enrollment = enrollment();
            join(&site.network()?, &machine, &enrollment).await?;
            let group = json!({ "id": "backed-up", "name": "backed-up" });
            {
                let mut state = site.state.lock();
                state.objects.insert("groups/backed-up".to_owned(), json!({ "name": "backed-up" }));
                state.assigned_after_listing = Some(("peers/n1".to_owned(), group.clone()))
            };
            let grouped = join(&network_in(&["servers", "backed-up"])?, &machine, &enrollment).await?;
            let state = site.state.lock();
            let grouped = ["n1", grouped.member.identity.id.as_str()].map(|peer| {
                let groups = state.objects.get(&format!("peers/{peer}")).and_then(|peer| peer.get("groups")?.as_array());
                groups.is_some_and(|groups| groups.contains(&group))
            });
            assert_eq!(grouped, [true, true], "the peer of somebody else and the machine");
            Ok(())
        };
        on_host(&site, test).await
    })
}

// --- [LEAVING]

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn two_programs_on_one_machine_share_its_membership_until_the_last_one_leaves<Mocked: Site>(#[case] site: Mocked, #[values(false, true)] is_first_last: bool) -> Outcome {
    online(site.clone(), async |_| {
        let users = Arc::<Mutex<BTreeSet<_>>>::default();
        let test = async |machine: Machine| {
            let (network, first, second) = (site.network()?, enrollment(), enrollment());
            let joined = [(first.request, join(&network, &machine, &first).await?), (second.request, join(&network, &machine, &second).await?)];
            assert_eq!(joined.each_ref().map(|(_, membership)| membership.member.owner), [Some(first.request); 2], "one device for both");
            let [leaver, last] = if is_first_last {
                let [first, second] = joined;
                [second, first]
            } else {
                joined
            };
            let has_stopped = || site.commands().iter().any(|command| command.contains("systemctl disable"));
            users.lock().insert(last.0);
            leave(&network, leaver.0, Some(&leaver.1), &machine).await?;
            assert_eq!((site.members().len(), has_stopped()), (1, false), "the other program still uses it");
            users.lock().clear();
            leave(&network, last.0, Some(&last.1), &machine).await?;
            assert_eq!((site.members().len(), has_stopped()), (0, true), "nobody uses it any more");
            Ok(())
        };
        on_host_of(&site, &users, test).await
    })
}

#[test]
fn a_netbird_client_that_cannot_reach_its_server_stops_once_its_membership_has_ended() -> Outcome {
    let site = ManagementApi::default();
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            let (network, enrollment) = (site.network()?, enrollment());
            let membership = join(&network, &machine, &enrollment).await?;
            site.state.lock().client.iter_mut().for_each(|client| client.id = "cut-off".to_owned());
            leave(&network, enrollment.request, Some(&membership), &machine).await?;
            assert!(site.commands().iter().any(|command| command.contains("systemctl disable")), "the client still runs");
            assert_eq!(site.members(), Vec::<String>::new());
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_member_that_somebody_else_enrolled_is_used_and_stays<Mocked: Site>(#[case] site: Mocked) -> Outcome {
    online(site.clone(), async |internet| {
        let test = async |machine: Machine| {
            site.occupy("shop");
            let (network, enrollment, members) = (site.network()?, enrollment(), site.members());
            let membership = join(&network, &machine, &enrollment).await?;
            assert_eq!(membership.member.owner, None, "somebody else enrolled it");
            for membership in [Some(&membership), None] {
                leave(&network, enrollment.request, membership, &machine).await?;
                assert_eq!((site.members(), internet.written()), (members.clone(), 0), "the control plane received no change");
                assert_eq!(site.commands().iter().find(|command| command.contains("systemctl disable")), None, "the client keeps running");
            }
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_departure_without_the_machine_ends_the_membership_after_any_lost_write<Mocked: Site>(#[case] site: Mocked) -> Outcome {
    online(site.clone(), async |internet| {
        let test = async |machine: Machine| {
            swept(Fault::LostReply, async |point| {
                internet.reset().await?;
                let (network, enrollment) = (site.network()?, enrollment());
                let membership = join(&network, &machine, &enrollment).await?;
                let commands = site.commands().len();
                let first = internet.losing_writes(point, Loss::Closed, network.leave(enrollment.request, Some(&membership), None)).await;
                let _departure = network.leave(enrollment.request, Some(&membership), None).await?;
                assert_eq!((site.members().len(), site.commands().len()), (0, commands), "{point}: after {first:?}");
                Ok(())
            })
            .await
        };
        on_host(&site, test).await
    })
}

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_departure_stops_the_client_of_a_machine_that_answers_with_and_without_the_stored_membership<Mocked: Site>(#[case] site: Mocked, #[values(true, false)] is_stored: bool) -> Outcome {
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            let (network, enrollment) = (site.network()?, enrollment());
            let membership = join(&network, &machine, &enrollment).await?;
            leave(&network, enrollment.request, is_stored.then_some(&membership), &machine).await?;
            assert!(site.commands().iter().any(|command| command.contains("systemctl disable")), "the client still runs");
            assert_eq!(site.members(), Vec::<String>::new());
            Ok(())
        };
        on_host(&site, test).await
    })
}

#[rstest]
#[case::tailscale(ControlPlane::default())]
#[case::netbird(ManagementApi::default())]
fn a_machine_that_was_lost_during_its_first_join_leaves_by_its_request_alone<Mocked: Site>(#[case] site: Mocked) -> Outcome {
    online(site.clone(), async |_| {
        let test = async |machine: Machine| {
            let (network, enrollment) = (site.network()?, enrollment());
            join(&network, &machine, &enrollment).await?;
            let _departure = network.leave(enrollment.request, None, None).await?;
            assert_eq!((site.members(), site.usable_keys()), (Vec::new(), 0));
            Ok(())
        };
        on_host(&site, test).await
    })
}
