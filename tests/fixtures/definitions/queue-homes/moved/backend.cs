#!/usr/bin/env dotnet
#:package Zirbana.Definition@*
#:include Parts.cs

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

var server = Instance(ResourceKind.Postgres, "accounts",
    hosted: Azure.FlexibleServer(size: "Standard_D2s_v3", tier: "GeneralPurpose", region: "westus2", resourceGroup: "accounts", subscription: "data-team"),
    serves: [Parts.Accounts, Parts.Letters]);

var live = Environment("production",
    [Route(Parts.Store.Processes["web"]), Place(Parts.Accounts, on: Parts.Host), server, Ingress(Parts.Host), Parts.Index, Parts.Host],
    apps: [Parts.Accounts, Parts.Store, Parts.Post],
    zone: Cloudflare.Zone("example.com"));

return Backend("studio",
    [live, Parts.Store, Local([Parts.Shared(Parts.Accounts, Parts.Store)]), Parts.Accounts, Parts.Post],
    hosted: [Aws.ObjectStorage(region: "eu-west-1")],
    state: Cloudflare.R2("studio-state")).Write(args);
