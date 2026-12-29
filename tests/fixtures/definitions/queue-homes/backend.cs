#:package Zirbana.Definition@*

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

var orders = Postgres();
var invoices = Queue("invoices", database: orders);
var ledger = Postgres(
    structure: "./sql/ledger",
    extensions: ["btree_gin", Extension.Create("vector", "0.8.7")],
    settings: new() { ["jit"] = false, ["statement_timeout"] = "2s", ["work_mem"] = 4096 });
var warehouse = Postgres(structure: "./sql/warehouse");
var billing = App("billing", Node("./apps/billing"),
    resources: new() { ["ledger"] = ledger, ["warehouse"] = warehouse, ["invoices"] = Receive(invoices, database: ledger), ["imports"] = Queue(database: warehouse) },
    processes: new() { ["work"] = new() { Entry = ["work.js"], Port = 4000 } });
var region = Setting("eu");
var shop = App("shop", Node("./apps/shop", env: new() { ["MODE"] = "standard" }),
    resources: new() { ["db"] = orders, ["invoices"] = invoices, ["billing"] = billing },
    settings: new() { ["region"] = region, ["retries"] = 3, ["beta"] = false },
    env: new() { ["DATABASE_URL"] = orders.PoolUrl, ["TITLE"] = $"{region} at {billing.Processes["work"].Host}:{billing.Processes["work"].Port}" },
    processes: new() { ["web"] = new() { Port = 3000 }, ["fill"] = new() { Run = ProcessRun.Seed(orders) } });
var search = Container("search", image: "busybox:1.37.0", env: new() { ["SOURCE"] = shop.Resource(orders).Url, ["TOKEN"] = Secret("SEARCH_TOKEN"), ["REGION"] = shop.Setting(region) });
var letters = Queue("letters");
var mail = App("mail", Node("./apps/mail"), resources: new() { ["letters"] = Receive(letters) }, settings: new() { ["region"] = shop.Setting(region) });
var primary = Machine("primary", Aws.Ec2(instanceType: "c8g.large", region: "us-east-1", zone: "us-east-1a"));

var production = Environment(
    "production",
    machines: [primary],
    instances:
    [
        Instance(ResourceKind.Postgres, "accounts",
            serves: [billing, letters],
            hosted: Azure.FlexibleServer(subscription: "data-team", region: "westus2", resourceGroup: "accounts", tier: "GeneralPurpose", size: "Standard_D2s_v3")),
    ],
    place: [Place(billing, on: primary)],
    routes: [Route(shop.Processes["web"])],
    ingress: Ingress(primary),
    containers: [search],
    zone: Cloudflare.Zone("example.com"),
    apps: [billing, shop, mail]);

return Backend("studio",
    apps: [billing, shop, mail],
    environments: [production],
    local: Local(instances: [Instance(ResourceKind.Postgres, "development", serves: [billing, shop])]),
    state: Cloudflare.R2("studio-state"),
    hosted: [Aws.ObjectStorage(region: "eu-west-1")]).Write(args);
