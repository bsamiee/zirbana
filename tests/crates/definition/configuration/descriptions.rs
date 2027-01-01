use core::{assert_matches, error::Error};
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::Document;
use zirbana::decoding::read;
use zirbana_configuration::openapi::Omission;
use zirbana_configuration::{Interface, ProjectError, SourceTree, Variables};
use zirbana_declarations::{Api, Process, app, backend, grpc, node, openapi};
use zirbana_project_tests::document;

use crate::programs::write;

// --- [VALUES] --------------------------------------------------------------------------

const REFERRING: &str = r#"{ "openapi": "3.1.0", "paths": { "/a": { "get": { "responses": { "200": { "content": { "application/json": { "schema": { "$ref": "schemas/a.yaml" } } } } } } } } }"#;
const STOCK: &str = "syntax = \"proto3\";\npackage stock.v1;\nimport \"stock/item.proto\";\nservice Stock { rpc Get(Item) returns (Item); }\n";

// --- [TYPES] ---------------------------------------------------------------------------

struct Shop {
    checkout: TempDir,
    document: Document,
}

impl Shop {
    fn new(api: Api, files: &[(&str, &str)]) -> io::Result<Self> {
        let shop = app("shop", node("shop")).processes("web", Process::new().port(3000).api(api));
        let shop = Self { checkout: TempDir::new()?, document: document(&backend("studio").apps(shop))? };
        files.iter().try_for_each(|(file, text)| shop.write(file, text))?;
        Ok(shop)
    }

    fn tree(&self) -> SourceTree<'_> { SourceTree { root: self.checkout.path(), document: &self.document, .. } }
    fn read(&self, file: &str) -> io::Result<String> { fs_err::read_to_string(self.checkout.path().join("shop").join(file)) }
    fn write(&self, file: &str, text: &str) -> io::Result<()> { write(&self.checkout.path().join("shop"), [(file, text)]) }
    async fn interface(&self) -> Option<Result<Interface, ProjectError>> { self.tree().interfaces(|_| true).await.pop().map(|(_, interface)| interface) }
    async fn digest(&self) -> Result<String, Box<dyn Error>> { Ok(self.interface().await.ok_or("no process is described")??.digest) }

    async fn printed(&self, variables: &Variables) -> Result<Option<PathBuf>, ProjectError> {
        self.tree().refresh_interfaces(|_| Some(variables.clone())).await.into_iter().find_map(|(_, printed)| printed.transpose()).transpose()
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_printed_document_is_written_once_its_content_changed_and_concerns_callers_by_its_calls() -> Result<(), Box<dyn Error>> {
    let (stated, variables) = (r#"{ "openapi": "3.1.0", "paths": {} }"#, Variables::default());
    let shop = Shop::new(openapi("./openapi.json").print(["cat", "printed"]).into(), &[("openapi.json", stated), ("printed", r#"{"paths":{},"openapi":"3.1.0"}"#)])?;
    assert_eq!((shop.printed(&variables).await?, shop.read("openapi.json")?.as_str()), (None, stated));

    let (printed, former) = (json!({ "openapi": "3.1.0", "paths": {}, "info": { "title": "Shop", "version": "2" } }), shop.digest().await?);
    shop.write("printed", &printed.to_string())?;
    assert_eq!(shop.printed(&variables).await?, Some("shop/openapi.json".into()));
    assert_eq!((read::<Value>(shop.read("openapi.json")?.as_bytes())?, shop.printed(&variables).await?), (printed, None));
    assert_eq!(shop.digest().await?, former);
    Ok(())
}

#[tokio::test]
async fn a_command_gets_the_settings_that_are_known_and_names_the_others_when_it_fails() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new(openapi("openapi.json").print(["sh", "-c", r#"printf '{"title":"%s"}' "${TITLE:?is not set}""#]).into(), &[("openapi.json", "{}")])?;
    let missing = Variables { missing: ["DB_URL".to_owned()].into(), ..Variables::default() };
    let refused = shop.printed(&missing).await;
    assert_matches!(
        refused,
        Err(refused) if refused.path == *"shop/openapi.json" && ["TITLE", "The document stays as it was", "The command ran without `DB_URL`"].iter().all(|part| refused.reason.contains(part))
    );
    assert_eq!(shop.read("openapi.json")?, "{}");

    let supplied = Variables { supplied: [("TITLE".to_owned(), "Shop".to_owned())].into(), ..missing };
    assert_eq!(shop.printed(&supplied).await?, Some("shop/openapi.json".into()));
    assert_eq!(read::<Value>(shop.read("openapi.json")?.as_bytes())?, json!({ "title": "Shop" }));
    Ok(())
}

#[rstest]
#[case::schema_beside_a_document(openapi("openapi.json").into(), &[("openapi.json", REFERRING)], "schemas/a.yaml", ["type: string\n", "# A name\ntype: string\n", "type: integer\n"])]
#[case::file_that_another_imports(
    grpc("./proto").into(), &[("proto/stock/stock.proto", STOCK), ("proto/README.md", "Stock")], "proto/stock/item.proto",
    [
        "syntax = \"proto3\";\npackage stock.v1;\nmessage Item { string id = 1; }\n",
        "syntax = \"proto3\";\npackage stock.v1;\n\n// Part of an order\nmessage Item { string id = 1; }\n",
        "syntax = \"proto3\";\npackage stock.v1;\nmessage Item { int64 id = 1; }\n",
    ]
)]
#[tokio::test]
async fn callers_are_concerned_by_the_types_in_every_file_and_by_no_comment(
    #[case] api: Api,
    #[case] files: &[(&str, &str)],
    #[case] file: &str,
    #[case] texts: [&str; 3],
) -> Result<(), Box<dyn Error>> {
    let (shop, [stated, explained, changed]) = (Shop::new(api, files)?, texts);
    shop.write(file, stated)?;
    let former = shop.digest().await?;
    shop.write(file, explained)?;
    assert_eq!(shop.digest().await?, former, "{explained}");
    shop.write(file, changed)?;
    assert_ne!(shop.digest().await?, former, "{changed}");
    Ok(())
}

#[rstest]
#[case::document_of_openapi_2(openapi("openapi.json").into(), ("openapi.json", r#"{ "swagger": "2.0", "paths": {} }"#), "openapi.json", "OpenAPI document of version 3. It states `2.0`")]
#[case::file_without_its_import(grpc("proto").into(), ("proto/stock/stock.proto", STOCK), "proto/stock/stock.proto", "stock/item.proto")]
#[case::document_that_does_not_exist(openapi("openapi.json").into(), ("README.md", ""), "openapi.json", "does not exist")]
#[case::document_that_is_no_json(openapi("openapi.json").into(), ("openapi.json", "{"), "openapi.json", "no JSON")]
#[case::document_that_is_no_yaml(openapi("openapi.yaml").into(), ("openapi.yaml", "{"), "openapi.yaml", "no YAML")]
#[case::folder_without_a_service(grpc("proto").into(), ("proto/item.proto", "syntax = \"proto3\";\nmessage Item {}\n"), "proto", "`service`")]
#[tokio::test]
async fn a_description_nobody_can_read_is_named_with_the_reason(#[case] api: Api, #[case] stated: (&str, &str), #[case] path: &str, #[case] reason: &str) -> Result<(), Box<dyn Error>> {
    let refused = Shop::new(api, &[stated])?.interface().await;
    assert_matches!(refused, Some(Err(refused)) if refused.path == PathBuf::from("shop").join(path) && refused.reason.contains(reason));
    Ok(())
}

#[tokio::test]
async fn whatever_a_client_lacks_is_named_at_its_place_with_the_call_it_takes_along() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new(openapi("openapi.yaml").into(), &[("openapi.yaml", include_str!("descriptions/omissions.yaml"))])?;
    let interface = shop.interface().await.ok_or("no process is described")??;
    let omissions = interface.omissions().iter().map(|Omission { at, operation, reason }| (at.pointer.as_str(), (operation.as_deref(), reason.as_str()))).collect::<BTreeMap<_, _>>();
    let expected = [
        ("/webhooks", None, "the process makes itself"),
        ("/components/securitySchemes/key", None, "key in the query"),
        ("/paths/~1style/get/parameters/0", Some("style"), "`deepObject`"),
        ("/paths/~1location/get/parameters/0", Some("location"), "`querystring`"),
        ("/paths/~1nested/get/parameters/0", Some("nested"), "nests"),
        ("/paths/~1absent/get/parameters/0/schema", Some("absent"), "`#/components/schemas/Bird`"),
        ("/paths/~1remote/get/parameters/0/schema", Some("remote"), "`https://example.com/cat.json` on the network"),
        ("/paths/~1unplaced/get", Some("unplaced"), "the path lacks"),
        ("/paths/~1undeclared~1{id}/get", Some("undeclared"), "among no `parameters`"),
        ("/paths/~1unanswered/get", Some("unanswered"), "succeeds"),
        ("/paths/~1once/get", Some("read"), "openapi.yaml#/paths/~1twice/get"),
        ("/paths/~1twice/get", Some("read"), "openapi.yaml#/paths/~1once/get"),
        ("/components/schemas/Loop", Some("circular"), "itself"),
        ("/components/schemas/Node/properties/own/$dynamicRef", Some("dynamic"), "Use `$ref`"),
        ("/paths/~1events/get/responses/200/content/text~1event-stream", Some("events"), "`change`"),
        ("/paths/~1chats/post", None, "`chat_stream`, as the one at openapi.yaml#/paths/~1streams/get"),
        ("/paths/~1files/get/callbacks", None, "the process makes itself"),
        ("/paths/~1files/get/responses/200/headers", None, "headers"),
        ("/paths/~1files/get/responses/200/links", None, "links"),
        ("/paths/~1files/get/responses/200/content/text~1csv", None, "`application/json`"),
    ];
    let missing = omissions.iter().map(|(pointer, (operation, _))| (*pointer, *operation)).collect::<BTreeMap<_, _>>();
    assert_eq!(missing, expected.iter().map(|(pointer, operation, _)| (*pointer, *operation)).collect());
    for (pointer, _, fact) in expected {
        assert!(omissions.get(pointer).is_some_and(|(_, reason)| reason.contains(fact)), "{pointer} is without {fact}: {omissions:?}");
    }
    Ok(())
}
