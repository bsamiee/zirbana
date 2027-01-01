use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::Value;
use zirbana::decoding::read;
use zirbana_configuration::{Language, Library};
use zirbana_declarations::{Unnamed, backend, postgres, queue, receive, stream};

use crate::programs::{Failure, Project, application, reader, run_command};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn sharing(language: Language, library: Library, file: &str, program: &str) -> Result<Project, Failure> {
    let schemas = read::<BTreeMap<String, Value>>(include_bytes!("messages/schemas.json"))?;
    let shop = schemas.into_iter().fold(application("shop", language).resources("db", postgres()), |shop, (key, schema)| match key.as_str() {
        "inbox" | "shapes" => shop.resources(key.as_str(), receive(queue(key.as_str()).message(schema))),
        "moves" => shop.resources(key, stream().message(schema)),
        "receipts" => {
            let receipts = queue(key.as_str()).message(schema);
            shop.resources("incoming", receive(&receipts)).resources(key, receipts)
        }
        _ => shop.resources(key, queue(Unnamed).message(schema)),
    });
    let project = Project::new(language, [(file, program)])?;
    project.generate(&reader(language, library, &[]), &backend("readers").apps(shop), &[]).await?;
    Ok(project)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript, "shop/main.ts", include_str!("messages/main.ts"))]
#[case::javascript(Language::JavaScript, "shop/consumer.js", include_str!("messages/consumer.js"))]
#[tokio::test]
async fn a_type_checker_holds_senders_and_receivers_to_the_type_of_their_message(#[case] language: Language, #[case] file: &str, #[case] program: &str) -> Result<(), Failure> {
    sharing(language, Library::Referenced, file, program).await?.build().map(drop)
}

#[rstest]
#[case::python(Language::Python, Library::Referenced, "shop/main.py", include_str!("messages/main.py"))]
#[case::csharp(Language::CSharp, Library::Referenced, "shop/Program.cs", include_str!("messages/Program.cs"))]
#[case::rust(Language::Rust, Library::Embedded, "shop/main.rs", include_str!("messages/main.rs"))]
#[case::rust_with_the_sdk(Language::Rust, Library::Referenced, "shop/main.rs", include_str!("messages/main.rs"))]
#[tokio::test]
async fn a_program_writes_the_message_that_the_schema_of_each_tool_describes(#[case] language: Language, #[case] library: Library, #[case] file: &str, #[case] program: &str) -> Result<(), Failure> {
    let printed = run_command(&mut sharing(language, library, file, program).await?.build()?)?;
    assert_eq!(read::<Value>(printed.as_bytes())?, read::<Value>(include_bytes!("messages/values.json"))?);
    Ok(())
}
