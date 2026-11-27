use std::path::Path;

use rstest::rstest;
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_types::Scope;

// --- [PATHS] ---------------------------------------------------------------------------

#[rstest]
#[case::folder(Own::Folder, "")]
#[case::tend_lock(Own::TendLock, "tend.lock")]
#[case::deadlines_listed(Own::In(Subfolder::Deadlines), "deadlines")]
#[case::lima_home(Own::In(Subfolder::Lima), "lima")]
#[case::own_copy(Own::Engine { version: "1.4.2" }, "engine/1.4.2/zirbana")]
#[case::variables(Own::Environment { name: "zirbana.tools.local.sync" }, "daemons/zirbana.tools.local.sync.env")]
#[case::manual_property_list(Own::Job { name: "zirbana.tools.home.exporter" }, "daemons/zirbana.tools.home.exporter.plist")]
#[case::uploads(Own::Uploads { name: "zirbana.tools.local.sync" }, "daemons/zirbana.tools.local.sync")]
#[case::uploaded_binary(Own::Upload { name: "zirbana.tools.local.sync", file: "syncd" }, "daemons/zirbana.tools.local.sync/syncd")]
#[case::job_log(Own::Log { name: "zirbana.tend.785167436a92" }, "logs/zirbana.tend.785167436a92.log")]
#[case::session_log(Own::SessionLog, "logs/session.log")]
#[case::deadline_by_container_id(Own::Deadline { id: "4f1c0a9e2b7d6c3e" }, "deadlines/4f1c0a9e2b7d6c3e")]
#[case::session_socket(Own::Session { version: "1.4.2" }, "session/1.4.2.sock")]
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
    #[values((Scope::User, "/Users/dev/.zirbana"), (Scope::System, "/var/lib/zirbana"))] (scope, root): (Scope, &str),
    #[case] own: Own<'_>,
    #[case] path: &str,
) {
    assert_eq!(kept(scope, Path::new("/Users/dev"), own), Path::new(root).join(path), "{own:?} under {scope:?}");
}
