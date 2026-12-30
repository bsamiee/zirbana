using Zirbana.Definition;
using static Zirbana.Definition.Builders;

internal static class Parts
{
    private static readonly Postgres Main = Postgres();

    private static readonly Postgres Archive = Postgres(structure: "./sql/warehouse");

    private static readonly Postgres Books = Postgres(
        settings: new() { ["work_mem"] = 4096, ["statement_timeout"] = "2s", ["jit"] = false },
        extensions: ["btree_gin", Extension.Version(version: "0.8.7", name: "vector")],
        structure: "./sql/ledger");

    private static readonly Setting Area = Setting("eu");

    private static readonly Queue Bills = Queue("invoices", database: Main);

    public static readonly Queue Letters = Queue("letters");

    public static readonly App Accounts = App("billing", Node("./apps/billing"),
        processes: new() { ["work"] = new() { Port = 4000, Entry = ["work.js"] } },
        resources: new() { ["imports"] = Queue(database: Archive), ["invoices"] = Receive(Bills, database: Books), ["warehouse"] = Archive, ["ledger"] = Books });

    public static readonly App Store = App("shop", Node("./apps/shop", env: new() { ["MODE"] = "standard" }),
        processes: new() { ["fill"] = new() { Run = ProcessRun.Seed(Main) }, ["web"] = new() { Port = 3000 } },
        settings: new() { ["beta"] = false, ["retries"] = 3, ["region"] = Area },
        env: new() { ["TITLE"] = $"{Area} at {Accounts.Processes["work"].Host}:{Accounts.Processes["work"].Port}", ["DATABASE_URL"] = Main.PoolUrl },
        resources: new() { ["billing"] = Accounts.Processes["work"], ["invoices"] = Bills, ["db"] = Main });

    public static readonly App Post = App("mail", Node("./apps/mail"), settings: new() { ["region"] = Store.Setting(Area) }, resources: new() { ["letters"] = Receive(Letters) });

    public static readonly Machine Host = Machine("primary", Aws.Ec2(zone: "us-east-1a", region: "us-east-1", instanceType: "c8g.large"));

    public static readonly Container Index = Container("search", env: new() { ["REGION"] = Area, ["TOKEN"] = Secret("SEARCH_TOKEN"), ["SOURCE"] = Store.Resource(Main).Url }, image: "busybox:1.37.0");

    public static Instance Shared(params App[] apps) => Instance(ResourceKind.Postgres, "development", serves: [.. apps]);
}
