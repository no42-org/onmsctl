/*
 * Copyright 2026 Ronny Trommer <ronny@no42.org>
 * SPDX-License-Identifier: Apache-2.0
 */

//! Live-Horizon lifecycle for `kind: DataCollectionSource`: create, read
//! back, re-apply unchanged, delete.
//!
//! Needs Horizon 37.0.0 or later for the data-collection API. The test skips
//! itself when the endpoint is absent, so `make integration` still passes
//! against older servers. The source attaches to the stock `default` profile
//! and creates none, so it leaves no profile behind. `#[ignore]`d like the
//! rest of the IT suite; run via `make integration`.

use onmsctl_core::kind::precedence::RANK_DATACOLLECTION;
use onmsctl_core::{OutcomeStatus, Registry};

use onmsctl_datacollection::api::DataCollectionApi;
use onmsctl_datacollection::apply::DataCollectionSourceHandler;

use onmsctl_it::{Harness, harness_or_skip, settled};

fn registry() -> Registry {
    let mut reg = Registry::new();
    reg.register(RANK_DATACOLLECTION, Box::new(DataCollectionSourceHandler));
    reg
}

fn source_doc(name: &str) -> String {
    format!(
        "apiVersion: datacollection.opennms.org/v1\nkind: DataCollectionSource\nmetadata:\n  \
         name: {name}\nspec:\n  profiles: [default]\n  groups:\n    - name: {name}-system\n      \
         ifType: ignore\n      mibObjects:\n        \
         - {{ oid: .1.3.6.1.4.1.99999.1.1.1, instance: \"0\", alias: itCpuLoad, type: gauge }}\n"
    )
}

/// Whether the stock `default` profile includes the source `name`.
async fn default_profile_lists(api: &DataCollectionApi<'_>, name: &str) -> bool {
    api.list_profiles()
        .await
        .expect("list_profiles")
        .iter()
        .find(|p| p.name == "default")
        .expect("a stock Horizon has the `default` profile")
        .source_names
        .iter()
        .any(|s| s == name)
}

#[tokio::test]
#[ignore = "live Horizon 37.0.0 or later required (run via `make integration`)"]
async fn datacollection_source_apply_reapply_delete() {
    let h = harness_or_skip!();
    if !h.datacollection_supported().await {
        eprintln!("SKIP: server has no data-collection API (needs Horizon 37.0.0 or later)");
        return;
    }
    h.cleanup_datacollection_sources()
        .await
        .expect("pre-test cleanup");

    // Sweep before re-raising a failure, so a failed assertion leaves no
    // source attached to the stock profile.
    let ran = settled(lifecycle(h.clone())).await;
    h.cleanup_datacollection_sources()
        .await
        .expect("post-test cleanup");
    if let Err(panic) = ran {
        std::panic::resume_unwind(panic);
    }
}

async fn lifecycle(h: Harness) {
    let api = DataCollectionApi::new(h.client());
    let name = h.unique_name("dc");
    let yaml = source_doc(&name);

    let out = h.apply(&registry(), &yaml).await;
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].status, OutcomeStatus::Created, "{out:?}");

    let id = api
        .source_id(&name)
        .await
        .expect("source_id")
        .expect("the applied source has an id");
    let deployed = api
        .download_source(id)
        .await
        .expect("download_source")
        .expect("the applied source downloads");
    assert_eq!(deployed.name, name);
    assert_eq!(deployed.groups.len(), 1, "{deployed:?}");
    assert_eq!(deployed.groups[0].name, format!("{name}-system"));
    assert_eq!(deployed.groups[0].mib_objs.len(), 1, "{deployed:?}");
    assert_eq!(deployed.groups[0].mib_objs[0].alias, "itCpuLoad");
    assert!(default_profile_lists(&api, &name).await);

    let out = h.apply(&registry(), &yaml).await;
    assert_eq!(out[0].status, OutcomeStatus::Unchanged, "{out:?}");

    api.delete_source(id).await.expect("delete_source");
    assert_eq!(api.source_id(&name).await.expect("source_id"), None);
    assert!(!default_profile_lists(&api, &name).await);
}
