use core::error::Error;
use std::collections::BTreeSet;

use zirbana_machine::Machine;
use zirbana_ssh_tests::with_host;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_package_counts_as_installed_while_one_of_its_architectures_is() -> Result<(), Box<dyn Error>> {
    const PACKAGES: &str = "installed\tlibssl3t64\nhalf-configured\tlibssl3t64\nconfig-files\tnginx\nunpacked\tcurl\n";
    let reply = |command: &str| if command.contains("dpkg-query") { (0, PACKAGES.into()) } else { (0, b"apt-get".to_vec()) };
    with_host(reply, async |client| {
        let installed = Machine::from(client).installed_packages(&["curl", "libssl3t64", "nginx"]).await?;
        assert_eq!(installed, BTreeSet::from(["libssl3t64".to_owned()]));
        Ok(())
    })
    .await
}
