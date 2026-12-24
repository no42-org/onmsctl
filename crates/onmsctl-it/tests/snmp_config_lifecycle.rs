/*
 * Copyright 2026 Ronny Trommer <ronny@no42.org>
 * SPDX-License-Identifier: Apache-2.0
 */

//! Live-Horizon lifecycle for `kind: SnmpConfig`, including `spec.trapd`:
//! apply a definition and a changed trap-daemon flag, read both back and
//! re-apply unchanged.
//!
//! The kind is a singleton, apply replaces the whole configuration and there
//! is no delete. [`Harness::with_snmp_config_restored`] therefore captures the
//! server's configuration first and puts it back afterwards, also when an
//! assertion fails. `#[ignore]`d like the rest of the IT suite; run via
//! `make integration`.

use std::io::Write as _;

use onmsctl_core::kind::precedence::RANK_SNMP_CONFIG;
use onmsctl_core::{OutcomeStatus, Registry};

use onmsctl_snmp::api::{SnmpConfigApi, TrapdConfigApi};
use onmsctl_snmp::apply::SnmpConfigHandler;
use onmsctl_snmp::server::SnmpConfig;

use onmsctl_it::harness_or_skip;

const RANGE_BEGIN: &str = "192.0.2.1";
const RANGE_END: &str = "192.0.2.254";

fn registry() -> Registry {
    let mut reg = Registry::new();
    reg.register(RANK_SNMP_CONFIG, Box::new(SnmpConfigHandler));
    reg
}

/// `community_file` holds the read community. Secrets cannot be inline.
fn config_doc(community_file: &str, trap_port: i32, new_suspect_on_trap: bool) -> String {
    format!(
        "apiVersion: snmp.opennms.org/v1\nkind: SnmpConfig\nmetadata:\n  name: default\nspec:\n  \
         defaults:\n    version: v2c\n    readCommunity: {{ fromFile: \"{community_file}\" }}\n  \
         definitions:\n    - ranges:\n        - {{ begin: {RANGE_BEGIN}, end: {RANGE_END} }}\n      \
         version: v2c\n      readCommunity: {{ fromFile: \"{community_file}\" }}\n  \
         trapd:\n    snmpTrapPort: {trap_port}\n    newSuspectOnTrap: {new_suspect_on_trap}\n"
    )
}

fn has_test_range(cfg: &SnmpConfig) -> bool {
    cfg.definition.iter().any(|d| {
        d.range
            .iter()
            .any(|r| r.begin == RANGE_BEGIN && r.end == RANGE_END)
    })
}

#[tokio::test]
#[ignore = "live Horizon 37.0.0 or later required (run via `make integration`)"]
async fn snmp_config_apply_reapply_and_restore() {
    let h = harness_or_skip!();
    let trapd_before = TrapdConfigApi::new(h.client())
        .get_config()
        .await
        .expect("get trapd config");

    h.with_snmp_config_restored(|h, before| async move {
        // Reuse the server's own read community, so agents stay reachable
        // while the test configuration is deployed.
        let community = before.snmp.defaults.read_community.as_deref();
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        write!(file, "{}", community.unwrap_or("public")).expect("write community");
        let flipped = !before.trapd.new_suspect_on_trap.unwrap_or(false);
        let yaml = config_doc(
            file.path().to_str().expect("utf-8 temp path"),
            before.trapd.snmp_trap_port.unwrap_or(1162),
            flipped,
        );

        let out = h.apply(&registry(), &yaml).await;
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].status, OutcomeStatus::Updated, "{out:?}");

        let deployed = SnmpConfigApi::new(h.client())
            .get_config()
            .await
            .expect("get snmp-config");
        // No config in the messages below: it includes communities.
        assert!(
            has_test_range(&deployed),
            "the applied range {RANGE_BEGIN} to {RANGE_END} is not deployed"
        );
        let deployed_trapd = TrapdConfigApi::new(h.client())
            .get_config()
            .await
            .expect("get trapd config")
            .expect("the server has a trapd config after the apply");
        assert_eq!(deployed_trapd.new_suspect_on_trap, Some(flipped));

        let out = h.apply(&registry(), &yaml).await;
        assert_eq!(out[0].status, OutcomeStatus::Unchanged, "{out:?}");
    })
    .await;

    let restored = SnmpConfigApi::new(h.client())
        .get_config()
        .await
        .expect("get snmp-config");
    assert!(
        !has_test_range(&restored),
        "the range {RANGE_BEGIN} to {RANGE_END} is still deployed after the restore"
    );
    let trapd_after = TrapdConfigApi::new(h.client())
        .get_config()
        .await
        .expect("get trapd config");
    assert!(
        trapd_after == trapd_before,
        "the trapd config differs from before the test"
    );
}
