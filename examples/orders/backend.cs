#:package Zirbana.Definition@0.0.0

using System.Text.Json.Nodes;
using Zirbana.Definition;
using static Zirbana.Definition.Builders;

// --- [VALUES] --------------------------------------------------------------------------

var db = Postgres(structure: "./sql");

var receipts = Queue(message: JsonNode.Parse("""
    {
        "type": "object",
        "properties": { "order": { "type": "string" }, "cents": { "type": "integer" } },
        "required": ["order", "cents"]
    }
    """));

var shop = App("shop", Dotnet("./Shop/Shop.csproj"),
    resources: new() { ["db"] = db, ["receipts"] = receipts },
    processes: new()
    {
        ["web"] = new() { Port = 8080, Keep = new() { Ready = Ready.Http("/") } },
        ["work"] = new() { Entry = ["./Shop", "work"] },
    });

var server = Machine("server", Ssh(host: "203.0.113.7"));

// --- [COMPOSITION] ---------------------------------------------------------------------

return Backend("orders", [shop, Environment("production", [server])]).Write(args);
