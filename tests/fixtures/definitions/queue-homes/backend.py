"""Two apps whose queues are homed in different databases."""

from zirbana import app, aws, azure, backend, cloudflare, environment, machine, node, place, postgres, queue, receive, route, setting

invoices = queue("invoices")
ledger = postgres(structure="./sql/ledger", extensions=["btree_gin", {"name": "vector", "version": "0.8.7"}], settings={"jit": False, "statement_timeout": "2s", "work_mem": 4096})
warehouse = postgres(structure="./sql/warehouse")
billing = app(
    "billing",
    node("./apps/billing"),
    needs={"ledger": ledger, "warehouse": warehouse, "invoices": receive(invoices, database=ledger), "imports": queue(database=warehouse)},
    processes={"work": {"entry": ["work.js"]}},
)
label = setting("standard")
default_label = setting("standard")
shop = app(
    "shop",
    node("./apps/shop", env={"MODE": label, "DEFAULT_MODE": default_label}),
    needs={"db": postgres(), "invoices": invoices},
    settings={"chosen": label, "other": default_label},
    processes={"web": {"port": 3000}},
)
primary = machine("primary", aws.ec2(instance_type="c8g.large", region="us-east-1", zone="us-east-1a"))

studio = backend(
    "studio",
    state=cloudflare.r2("studio-state"),
    hosted=[aws.object_storage(region="eu-west-1")],
    apps=[billing, shop],
    environments=[
        environment(
            "production",
            zone=cloudflare.zone("example.com"),
            apps=[billing, shop],
            machines=[primary],
            place=[
                place(billing["processes"]["work"], on=primary),
                place(postgres, on=azure.flexible_server(subscription="data-team", region="westus2", tier="GeneralPurpose", size="Standard_D2s_v3")),
            ],
            routes=[route(shop["processes"]["web"])],
        )
    ],
)
