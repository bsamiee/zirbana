---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = "0.0.0"
---

use zirbana_declarations::{Backend, Lifecycle, Process, Ready, app, backend, environment, json, machine, postgres, queue, rust, ssh};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> Backend {
    let db = postgres().structure("./sql");
    let receipts = queue().message(json!({
        "type": "object",
        "properties": { "order": { "type": "string" }, "cents": { "type": "integer" } },
        "required": ["order", "cents"],
    }));
    let shop = app("shop", rust("./shop"))
        .resource("db", db)
        .resource("receipts", receipts)
        .process("web", Process::new().entry(["web"]).port(8080).keep(Lifecycle::new().ready(Ready::http("/"))))
        .process("worker", Process::new().entry(["worker"]));
    let server = machine("server", ssh().host("203.0.113.7"));

    backend("receipts").apps([shop]).environments([environment("production").machines([server])])
}
