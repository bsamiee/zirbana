use core::{assert_matches, error::Error};

use rstest::rstest;
use secrecy::SecretString;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker::{Namespace, Project};
use zirbana_object_storage::container::{ContainerError, ServerConfig, Software, Storage};

// --- [VALUES] --------------------------------------------------------------------------

const ADMINISTRATOR: AccessKey<'static> = AccessKey { id: "admin", secret: "secret", session_token: None };

const SEAWEEDFS: Software<'static> = Software::Seaweedfs { administrator: ADMINISTRATOR, former: None, memory_target: None };

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::folder_of_the_data(SEAWEEDFS, "dir")]
#[case::address_nobody_else_reaches(SEAWEEDFS, "ip.bind")]
#[case::switch_of_the_server_itself(SEAWEEDFS, "s3")]
#[case::file_of_the_root_password(Software::Rustfs, "RUSTFS_SECRET_KEY_FILE")]
#[case::root_password_beside_its_file(Software::Rustfs, "RUSTFS_SECRET_KEY")]
#[case::file_beside_the_root_user(Software::Rustfs, "RUSTFS_ACCESS_KEY_FILE")]
fn a_setting_the_configuration_writes_itself_is_refused_by_its_name(#[case] software: Software<'_>, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    let encryption_key = SecretString::from("key");
    let config = ServerConfig { software, encryption_key: &encryption_key, storage: Storage::Disposable, settings: [(name.to_owned(), "7".to_owned())].into(), .. };
    let image = format!("docker.io/library/store@sha256:{}", "0".repeat(64)).parse()?;
    let refused = config.container(&Project::new(Namespace::new("trial"), "shop"), "store", image, None);
    assert_matches!(refused, Err(ContainerError::Configured(setting)) if setting == name);
    Ok(())
}
