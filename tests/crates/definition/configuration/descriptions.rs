use core::{assert_matches, error::Error};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::{app::App, decoding::read};
use zirbana_configuration::protobuf::ProtoError;
use zirbana_configuration::{Calls, Interface, InterfaceError, ProjectError, SourceTree, Variables};

// --- [FIXTURES] ------------------------------------------------------------------------

fn app(api: &Value) -> Result<App, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(json!({ "id": "app:shop", "source": { "node": { "path": "shop" } }, "processes": { "web": { "port": 3000, "api": api } } }))
}

fn folder(files: &[(&str, &str)]) -> Result<TempDir, std::io::Error> {
    let root = TempDir::new()?;
    for (path, text) in files {
        let file = root.path().join("shop").join(path);
        fs_err::create_dir_all(file.parent().unwrap_or(&file))?;
        fs_err::write(file, text)?;
    }
    Ok(root)
}

async fn interface(root: &Path, app: &App) -> Result<Interface, Box<dyn Error>> { Ok(SourceTree { root, .. }.interfaces([app]).await.into_iter().exactly_one()?.1?) }

async fn refreshed(root: &Path, app: &App) -> Result<Option<PathBuf>, Box<dyn Error>> { Ok(printed(root, app, Variables::default()).await?) }

async fn printed(root: &Path, app: &App, variables: Variables) -> Result<Option<PathBuf>, ProjectError> {
    SourceTree { root, .. }.refresh_interfaces([app], |_| variables.clone()).await.into_iter().find_map(|(_, printed)| printed.transpose()).transpose()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_printed_document_is_written_once_its_content_changed_and_concerns_callers_by_its_calls() -> Result<(), Box<dyn Error>> {
    let root = folder(&[("openapi.json", r#"{ "openapi": "3.1.0", "paths": {} }"#), ("printed", r#"{"paths":{},"openapi":"3.1.0"}"#)])?;
    let app = app(&json!({ "openapi": { "document": "./openapi.json", "print": ["cat", "printed"] } }))?;
    let document = root.path().join("shop/openapi.json");
    let written = fs_err::read(&document)?;
    assert_eq!((refreshed(root.path(), &app).await?, fs_err::read(&document)?), (None, written));

    let printed = json!({ "openapi": "3.1.0", "paths": {}, "info": { "title": "Shop", "version": "2" } });
    fs_err::write(root.path().join("shop/printed"), printed.to_string())?;
    let former = interface(root.path(), &app).await?.digest;
    assert_eq!(refreshed(root.path(), &app).await?, Some("shop/openapi.json".into()));
    assert_eq!((read::<Value>(&fs_err::read(&document)?)?, refreshed(root.path(), &app).await?), (printed, None));
    assert_eq!(interface(root.path(), &app).await?.digest, former);
    Ok(())
}

#[tokio::test]
async fn a_command_gets_the_settings_that_are_known_and_names_the_others_when_it_fails() -> Result<(), Box<dyn Error>> {
    let root = folder(&[("openapi.json", "{}")])?;
    let app = app(&json!({ "openapi": { "document": "openapi.json", "print": ["sh", "-c", r#"printf '{"title":"%s"}' "${TITLE:?is not set}""#] } }))?;
    let document = || fs_err::read_to_string(root.path().join("shop/openapi.json"));

    assert_matches!(printed(root.path(), &app, Variables::default()).await, Err(ProjectError::Refused { project, .. }) if project == *"shop/openapi.json");
    let missing = Variables { missing: ["DB_URL".to_owned()].into(), ..Variables::default() };
    let refused = printed(root.path(), &app, missing.clone()).await;
    assert_matches!(refused, Err(ProjectError::Unprinted { document, missing, source }) if document == *"shop/openapi.json" && missing.contains("DB_URL") && matches!(&*source, ProjectError::Refused { .. }));
    assert_eq!(document()?, "{}");

    let supplied = Variables { supplied: [("TITLE".to_owned(), "Shop".to_owned())].into(), ..missing };
    assert_eq!(printed(root.path(), &app, supplied).await?, Some("shop/openapi.json".into()));
    assert_eq!(read::<Value>(document()?.as_bytes())?, json!({ "title": "Shop" }));
    Ok(())
}

#[tokio::test]
async fn a_changed_schema_beside_the_document_changes_its_digest() -> Result<(), Box<dyn Error>> {
    let document = r#"{ "openapi": "3.1.0", "paths": { "/a": { "get": { "responses": { "200": { "content": { "application/json": { "schema": { "$ref": "schemas/a.yaml" } } } } } } } } }"#;
    let root = folder(&[("openapi.json", document), ("schemas/a.yaml", "type: string\n")])?;
    let app = app(&json!({ "openapi": { "document": "openapi.json" } }))?;
    let former = interface(root.path(), &app).await?;
    fs_err::write(root.path().join("shop/schemas/a.yaml"), "# A name\ntype: string\n")?;
    assert_eq!(interface(root.path(), &app).await?, former);
    fs_err::write(root.path().join("shop/schemas/a.yaml"), "type: integer\n")?;
    assert_ne!(interface(root.path(), &app).await?.digest, former.digest);
    Ok(())
}

#[tokio::test]
async fn proto_files_are_named_from_their_folder() -> Result<(), Box<dyn Error>> {
    let service = "syntax = \"proto3\";\npackage stock.v1;\nimport \"stock/item.proto\";\nservice Stock { rpc Get(Item) returns (Item); }\n";
    let item = "syntax = \"proto3\";\npackage stock.v1;\nmessage Item { string id = 1; }\n";
    let root = folder(&[("proto/stock/stock.proto", service), ("proto/stock/item.proto", item), ("proto/README.md", "Stock")])?;
    let app = app(&json!({ "grpc": { "protos": "./proto" } }))?;
    let Interface { calls: Calls::Grpc(protos), digest } = interface(root.path(), &app).await? else { return Err("no gRPC services".into()) };
    assert_eq!(protos.services().map(|service| service.file).collect_vec(), ["stock/stock.proto"]);
    fs_err::write(root.path().join("shop/proto/stock/item.proto"), item.replace("message", "\n// Part of an order\nmessage"))?;
    assert_eq!(interface(root.path(), &app).await?.digest, digest);

    fs_err::remove_file(root.path().join("shop/proto/stock/item.proto"))?;
    let refused = SourceTree { root: root.path(), .. }.interfaces([&app]).await.into_iter().exactly_one()?.1;
    assert_matches!(refused, Err(InterfaceError::Protos { source: ProtoError::Compile(error), .. }) if error.file() == Some("stock/stock.proto"));
    Ok(())
}
