from zirbana import app, backend, node, postgres, queue, receive

invoices = queue("invoices")
ledger = postgres(structure="./sql/ledger")
warehouse = postgres(structure="./sql/warehouse")

studio = backend(
    "studio",
    apps=[
        app(
            "billing",
            node("./apps/billing"),
            needs={"ledger": ledger, "warehouse": warehouse, "invoices": receive(invoices, database=ledger), "imports": queue(database=warehouse)},
        ),
        app("shop", node("./apps/shop"), needs={"db": postgres(), "invoices": invoices}),
    ],
)
