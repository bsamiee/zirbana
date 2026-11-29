use std::path::Path;

use rstest::rstest;
use zirbana_planner::folder::{Home, Own, SESSION, Subfolder, kept};

// --- [PATHS] ---------------------------------------------------------------------------

#[rstest]
#[case::folder(Own::Folder, "")]
#[case::tend_lock(Own::TendLock, "tend.lock")]
#[case::deadlines_listed(Own::In(Subfolder::Deadlines), "deadlines")]
#[case::lima_home(Own::In(Subfolder::Lima), "lima")]
#[case::variables(Own::Environment { name: "zirbana.tools.local.sync" }, "daemons/zirbana.tools.local.sync.env")]
#[case::manual_property_list(Own::Job { name: "zirbana.tools.home.exporter" }, "daemons/zirbana.tools.home.exporter.plist")]
#[case::job_log(Own::Log { name: "zirbana.tend.785167436a92" }, "logs/zirbana.tend.785167436a92.log")]
#[case::session_log(Own::Log { name: SESSION }, "logs/session.log")]
#[case::deadline_by_container_id(Own::Deadline { id: "4f1c0a9e2b7d6c3e" }, "deadlines/4f1c0a9e2b7d6c3e")]
#[case::session_socket(Own::Socket { version: "1.4.2" }, "session/1.4.2.sock")]
#[case::socket_lock(Own::SocketLock { version: "1.4.2" }, "session/1.4.2.sock.lock")]
#[case::session_lock(Own::SessionLock { version: "1.5.0" }, "session/1.5.0.lock")]
#[case::fixture_lock(Own::FixtureLock { instance: "shared" }, "fixture/shared.lock")]
#[case::project_lock(Own::ProjectLock { project: "tools.local" }, "store/tools.local.lock")]
#[case::reading(Own::Reading { key: "9b1e07c4d2a85f36" }, "readings/9b1e07c4d2a85f36")]
#[case::snapshot_repository(Own::Snapshot { key: "c41d7a0be93f5826" }, "snapshots/c41d7a0be93f5826")]
#[case::guest(Own::Guest, "lima/zirbana")]
#[case::guest_lock(Own::GuestLock, "lima/start.lock")]
#[case::limactl(Own::Limactl, "bin/limactl")]
#[case::install_script(Own::Install, "lib/install.sh")]
fn each_file_of_the_engine_sits_at_its_path_under_the_folder_of_its_scope(
    #[values((Home::User(Path::new("/Users/dev")), "/Users/dev/.zirbana"), (Home::System, "/var/lib/zirbana"))] (home, root): (Home<'_>, &str),
    #[case] own: Own<'_>,
    #[case] path: &str,
) {
    assert_eq!(kept(home, own), Path::new(root).join(path), "{own:?} under {home:?}");
}

#[rstest]
#[case::engines_listed(Own::In(Subfolder::Engine), "/Users/dev/.zirbana/engine", "/usr/local/sbin/zirbana/engine")]
#[case::own_copy(Own::Engine { version: "1.4.2" }, "/Users/dev/.zirbana/engine/1.4.2/zirbana", "/usr/local/sbin/zirbana/engine/1.4.2/zirbana")]
#[case::uploads(Own::Uploads { name: "zirbana.tools.local.sync" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync", "/usr/local/sbin/zirbana/daemons/zirbana.tools.local.sync")]
#[case::uploaded_binary(
    Own::Upload { name: "zirbana.tools.local.sync", file: "syncd" },
    "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd",
    "/usr/local/sbin/zirbana/daemons/zirbana.tools.local.sync/syncd"
)]
fn a_program_a_supervisor_runs_sits_in_the_user_folder_or_under_usr_local_sbin_for_the_system(#[case] own: Own<'_>, #[case] user: &str, #[case] system: &str) {
    let got = (kept(Home::User(Path::new("/Users/dev")), own), kept(Home::System, own));
    assert_eq!(got, (Path::new(user).to_path_buf(), Path::new(system).to_path_buf()), "{own:?}");
}
