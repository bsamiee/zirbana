#:package Zirbana.Definition@0.0.0

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

// --- [VALUES] --------------------------------------------------------------------------

var db = Postgres(structure: "./sql");

var receipts = Queue(message: new()
{
    Type = JsonType.Object,
    Properties = new() { ["order"] = new() { Type = JsonType.String }, ["cents"] = new() { Type = JsonType.Integer } },
    Required = ["order", "cents"],
});

var shop = App("shop", Dotnet("./Shop/Shop.csproj"),
    resources: new() { ["db"] = db, ["receipts"] = receipts },
    processes: new()
    {
        ["web"] = new() { Port = 8080, Keep = new() { Ready = Ready.Http("/") } },
        ["work"] = new() { Entry = ["./Shop", "work"] },
    });

var server = Machine("server", Ssh(host: "203.0.113.7"));

// --- [COMPOSITION] ---------------------------------------------------------------------

return Backend("orders", apps: [shop], environments: [Environment("production", machines: [server])]).Write(args);
