#!/usr/bin/env dotnet
#:package Zirbana.Definition@*
#:include Parts.cs

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

var db = Postgres();
var region = Setting("eu");
var token = Setting(Secret("TOKEN"));
var crm = App("crm", Node("crm"), resources: new() { ["db"] = db }, processes: new() { ["web"] = new() { Port = 3000 } }, settings: new() { ["region"] = region, ["limit"] = 3 });

Dictionary<string, PublicExpression> shared = new() { ["REGION"] = region, ["HOST"] = db.Host };

object[] accepted =
[
    Node("site", env: shared),
    Container("search", image: "busybox:1.37.0", env: shared),
    Override(crm, resources: new() { ["db"] = Granted.Database("studio/production/app:books/database:db") }),
    Node("site", env: new() { ["LEDGER"] = Granted.Database("studio/production/app:books/database:db").Host }),
    Node("site", env: new() { ["CONFIG"] = Json(new PublicTree { ["hosts"] = [db.Host, "localhost"], ["title"] = $"{region} on {db.Host}" }) }),
    Node("site", env: new() { ["API"] = $"https://{Output("route:api.example.com", Property.Host)}" }),
    Container("search", image: "busybox:1.37.0", env: new() { ["CONFIG"] = Json(new() { ["password"] = db.Password }), ["URL"] = LocalValue("none", db.Url) }),
    Node("site", env: new() { ["HOST"] = Base64($"{region}.{db.Host}") }),
    Container("search", image: "busybox:1.37.0", env: new() { ["LOGIN"] = Base64(Private($"{db.User}:{db.Password}")) }),
];

object[] refused =
[
    Cache().ReadUrl,
    Granted.Bucket("studio/production/bucket:media").PoolUrl,
    Override(crm, resources: new() { ["db"] = Granted.Machine("studio/production/machine:web") }),
    Node("site", env: new() { ["LEDGER"] = Granted.Database("studio/production/app:books/database:db").Password }),
    db.Structure,
    crm.Processes["web"].Port.Length,
    crm.Resource(region),
    Container("search", image: "busybox:1.37.0", env: new() { ["URL"] = db }),
    Container("search"),
    Container("search", image: "busybox:1.37.0", replicas: 2),
    Route(new Process { Port = 3000 }),
    Receive(db),
    Queue(database: Parts.Letters),
    Daemon("sync", command: ["sync"], after: ["daemon:net"]),
    Instance("postgres", "jobs"),
    Backend("studio", [Parts.Host]),
    Environment("production", [new Process()]),
    crm.Resource(Parts.Host),
    Override(crm, settings: new() { ["limit"] = 0.5 }),
    new Process { Command = ["node"] },
    Node("site", env: new() { ["TOKEN"] = Secret("TOKEN") }),
    Node("site", env: new() { ["TOKEN"] = Setting(Secret("TOKEN")) }),
    Node("site", env: new() { ["URL"] = db.Url }),
    Node("site", env: new() { ["URL"] = $"{db.Url}?pool=1" }),
    Node("site", env: new() { ["URL"] = LocalValue(db.Url, "none") }),
    Node("site", env: new() { ["URL"] = LocalValue("none", db.Url) }),
    Node("site", env: new() { ["PASSWORD"] = Output("app:crm/database:db", Property.Password) }),
    Node("site", env: new() { ["URL"] = Output("app:crm/database:db", Property.Url) }),
    Node("site", env: new() { ["CONFIG"] = Json(new() { ["password"] = db.Password }) }),
    Node("site", env: new() { ["CONFIG"] = Json(new PublicTree { ["password"] = db.Password }) }),
    Node("site", env: new() { ["CONFIG"] = Toml(new PublicTree { ["url"] = $"{db.Url}?pool=1" }) }),
    Node("site", env: new() { ["CONFIG"] = Json(new PublicTree { ["token"] = $"{token}" }) }),
    Setting($"{db.Password}"),
    Base64($"{db.User}:{db.Password}"),
    LocalValue($"{db.Url}?pool=1", "none"),
    Node("site", env: new() { ["LOGIN"] = Base64(Private($"{db.User}:{db.Password}")) }),
];

return accepted.Length + refused.Length;
