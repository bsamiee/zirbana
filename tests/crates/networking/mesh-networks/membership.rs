use core::time::Duration;

use reqwest::Method;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::Owner;
use zirbana_accounts_tests::{Bytes, Loss, Objects, Outcome, Request, swept};
use zirbana_faults::Fault;
use zirbana_mesh_networks::{Detachment, Enrollment, MeshError};

use crate::fixtures::{ControlPlane, MEMBER, NETBIRD, Program, ROUTER, TAILSCALE, World, run_netbird};

// --- [FIXTURES] ------------------------------------------------------------------------

fn enrollment() -> Enrollment<'static> { Enrollment { request: Uuid::new_v4(), name: "web", within: Duration::from_secs(5) } }

fn run_cut_off(program: &mut Program, objects: &mut Objects, command: &str) -> (u32, String) {
    let known = program.login.clone();
    let answer = run_netbird(program, objects, command);
    program.login = program.login.take().or(known);
    answer
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::tailscale(TAILSCALE, None)]
#[case::a_tailnet_with_another_device_of_that_name(TAILSCALE, Some("web.example.ts.net"))]
#[case::netbird(NETBIRD, None)]
fn a_join_repeated_after_a_lost_write_or_a_deletion_ends_with_one_member_and_no_key(
    #[case] plane: ControlPlane,
    #[case] taken: Option<&str>,
    #[values(Fault::LostReply, Fault::LostRequest)] fault: Fault,
    #[values(false, true)] is_deleted: bool,
) -> Outcome {
    plane.on_a_machine(async |world| {
        swept(fault, async |point| {
            world.restart().await?;
            world.shelf.change(|objects| taken.iter().for_each(|name| objects.stock(&format!("{}/n7", plane.peers), &json!({ "name": name, "addresses": ["100.64.0.7"] }))));
            let (enrollment, others) = (enrollment(), world.names());
            let first = world.internet.losing_writes(point, Loss::Closed, world.join(&enrollment)).await;
            if is_deleted {
                world.shelf.change(|objects| objects.remove(&format!("{}/{MEMBER}", plane.peers)));
            }
            let membership = world.join(&enrollment).await?;
            let name = taken.map_or_else(|| enrollment.name.to_owned(), |_| Owner::name(enrollment.name, enrollment.request));
            assert_eq!((world.names(), world.keys()), ([others, vec![name]].concat(), 0), "{point}: after {first:?}");
            assert_eq!(membership.member.owner, Some(enrollment.request), "{point}: the member belongs to the request");
            assert_eq!(world.program.lock().commands.iter().find(|command| command.contains("secret")), None, "{point}: the key stands in a command");
            Ok(())
        })
        .await
    })
}

#[rstest]
#[case::with_its_only_program(&[0], true)]
#[case::with_its_only_program_while_the_machine_is_lost(&[0], false)]
#[case::with_the_second_program_after_the_first(&[0, 1], true)]
#[case::with_the_first_program_after_the_second(&[1, 0], true)]
fn a_membership_ends_wherever_a_reply_is_lost(
    #[values(TAILSCALE, NETBIRD, ControlPlane { run: run_cut_off, ..NETBIRD })] plane: ControlPlane,
    #[case] leavers: &[usize],
    #[case] answers: bool,
    #[values(true, false)] is_recorded: bool,
) -> Outcome {
    plane.on_a_machine(async |world| {
        swept(Fault::LostReply, async |point| {
            world.restart().await?;
            let (others, machine) = (world.names(), answers.then_some(&world.machine));
            let mut joined = Vec::new();
            for enrollment in leavers.iter().map(|_| enrollment()) {
                joined.push((enrollment.request, world.join(&enrollment).await?));
            }
            let first = joined.first().map(|(request, _)| *request);
            assert!(joined.iter().all(|(_, membership)| membership.member.owner == first), "{point}: all programs share one member");
            for (left, &leaver) in (0..leavers.len()).rev().zip(leavers) {
                let (request, membership) = joined.get(leaver).ok_or("nobody else joined")?;
                let recorded = is_recorded.then_some(membership);
                let first = world.internet.losing_writes(point, Loss::Closed, world.leave(*request, recorded, machine)).await;
                world.leave(*request, recorded, machine).await?;
                assert_eq!((world.names().len() - others.len(), world.program.lock().has_ended), (usize::from(left > 0), left == 0 && answers), "{point}: {left} programs left after {first:?}");
            }
            Ok(())
        })
        .await
    })
}

#[rstest]
#[case::to_this_network("shop", false)]
#[case::to_another_network("other", false)]
#[case::to_another_network_that_is_paused("other", true)]
fn a_login_of_somebody_else_stays_as_it_is(#[values(TAILSCALE, NETBIRD)] plane: ControlPlane, #[case] network: &str, #[case] is_paused: bool) -> Outcome {
    plane.on_a_machine(async |world: &World<'_>| {
        world.log_in(network, is_paused);
        let state = || {
            let program = world.program.lock();
            (world.names(), program.login.clone(), program.has_ended)
        };
        let (before, enrollment) = (state(), enrollment());
        let membership = match world.join(&enrollment).await {
            Err(MeshError::Detached { reason: Detachment::Elsewhere(_), .. }) => None,
            joined => Some(joined?),
        };
        assert_eq!(membership.as_ref().map(|membership| membership.member.owner), (network == "shop").then_some(None), "a member of this network is used, and one of another is refused");
        world.leave(enrollment.request, membership.as_ref(), Some(&world.machine)).await?;
        world.leave(enrollment.request, None, Some(&world.machine)).await?;
        assert_eq!((state(), world.internet.written()), (before, 0), "neither the client nor the control plane was changed");
        Ok(())
    })
}

#[test]
fn a_member_enters_a_group_that_is_declared_later_beside_one_that_somebody_adds_meanwhile() -> Outcome {
    let rival = |request: &Request<Bytes>| {
        let is_read = *request.method() == Method::GET && request.uri().path().ends_with("/groups/later");
        let group = json!({ "name": "later", "peers": [ROUTER] }).to_string();
        is_read.then(|| Request::put(request.uri().clone()).body(Bytes::from(group)).ok()).flatten()
    };
    ControlPlane { rival, ..NETBIRD }.on_a_machine(async |world| {
        let enrollment = enrollment();
        world.join(&enrollment).await?;
        world.shelf.change(|objects| objects.stock("groups/later", &json!({ "name": "later" })));
        World { mesh: (world.plane.mesh)(&["servers", "later"])?, ..world.clone() }.join(&enrollment).await?;
        let groups = world.shelf.change(|objects| objects.rows("groups").map(|(_, group)| (group["name"].clone(), group["peers"].clone())).collect::<Vec<_>>());
        let peers = |ids: &[&str]| ids.iter().map(|id| json!({ "id": id })).collect::<Value>();
        let own = Owner::name(enrollment.name, enrollment.request);
        assert_eq!(groups, [(json!(own), peers(&[MEMBER])), (json!("later"), peers(&[ROUTER, MEMBER])), (json!("servers"), peers(&[ROUTER, "n2", MEMBER]))]);
        Ok(())
    })
}
