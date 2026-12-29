use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerConfig, ContainerInspectResponse};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use zirbana::app::process::Lifecycle;
use zirbana::container::{Container, Lifetime};
use zirbana::literal;
use zirbana::quantities::Duration;
use zirbana::reference::{ProcessReference, ResourceOptions};
use zirbana_deployment::containers::declared;
use zirbana_deployment::host::ownership::{Component, ServiceRole, labelled, project};
use zirbana_docker::expiry::Deadline;
use zirbana_docker::{Gateway, Label};
use zirbana_registry::PinnedImage;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_container_tells_without_a_record_what_it_belongs_to() -> Result<(), Box<dyn Error>> {
    let (process, instance) = ("app:shop/process:db".parse::<ProcessReference>()?, literal!(Name, "db"));
    let components = [
        Component::Process { process: process.clone(), replica: None },
        Component::Process { process, replica: NonZero::new(2) },
        Component::Container("container:db".parse()?),
        Component::Service { instance: instance.clone(), role: ServiceRole::Server },
        Component::Service { instance, role: ServiceRole::Pooler },
        Component::Ingress,
        Component::Tunnel("zone:example.com".parse()?),
    ];
    let read = components.iter().map(|component| Component::read(Some(&HashMap::from([component.label()])))).collect::<Option<Vec<_>>>();
    assert_eq!(read.as_deref(), Some(&components[..]));
    Ok(())
}

#[rstest]
#[case::renewed("search", None, None, Some(("held", 30)), Some(false), Some(30))]
#[case::shortened("search", None, None, Some(("held", 5)), Some(false), Some(5))]
#[case::another_record("search", None, None, Some(("other", 5)), Some(false), Some(18))]
#[case::malformed_deadline("search", None, Some((Label::Deadline, "soon")), None, Some(false), Some(48))]
#[case::changed_policy("search", None, None, None, Some(true), Some(48))]
#[case::another_name("other", None, None, None, Some(false), Some(48))]
#[case::renamed("other", Some("container:other"), None, None, Some(false), Some(18))]
#[case::another_project("search", None, Some((Label::Project, "shop.local")), None, Some(false), Some(48))]
#[case::stable("search", None, None, Some(("held", 5)), None, None)]
fn replacements_inherit_only_their_own_unmodified_lifetime(
    #[case] name: &str,
    #[case] alias: Option<&str>,
    #[case] label: Option<(Label, &str)>,
    #[case] record: Option<(&str, i64)>,
    #[case] renew: Option<bool>,
    #[case] expected: Option<i64>,
) -> Result<(), Box<dyn Error>> {
    let owner = project(&literal!(Name, "tools"), &literal!(Name, "local"));
    let at = |hours| Timestamp::UNIX_EPOCH + SignedDuration::from_hours(hours);
    let time = "2d".parse::<Duration>()?;
    let earlier = zirbana_docker::expiry::Lifetime::new(*time.as_ref(), false)?;
    let labels = owner.labels().into_iter().chain(earlier.labels(&owner.namespace, at(18))).chain(label.map(|(key, value)| (owner.namespace.key(key), value.to_owned()))).collect();
    let held = ContainerInspectResponse {
        id: Some("held".to_owned()),
        name: Some(format!("/{}", owner.container_name(name))),
        config: Some(ContainerConfig { labels: Some(labels), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    };
    let records = record.into_iter().map(|(id, hours)| (id.to_owned(), Deadline { at: at(hours), accepted: 0 })).collect();
    let source = Container::new("container:search".parse()?, "busybox:1.37.0".parse()?);
    let image = PinnedImage::new(source.image.as_ref(), format!("sha256:{}", "9".repeat(64)).parse()?, None);
    let container = Container {
        lifetime: renew.map_or(Lifetime::Stable, |renew| Lifetime::Expiring { time, renew }),
        options: ResourceOptions { aliases: alias.map(str::parse).transpose()?.into_iter().collect(), .. },
        keep: Lifecycle::default(),
        ..source
    };
    let replacement = declared(&owner, &container, Gateway::Native, &image, at(0), (&[held], &records), (Vec::new(), &BTreeMap::new()))?;
    let deadline = labelled(Some(&replacement.labels()?), Label::Deadline).map(str::parse::<Timestamp>).transpose()?;
    assert_eq!(deadline, expected.map(at), "{name} {record:?}");
    Ok(())
}
