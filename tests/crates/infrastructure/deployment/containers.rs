use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};

use rstest::rstest;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Id, ProcessReference};
use zirbana_backup::Selection;
use zirbana_deployment::containers::volumes::versions::Origin;
use zirbana_deployment::host::ownership::{Component, ServiceRole};
use zirbana_deployment::state::volumes::{Mounts, NamedStorage, NamedVolume, Published, VolumeSource};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::folder_on_this_computer("./dataset", None)]
#[case::folder_named_like_a_kind("volumes/dataset", None)]
#[case::whole_volume("volume:uploads", Some(""))]
#[case::folder_of_a_volume("volume:uploads/2026-12-29/raw", Some("2026-12-29/raw"))]
fn a_version_comes_from_a_folder_here_or_in_another_volume(#[case] text: &str, #[case] within: Option<&str>) -> Result<(), Box<dyn Error>> {
    let want = match within {
        None => Origin::Folder(text.into()),
        Some(path) => Origin::Volume { volume: Id::parse_name("uploads")?, path: path.into() },
    };
    assert_eq!(text.parse::<Origin>()?, want, "`{text}`");
    Ok(())
}

#[test]
fn a_version_comes_back_from_an_archive_by_its_name_alone() -> Result<(), Box<dyn Error>> {
    let read = ["archive:latest", "archive:0198f2b4-7c1e-7000-8000-000000000007", "archive:newest"].map(|text| text.parse::<Origin>().ok());
    let exact = "0198f2b4-7c1e-7000-8000-000000000007".parse()?;
    assert_eq!(read, [Some(Origin::Archive(Selection::Latest)), Some(Origin::Archive(Selection::Exact(exact))), None]);
    Ok(())
}

#[test]
fn programs_mount_the_published_version_alone_and_cannot_write_to_it() -> Result<(), Box<dyn Error>> {
    let published = Published { version: "5e".repeat(32).parse()?, folder: Uuid::from_u128(2) };
    let mounts = Mounts::Versions { targets: BTreeSet::new(), published: Some(published) };
    let storage = NamedStorage::Shared { filesystem: Id::parse_name("media")?, directory: Uuid::from_u128(1), mounts };
    let dataset = NamedVolume { volume: "shop-dataset".to_owned(), archive: None, storage };
    let files = "00000000-0000-0000-0000-000000000002/files".to_owned();
    assert_eq!(dataset.source(), VolumeSource { volume: dataset.volume, subpath: Some(files), read_only: true });
    Ok(())
}

#[test]
fn a_container_tells_without_a_record_what_it_belongs_to() -> Result<(), Box<dyn Error>> {
    let (process, instance) = ("app:shop/process:db".parse::<ProcessReference>()?, literal!(Name, "db"));
    let components = [
        Component::Process { process: process.clone(), replica: None },
        Component::Process { process, replica: NonZero::new(2) },
        Component::Container("container:db".parse()?),
        Component::Service { instance: instance.clone(), role: ServiceRole::Server },
        Component::Service { instance: instance.clone(), role: ServiceRole::Pooler },
        Component::Service { instance, role: ServiceRole::Router },
        Component::Ingress,
        Component::Tunnel("zone:example.com".parse()?),
    ];
    let read = components.iter().map(|component| Component::read(Some(&HashMap::from([component.label()])))).collect::<Option<Vec<_>>>();
    assert_eq!(read.as_deref(), Some(&components[..]));
    Ok(())
}
