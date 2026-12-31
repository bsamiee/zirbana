use core::{assert_matches, error::Error};

use rstest::rstest;
use secrecy::SecretString;
use zirbana_docker::{Namespace, Project};
use zirbana_object_storage::container::{ContainerError, ServerConfig, Storage};
use zirbana_object_storage::servers::Engine;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::data_beside_its_volume(Engine::Seaweedfs, "dir")]
#[case::data_beside_its_volume(Engine::Rustfs, "RUSTFS_VOLUMES")]
#[case::root_password_beside_its_file(Engine::Rustfs, "RUSTFS_SECRET_KEY")]
fn a_setting_the_configuration_writes_itself_is_refused_by_its_name(#[case] engine: Engine, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    let encryption_key = SecretString::from("key");
    let config = ServerConfig { engine, encryption_key: &encryption_key, storage: Storage::Disposable, settings: [(name.to_owned(), "7".to_owned())].into(), .. };
    let image = format!("docker.io/library/store@sha256:{}", "0".repeat(64)).parse()?;
    let refused = config.container(&Project::new(Namespace::new("trial"), "shop"), "store", image, None);
    assert_matches!(refused, Err(ContainerError::Configured(setting)) if setting == name);
    Ok(())
}
