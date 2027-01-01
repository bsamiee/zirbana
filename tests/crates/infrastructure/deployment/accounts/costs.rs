use std::collections::BTreeSet;

use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::date;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::Value;
use zirbana::names::VariableName;
use zirbana::{literal, reference::Address};
use zirbana_accounts_tests::{Answers, Bytes, Objects, Outcome, Request, connected};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Charge, Measure, Tier, UnitPrice};
use zirbana_costs::rates::{Currency, Period, Rate};
use zirbana_declarations::{Backend, google, json};
use zirbana_declarations::{app, disk, disk_snapshot, environment, machine_image, node, postgres, reserved_address, shared_filesystem};
use zirbana_deployment::accounts::{BilledAccount, BillingScope, Secrets};
use zirbana_deployment::observation::cost::Listing;

use super::{droplet, main, tools};
use crate::environments::Checkout;
use crate::suppliers::suppliers;
use crate::{closed, server, supplied};

// --- [FIXTURES] ------------------------------------------------------------------------

fn azure_host(request: &Request<Bytes>) -> Option<Value> {
    let stated = |header: &str| request.headers().get(header).and_then(|value| value.to_str().ok());
    match (stated("x-identity-header"), stated("authorization")) {
        (Some("trial"), _) if request.uri().query()?.contains("client_id=identity-a") => Some(json!({ "access_token": "token-a", "expires_on": "4102444800", "resource": "", "token_type": "Bearer" })),
        (_, Some("Bearer token-a")) => Some(json!({ "properties": { "columns": [], "rows": [], "nextLink": null } })),
        _ => None,
    }
}

fn exported(request: &Request<Bytes>) -> Option<Value> {
    let charge = json!({ "chargePeriodStart": "2026-02-01", "chargeCategory": "Usage", "billedCost": "1.10", "billingCurrency": "EUR", "subAccountId": "shop" });
    match request.uri().path() {
        "/v1/projects/shop/billingInfo" => Some(json!({ "projectId": "shop", "billingAccountName": "billingAccounts/1", "billingEnabled": true })),
        "/bigquery/v2/projects/shop/jobs" if str::from_utf8(request.body()).ok()?.contains("FROM `finance.billing.gcp_billing_export_v1_1`") =>
            Some(json!({ "jobReference": { "projectId": "shop", "jobId": "export", "location": "EU" }, "status": { "state": "RUNNING" } })),
        "/bigquery/v2/projects/shop/queries/export" => Some(json!({ "jobComplete": true, "rows": [{ "f": [{ "v": charge.to_string() }] }], "pageToken": "" })),
        _ => None,
    }
}

fn stocked() -> Backend {
    let web = server("web", droplet()).existing("7");
    let data = disk("data", &web).size("50GiB");
    let media = shared_filesystem("media", google::filestore("shop", google::Location::region("europe-west3")).size("1TiB").network("projects/shop/global/networks/default"));
    let production = environment("production").shared_filesystems(media).snapshots(disk_snapshot("before", &data)).images(machine_image("base", &web)).addresses(reserved_address("edge", &web));
    tools(production.machines(web).disks(data))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::from_the_environment(None, true)]
#[case::from_doppler(None, false)]
#[case::under_a_prefix(Some(literal!(VariableName, "CLIENT_A")), true)]
fn a_client_id_alone_signs_in_as_that_identity_of_the_host(#[case] prefix: Option<VariableName>, #[case] native: bool) -> Outcome {
    connected(Answers(azure_host), |internet, runtime| {
        let name = prefix.as_ref().map_or_else(|| "AZURE_CLIENT_ID".to_owned(), |prefix| format!("{prefix}_AZURE_CLIENT_ID"));
        let host = [
            ("IDENTITY_ENDPOINT", Some(internet.address.as_str())),
            ("IDENTITY_HEADER", Some("trial")),
            ("IDENTITY_SERVER_THUMBPRINT", None),
            ("AZURE_AUTHORITY_HOST", (prefix.is_some() || !native).then_some("other.invalid")),
        ];
        let accounts = Secrets::new([(name, SecretString::from("identity-a"))].into(), native).accounts();
        let scope = BillingScope { account: BilledAccount::Azure { subscription: "prod".to_owned() }, credential: prefix };
        let reading = accounts.statement(&scope, date(2026, 2, 1)..date(2026, 2, 2), Timestamp::constant(1_770_000_000, 0));
        assert_eq!(temp_env::with_vars(host, || runtime.block_on(reading))?.gaps, BTreeSet::new());
        Ok(())
    })
}

#[rstest]
#[case::with_the_export_of_its_project("shop", (1, vec![]))]
#[case::with_the_export_of_another_project_alone("mail", (0, vec![false]))]
fn an_account_that_holds_a_database_alone_is_asked_for_its_bill(#[case] project: &str, #[case] want: (usize, Vec<bool>)) -> Outcome {
    let shop = app("shop", node("apps/shop")).resources("db", postgres());
    let production = environment("production").machines(closed("web")).hosted(google::cloud_sql("shop", "europe-west3", "db-custom-2-8192")).instances(main());
    let billed = tools(production.billing_exports(project, "finance.billing.gcp_billing_export_v1_1")).apps(shop);
    supplied(Answers(exported), async || {
        let checkout = Checkout::declaring(&billed)?;
        let (report, _) = Box::pin(checkout.operator()?.costs(Some(date(2026, 2, 1)..date(2026, 2, 2)))).await?;
        let billing = report.billing.ok_or("no bill was asked for")?;
        let billed = billing.accounts.iter().map(|account| {
            let statement = account.evidence.read().map(|statement| (statement.charges.len(), statement.gaps.iter().map(Gap::is_unread).collect_vec()));
            (account.resources.iter().join(","), statement)
        });
        assert_eq!(billed.collect_vec(), [("instance:main".to_owned(), Some(want))], "{billing}");
        assert_eq!(billing.unread, BTreeSet::from(["machine:web".parse()?]), "nobody bills a server somebody else runs");
        Ok(())
    })
}

#[test]
fn a_cost_report_prices_each_asset_from_the_list_of_its_supplier_and_names_what_costs_by_use_beside_the_total() -> Outcome {
    Checkout::with_suppliers(&stocked(), async |checkout| {
        let (report, unread) = Box::pin(checkout.operator()?.costs(None)).await?;
        let charged = |resource: &str| {
            let quote = report.quotes.iter().find(|quote| quote.resources.iter().join(",") == resource)?;
            if let Listing::Asset(estimate) = quote.evidence.read()? { Some(estimate.items.iter().map(|price| price.charge.clone()).collect_vec()) } else { None }
        };
        let hourly = |amount: &str| -> Outcome<_> { Ok(Some(vec![Charge::Usage { cost: Rate { amount: amount.parse()?, currency: Currency::USD, per: Period::Hour }.into() }])) };
        let stored = |amount: &str| -> Outcome<_> {
            let tiers = vec![Tier { from: "0".parse()?, amount: amount.parse()?, .. }];
            Ok(Some(vec![Charge::Metered { price: UnitPrice { currency: Currency::USD, measure: Some(Measure::Gibibyte), per: Some(Period::Hour), tiers } }]))
        };
        assert_eq!(charged("disk:data"), hourly("0.0075")?, "{report}");
        assert_eq!([charged("snapshot:before"), charged("image:base")], [stored("0.00009")?, stored("0.00008")?], "{report}");
        assert_eq!(charged("address:edge"), hourly("0")?, "an address is free while a server has it: {report}");
        let total = report.total.iter().map(|cost| cost.monthly.round_dp(6).normalize().to_string()).collect_vec();
        assert_eq!(total, ["466.275"], "460.8 for a terabyte that is shared and 5.475 for the disk: {report}");
        let unrated = ["snapshot:before", "image:base", "shared-filesystem:media"].try_map(str::parse::<Address>)?;
        assert_eq!((&report.unrated, &report.unpriced, unread.is_none()), (&BTreeSet::from(unrated), &BTreeSet::new(), true), "nobody knows their size or their traffic: {report}");
        Ok(())
    })
}

#[test]
fn a_cost_report_is_partial_while_a_price_list_cannot_be_read() -> Outcome {
    let hiding = |objects: &mut Objects| ["volume-volume-snapshots/skus", "droplet-snapshots/skus"].into_iter().for_each(|list| objects.hide(list, StatusCode::NOT_FOUND));
    supplied(suppliers(hiding), async || {
        let (report, unread) = Box::pin(Checkout::declaring(&stocked())?.operator()?.costs(None)).await?;
        assert_eq!((report.unrated.contains(&"snapshot:before".parse()?), unread.is_some()), (true, true), "{report}");
        Ok(())
    })
}
