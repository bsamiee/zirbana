"""The definition above this folder, written in another order under other names."""

from parts import accounts, host, index, letters, post, shared, store
from zirbana import aws, azure, backend, cloudflare, environment, ingress, instance, local, place, route

server = instance("postgres", "accounts", hosted=azure.flexible_server(size="Standard_D2s_v3", tier="GeneralPurpose", region="westus2", resource_group="accounts", subscription="data-team"), serves=[accounts, letters])
live = environment("production", route(store.processes["web"]), place(accounts, on=host), server, ingress(host), index, host, apps=[accounts, store, post], zone=cloudflare.zone("example.com"))
project = backend("studio", live, store, local(shared(accounts, store)), accounts, post, hosted=[aws.object_storage(region="eu-west-1")], state=cloudflare.r2("studio-state"))
