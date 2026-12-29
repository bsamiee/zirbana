#!/usr/bin/env dotnet
#:package Zirbana.Definition@*
#:include Parts.cs

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

var db = Postgres();
var region = Setting("eu");
var crm = App("crm", Node("crm"), resources: new() { ["db"] = db }, processes: new() { ["web"] = new() { Port = 3000 } }, settings: new() { ["region"] = region, ["limit"] = 3 });

object[] refused =
[
    Cache().ReadUrl,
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
    Backend("studio", apps: [Parts.Host]),
    Environment("production", containers: [new Process()]),
    Override(crm, settings: new() { ["limit"] = 0.5 }),
    new Process { Command = ["node"] },
];

return refused.Length;
