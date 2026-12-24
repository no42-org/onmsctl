/*
 * Copyright 2026 Ronny Trommer <ronny@no42.org>
 * SPDX-License-Identifier: Apache-2.0
 */

//! Live-Horizon lifecycle for `kind: Maintenance`: create, list, re-apply
//! unchanged, delete. The window selects by interface only and names the
//! `example1` poller package a stock Horizon ships, so it needs no nodes.
//! `#[ignore]`d so `make test` is unaffected; run via `make integration`.

use onmsctl_core::kind::precedence::RANK_MAINTENANCE;
use onmsctl_core::{OutcomeStatus, Registry};

use onmsctl_maintenance::api::MaintenanceApi;
use onmsctl_maintenance::apply::MaintenanceHandler;

use onmsctl_it::{Harness, harness_or_skip, settled};

fn registry() -> Registry {
    let mut reg = Registry::new();
    reg.register(RANK_MAINTENANCE, Box::new(MaintenanceHandler));
    reg
}

/// A window far in the future, so it never suppresses anything while it exists.
fn window_doc(name: &str) -> String {
    format!(
        "apiVersion: maintenance.opennms.org/v1\nkind: Maintenance\nmetadata:\n  name: {name}\n\
         spec:\n  schedule:\n    type: specific\n    times:\n      \
         - begins: \"01-Jan-2030 00:00:00\"\n        ends: \"01-Jan-2030 01:00:00\"\n  \
         devices:\n    interfaces: [192.0.2.1]\n  \
         suppress:\n    polling: {{ packages: [example1] }}\n"
    )
}

#[tokio::test]
#[ignore = "live Horizon required (run via `make integration`)"]
async fn maintenance_apply_list_reapply_delete() {
    let h = harness_or_skip!();
    h.cleanup_maintenance().await.expect("pre-test cleanup");

    // Sweep before re-raising a failure, so a failed assertion leaves no
    // outage on the server.
    let ran = settled(lifecycle(h.clone())).await;
    h.cleanup_maintenance().await.expect("post-test cleanup");
    if let Err(panic) = ran {
        std::panic::resume_unwind(panic);
    }
}

async fn lifecycle(h: Harness) {
    let api = MaintenanceApi::new(h.client());
    let name = h.unique_name("maint");
    let yaml = window_doc(&name);

    let out = h.apply(&registry(), &yaml).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].status, OutcomeStatus::Created, "{out:?}");

    let listed = api.list().await.expect("list");
    let outage = listed
        .outage
        .iter()
        .find(|o| o.name == name)
        .unwrap_or_else(|| panic!("{name} missing from the outage list: {listed:?}"));
    assert!(
        outage.interface.iter().any(|i| i.address == "192.0.2.1"),
        "{outage:?}"
    );

    let out = h.apply(&registry(), &yaml).await;
    assert_eq!(out[0].status, OutcomeStatus::Unchanged, "{out:?}");

    api.delete(&name).await.expect("delete");
    assert_eq!(api.get(&name).await.expect("get after delete"), None);
}
