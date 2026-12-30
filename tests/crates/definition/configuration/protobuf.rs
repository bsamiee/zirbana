use core::assert_matches;
use std::collections::BTreeMap;
use std::path::PathBuf;

use prost::Message;
use prost_types::compiler::{CodeGeneratorResponse, code_generator_response::File};
use rstest::rstest;
use zirbana_configuration::protobuf::{Plugin, ProtoError, Protos};

// --- [VALUES] --------------------------------------------------------------------------

const STOCK: &str = r#"syntax = "proto3";
package stock.v1;
import "google/protobuf/timestamp.proto";
import "stock/item.proto";
service Stock { rpc Watch(Item) returns (stream Level); }
message Level { Item item = 1; google.protobuf.Timestamp at = 2; int64 count = 3; }
"#;

const ITEM: &str = "syntax = \"proto3\";\npackage stock.v1;\nmessage Item { string id = 1; }\n";

// --- [FIXTURES] ------------------------------------------------------------------------

fn folder(files: &[(&str, &str)]) -> BTreeMap<String, String> { files.iter().map(|(name, text)| ((*name).to_owned(), (*text).to_owned())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::absent_import(&[("stock.proto", STOCK)], "stock.proto", true)]
#[case::unknown_type(&[("a.proto", "syntax = \"proto3\";\nmessage A { B b = 1; }\n")], "a.proto", false)]
fn a_wrong_file_is_named(#[case] files: &[(&str, &str)], #[case] file: &str, #[case] is_absent: bool) {
    assert_matches!(Protos::compile(folder(files)), Err(ProtoError::Compile(error)) if (error.file(), error.is_file_not_found()) == (Some(file), is_absent));
}

#[test]
fn a_folder_without_a_call_has_no_client() {
    assert_matches!((Protos::compile(BTreeMap::new()), Protos::compile(folder(&[("item.proto", ITEM)]))), (Err(ProtoError::Empty), Err(ProtoError::Uncallable)));
}

#[test]
fn a_plugin_writes_below_its_own_folder_alone() -> Result<(), ProtoError> {
    let answer =
        |name: &str| CodeGeneratorResponse { file: vec![File { name: Some(name.to_owned()), content: Some("x".to_owned()), ..File::default() }], ..CodeGeneratorResponse::default() }.encode_to_vec();
    assert_eq!(Plugin::files(&answer("stock/v1/stock_pb.ts"))?, BTreeMap::from([(PathBuf::from("stock/v1/stock_pb.ts"), "x".to_owned())]));
    assert_matches!(Plugin::files(&answer("../server.ts")), Err(ProtoError::Output(path)) if path == *"../server.ts");
    let refused = CodeGeneratorResponse { error: Some("no edition".to_owned()), ..CodeGeneratorResponse::default() }.encode_to_vec();
    assert_matches!(Plugin::files(&refused), Err(ProtoError::Generator(said)) if said == "no edition");
    Ok(())
}
