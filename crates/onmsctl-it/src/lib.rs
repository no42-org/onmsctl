/*
 * Copyright 2026 Ronny Trommer <ronny@no42.org>
 * SPDX-License-Identifier: Apache-2.0
 */

//! Integration-test harness for `onmsctl`.
//!
//! Connects to a live Horizon instance using credentials from
//! `ONMSCTL_TEST_URL`, `ONMSCTL_TEST_USER`, `ONMSCTL_TEST_PASSWORD`.
//! Integration tests should be `#[ignore]`d (so `make test` is unaffected)
//! and call [`harness_or_skip`] at the top of the test body. Tests are
//! run by `make integration` which passes `--include-ignored`.
//!
//! Semantics:
//!
//! - Any of the three env vars unset (or empty) → test prints a `SKIP:`
//!   line and returns. `make integration` always sets them, so this only
//!   happens when cargo runs the tests directly.
//! - Env vars set but malformed (bad URL, etc.) → test panics. Loud
//!   failure forces investigation rather than silently masking the issue.
//!
//! All resources created by tests SHALL prefix their server-visible
//! `name` with [`RESOURCE_PREFIX`] (use [`Harness::unique_name`]). The
//! harness's `cleanup_*` sweeps use that prefix to find and delete leftover
//! state from prior runs.
//!
//! The SNMP configuration is a singleton and has no name to prefix. Tests
//! that change it run inside [`Harness::with_snmp_config_restored`].

use std::env;
use std::future::Future;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow};
use onmsctl_businessservice::api::BusinessServiceApi;
use onmsctl_core::{
    ApplyOutcome, ApplyParams, AuthCreds, Context, OnmsClient, OutputFormat, Registry, Url,
    apply_documents, parse_documents,
};
use onmsctl_datacollection::api::{DataCollectionApi, is_endpoint_absent};
use onmsctl_eventconf::EventConfApi;
use onmsctl_graph::api::{GraphApi, GraphmlApi, is_not_found};
use onmsctl_iam::api::IamApi;
use onmsctl_maintenance::api::MaintenanceApi;
use onmsctl_provisioning::api::ProvisioningApi;
use onmsctl_snmp::api::{SnmpConfigApi, TrapdConfigApi};
use onmsctl_snmp::server::{SnmpConfig, TrapdConfig};

/// Prefix every integration-test-owned resource name SHALL carry. The
/// cleanup sweep matches on this prefix, so naming a resource without
/// it will leak the resource on the server.
pub const RESOURCE_PREFIX: &str = "onmsctl-it-";

pub const ENV_URL: &str = "ONMSCTL_TEST_URL";
pub const ENV_USER: &str = "ONMSCTL_TEST_USER";
pub const ENV_PASSWORD: &str = "ONMSCTL_TEST_PASSWORD";

/// Process-wide counter appended to unique names so multiple
/// `unique_name` calls in the same nanosecond stay distinct.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Outcome of [`Harness::from_env`]. `Skipped` is not an error — it
/// means the harness env is intentionally absent and the test should
/// no-op.
//
// Clippy's `large_enum_variant` lint flags the size delta between
// `Ready(Harness)` and `Skipped(String)`. This enum is constructed
// exactly once per test process, so the size overhead is nil; boxing
// would just add an indirection that the harness macro has to thread
// through.
#[allow(clippy::large_enum_variant)]
pub enum Setup {
    Ready(Harness),
    Skipped(String),
}

/// The server's SNMP configuration as captured before a test body ran.
#[derive(Clone, Debug)]
pub struct SnmpSnapshot {
    pub snmp: SnmpConfig,
    pub trapd: TrapdConfig,
}

impl SnmpSnapshot {
    /// Accept a capture only when uploading it again is known to reproduce
    /// the server's state. A test must not change what it cannot put back.
    fn new(snmp: SnmpConfig, trapd: Option<TrapdConfig>) -> Result<Self> {
        let Some(trapd) = trapd else {
            return Err(anyhow!(
                "the server returns no trapd config (older than Horizon 37.0.0, or none saved yet), \
                 and a test that creates one cannot delete it again"
            ));
        };
        let configurations: Vec<_> = std::iter::once(&snmp.defaults)
            .chain(snmp.definition.iter().map(|d| &d.config))
            .chain(snmp.profiles.profile.iter().map(|p| &p.config))
            .collect();
        if configurations.iter().any(|c| c.encrypted == Some(true)) {
            return Err(anyhow!(
                "the server stores SNMP secrets encrypted, and a read may not return what an upload needs"
            ));
        }
        // Not observed yet: whether a read returns v3 passphrases as an upload
        // needs them. The restore check cannot tell, because a read that hides
        // them hides them from the read back too.
        if configurations.iter().any(|c| {
            c.security_name.is_some()
                || c.auth_passphrase.is_some()
                || c.privacy_passphrase.is_some()
        }) {
            return Err(anyhow!(
                "the server has SNMPv3 credentials, and their passphrase round trip is unverified"
            ));
        }
        if !trapd.snmpv3_user.is_empty() {
            return Err(anyhow!(
                "the server has trap v3 users, and their passphrase round trip is unverified"
            ));
        }
        Ok(Self { snmp, trapd })
    }

    /// Write both captures to a private temp file, so the original
    /// configuration survives a restore that fails or never runs. The file
    /// is deleted when the returned handle drops.
    fn save(&self) -> Result<tempfile::NamedTempFile> {
        let mut file = tempfile::Builder::new()
            .prefix("onmsctl-it-snmp-capture-")
            .suffix(".json")
            .tempfile()
            .context("create the capture file")?;
        let json = serde_json::json!({ "snmpConfig": self.snmp, "trapdConfig": self.trapd });
        serde_json::to_writer_pretty(&mut file, &json).context("write the capture file")?;
        file.flush().context("flush the capture file")?;
        Ok(file)
    }
}

/// Run `fut` on its own task and return a panic inside it as a value, so the
/// caller can clean up first and re-raise it with
/// [`std::panic::resume_unwind`].
pub async fn settled<Fut>(fut: Fut) -> std::thread::Result<()>
where
    Fut: Future<Output = ()> + Send + 'static,
{
    match tokio::spawn(fut).await {
        Ok(()) => Ok(()),
        Err(join) => Err(join
            .try_into_panic()
            .unwrap_or_else(|cancelled| Box::new(cancelled.to_string()))),
    }
}

#[derive(Clone)]
pub struct Harness {
    client: OnmsClient,
    url: Url,
    creds: AuthCreds,
}

impl Harness {
    /// Resolve the three env vars and build an [`OnmsClient`].
    ///
    /// Returns `Ok(Skipped)` when any var is unset or empty; returns
    /// `Err` when a var is set but unusable (URL fails to parse, etc.).
    pub fn from_env() -> Result<Setup> {
        let url = match env::var(ENV_URL) {
            Ok(v) if !v.is_empty() => v,
            _ => return Ok(Setup::Skipped(format!("{ENV_URL} unset or empty"))),
        };
        let user = match env::var(ENV_USER) {
            Ok(v) if !v.is_empty() => v,
            _ => return Ok(Setup::Skipped(format!("{ENV_USER} unset or empty"))),
        };
        let password = match env::var(ENV_PASSWORD) {
            Ok(v) if !v.is_empty() => v,
            _ => return Ok(Setup::Skipped(format!("{ENV_PASSWORD} unset or empty"))),
        };

        let parsed =
            Url::parse(&url).with_context(|| format!("{ENV_URL}='{url}' is not a valid URL"))?;
        let creds = AuthCreds::basic(user, password);
        let client = OnmsClient::from_parts(parsed.clone(), creds.clone())
            .map_err(|e| anyhow!("OnmsClient::from_parts failed: {e}"))?;
        Ok(Setup::Ready(Harness {
            client,
            url: parsed,
            creds,
        }))
    }

    pub fn client(&self) -> &OnmsClient {
        &self.client
    }

    /// Build a [`Context`] suitable for `apply_documents` and other
    /// entry points that rebuild their own client from `Context`.
    /// `verbose` toggles the stderr warnings guarded by `ctx.verbose`
    /// (notably the disabled-state apply flap notice).
    pub fn context(&self, verbose: bool) -> Context {
        Context {
            name: "integration-test".into(),
            url: self.url.clone(),
            creds: self.creds.clone(),
            insecure_skip_tls_verify: false,
            output_format: OutputFormat::Table,
            verbose,
            read_only: false,
            iam: Default::default(),
        }
    }

    /// Apply a YAML stream the way `onmsctl apply -f` does and return one
    /// outcome per document, in apply order. Panics when the YAML does not
    /// parse or the plan gate refuses, because both are test bugs.
    pub async fn apply(&self, registry: &Registry, yaml: &str) -> Vec<ApplyOutcome> {
        self.apply_with(registry, yaml, &ApplyParams::default())
            .await
    }

    /// [`apply`](Self::apply) with explicit params, for dry runs.
    pub async fn apply_with(
        &self,
        registry: &Registry,
        yaml: &str,
        params: &ApplyParams,
    ) -> Vec<ApplyOutcome> {
        let docs = parse_documents("it.yaml", yaml).expect("test YAML must parse");
        apply_documents(registry, docs, params, &self.context(false))
            .await
            .expect("apply must pass the plan gate")
    }

    /// Build a resource name unique to this test process. The
    /// [`RESOURCE_PREFIX`] is mandatory — the cleanup sweep relies on
    /// it.
    pub fn unique_name(&self, slug: &str) -> String {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("{RESOURCE_PREFIX}{slug}-{pid}-{nanos}-{n}")
    }

    /// Delete every EventConf source whose name starts with
    /// [`RESOURCE_PREFIX`]. Tests SHOULD call this both before their
    /// own setup (to clear state from a crashed prior run) and after
    /// their own teardown (so a crash mid-test leaves a smaller mess).
    pub async fn cleanup_event_sources(&self) -> Result<usize> {
        let api = EventConfApi::new(&self.client);
        let names_and_ids = api
            .list_source_names_and_ids()
            .await
            .map_err(|e| anyhow!("list_source_names_and_ids: {e}"))?;
        let ids: Vec<i64> = names_and_ids
            .into_iter()
            .filter(|n| n.name.starts_with(RESOURCE_PREFIX))
            .map(|n| n.id)
            .collect();
        if ids.is_empty() {
            return Ok(0);
        }
        let n = ids.len();
        api.delete_sources(&ids)
            .await
            .map_err(|e| anyhow!("delete_sources: {e}"))?;
        Ok(n)
    }

    /// Delete every IAM user whose username starts with [`RESOURCE_PREFIX`].
    /// Mirrors [`cleanup_event_sources`](Self::cleanup_event_sources): tests
    /// SHOULD call it before setup (clear a crashed prior run) and after
    /// teardown. Real accounts (no prefix) are never touched.
    pub async fn cleanup_users(&self) -> Result<usize> {
        let api = IamApi::new(&self.client);
        let list = api
            .list_users()
            .await
            .map_err(|e| anyhow!("list_users: {e}"))?;
        let names: Vec<String> = list
            .users
            .into_iter()
            .map(|u| u.user_id)
            .filter(|n| n.starts_with(RESOURCE_PREFIX))
            .collect();
        let n = names.len();
        for name in names {
            api.delete_user(&name)
                .await
                .map_err(|e| anyhow!("delete_user({name}): {e}"))?;
        }
        Ok(n)
    }

    /// Run `body` against the SNMP singleton and put the server back.
    ///
    /// Captures the snmp-config and the trapd config, runs `body`, uploads
    /// both captures again and checks the server returns them. The restore
    /// runs even when `body` panics.
    ///
    /// Panics before `body` runs when the capture could not be put back
    /// faithfully, see [`SnmpSnapshot`]. Panics afterwards when `body`
    /// panicked or the restore did not reproduce the capture. In that case a
    /// file named in the message keeps the captured configuration.
    pub async fn with_snmp_config_restored<F, Fut>(&self, body: F)
    where
        F: FnOnce(Harness, SnmpSnapshot) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let snmp = SnmpConfigApi::new(&self.client)
            .get_config()
            .await
            .expect("capture snmp-config");
        let trapd = TrapdConfigApi::new(&self.client)
            .get_config()
            .await
            .expect("capture trapd config");
        let before = SnmpSnapshot::new(snmp, trapd)
            .unwrap_or_else(|e| panic!("refusing to change the SNMP configuration: {e}"));
        let saved = before.save().expect("save the capture");
        eprintln!(
            "SNMP configuration captured in {} until it is restored",
            saved.path().display()
        );

        let ran = settled(body(self.clone(), before.clone())).await;
        let restored = self.restore_snmp(&before).await;
        match (ran, restored) {
            (Ok(()), Ok(())) => {}
            (Err(panic), Ok(())) => std::panic::resume_unwind(panic),
            (ran, Err(e)) => {
                // Keep the only copy of the original configuration.
                let kept = match saved.keep() {
                    Ok((_, path)) => path.display().to_string(),
                    Err(e) => format!("(capture file lost: {e})"),
                };
                let also = if ran.is_err() {
                    "the test body ALSO failed; "
                } else {
                    ""
                };
                panic!("{also}SNMP configuration NOT restored, the capture is in {kept}: {e}")
            }
        }
    }

    /// Upload `before` and fail unless the server then returns it again.
    /// Both halves are always attempted, so a failure in one cannot leave
    /// the other unrestored.
    async fn restore_snmp(&self, before: &SnmpSnapshot) -> Result<()> {
        let snmp = SnmpConfigApi::new(&self.client);
        let snmp_half = async {
            snmp.upload_config(&before.snmp)
                .await
                .map_err(|e| anyhow!("upload failed: {e}"))?;
            let now = snmp
                .get_config()
                .await
                .map_err(|e| anyhow!("read back failed: {e}"))?;
            // No values in the message: they include communities.
            if now != before.snmp {
                return Err(anyhow!(
                    "the server returns something else than the capture"
                ));
            }
            Ok(())
        };
        let trapd = TrapdConfigApi::new(&self.client);
        let trapd_half = async {
            trapd
                .update_config(&before.trapd)
                .await
                .map_err(|e| anyhow!("upload failed: {e}"))?;
            let now = trapd
                .get_config()
                .await
                .map_err(|e| anyhow!("read back failed: {e}"))?;
            if now.as_ref() != Some(&before.trapd) {
                return Err(anyhow!(
                    "the server returns something else than the capture"
                ));
            }
            Ok(())
        };
        let failures: Vec<String> = [
            ("snmp-config", snmp_half.await),
            ("trapd config", trapd_half.await),
        ]
        .into_iter()
        .filter_map(|(half, r): (_, Result<()>)| r.err().map(|e| format!("{half}: {e}")))
        .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(failures.join("; ")))
        }
    }

    /// Delete every scheduled outage whose name starts with [`RESOURCE_PREFIX`].
    /// Real maintenance windows (no prefix) are never touched.
    pub async fn cleanup_maintenance(&self) -> Result<usize> {
        let api = MaintenanceApi::new(&self.client);
        let names: Vec<String> = api
            .list()
            .await
            .map_err(|e| anyhow!("maintenance list: {e}"))?
            .outage
            .into_iter()
            .map(|o| o.name)
            .filter(|n| n.starts_with(RESOURCE_PREFIX))
            .collect();
        let n = names.len();
        for name in names {
            api.delete(&name)
                .await
                .map_err(|e| anyhow!("maintenance delete({name}): {e}"))?;
        }
        Ok(n)
    }

    /// True when the server has the data-collection API (Horizon 37.0.0 or
    /// later). False only for a 404 or 405. Any other error panics, so a
    /// broken server is not reported as a skip.
    pub async fn datacollection_supported(&self) -> bool {
        match DataCollectionApi::new(&self.client)
            .source_names_and_ids()
            .await
        {
            Ok(_) => true,
            Err(e) if is_endpoint_absent(&e) => false,
            Err(e) => panic!("data-collection probe failed: {e}"),
        }
    }

    /// Delete every data-collection source whose name starts with
    /// [`RESOURCE_PREFIX`]. The stock vendor sources are never touched.
    pub async fn cleanup_datacollection_sources(&self) -> Result<usize> {
        let api = DataCollectionApi::new(&self.client);
        let ids: Vec<i64> = api
            .source_names_and_ids()
            .await
            .map_err(|e| anyhow!("source_names_and_ids: {e}"))?
            .into_iter()
            .filter(|s| s.name.starts_with(RESOURCE_PREFIX))
            .map(|s| s.id)
            .collect();
        for id in &ids {
            api.delete_source(*id)
                .await
                .map_err(|e| anyhow!("delete_source({id}): {e}"))?;
        }
        Ok(ids.len())
    }

    /// Delete every Business Service whose name starts with [`RESOURCE_PREFIX`],
    /// then reload bsmd. Mirrors the other cleanup sweeps; real services (no
    /// prefix) are never touched.
    pub async fn cleanup_business_services(&self) -> Result<usize> {
        let api = BusinessServiceApi::new(&self.client);
        let all = api
            .fetch_all()
            .await
            .map_err(|e| anyhow!("business-service fetch_all: {e}"))?;
        let ids: Vec<i64> = all
            .into_iter()
            .filter(|(_, r)| r.name.starts_with(RESOURCE_PREFIX))
            .map(|(id, _)| id)
            .collect();
        if ids.is_empty() {
            return Ok(0);
        }
        let n = ids.len();
        for id in ids {
            api.delete(id)
                .await
                .map_err(|e| anyhow!("business-service delete({id}): {e}"))?;
        }
        api.reload()
            .await
            .map_err(|e| anyhow!("business-service reload: {e}"))?;
        Ok(n)
    }

    /// True when the server has the threshold API (Horizon 37.0.0 or later).
    /// False only when the server reports the API as absent. Any other error
    /// panics, so a broken server is not reported as a skip.
    pub async fn thresholds_supported(&self) -> bool {
        use onmsctl_thresholding::api::{THRESHOLDING_UNSUPPORTED, ThresholdingApi};
        match ThresholdingApi::new(&self.client).metadata().await {
            Ok(_) => true,
            Err(onmsctl_core::Error::Config(m)) if m == THRESHOLDING_UNSUPPORTED => false,
            Err(e) => panic!("threshold probe failed: {e}"),
        }
    }

    /// Delete every threshd package and threshold group whose name starts
    /// with [`RESOURCE_PREFIX`], packages first. Real objects are never
    /// touched.
    pub async fn cleanup_thresholds(&self) -> Result<usize> {
        use onmsctl_thresholding::api::{ThreshdApi, ThresholdingApi};
        let (packages, groups) = (
            ThreshdApi::new(&self.client),
            ThresholdingApi::new(&self.client),
        );
        let mut n = 0;
        for p in packages
            .list_packages()
            .await
            .map_err(|e| anyhow!("list_packages: {e}"))?
        {
            if !p.name.starts_with(RESOURCE_PREFIX) {
                continue;
            }
            if let Some((_, etag)) = packages
                .get_package(&p.name)
                .await
                .map_err(|e| anyhow!("{e}"))?
            {
                packages
                    .delete_package(&p.name, etag.as_deref())
                    .await
                    .map_err(|e| anyhow!("delete_package({}): {e}", p.name))?;
                n += 1;
            }
        }
        for g in groups
            .list_groups()
            .await
            .map_err(|e| anyhow!("list_groups: {e}"))?
        {
            if !g.name.starts_with(RESOURCE_PREFIX) {
                continue;
            }
            if let Some((_, etag)) = groups
                .get_group(&g.name)
                .await
                .map_err(|e| anyhow!("{e}"))?
            {
                groups
                    .delete_group(&g.name, etag.as_deref())
                    .await
                    .map_err(|e| anyhow!("delete_group({}): {e}", g.name))?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Delete every GraphML upload whose v2 container id starts with
    /// [`RESOURCE_PREFIX`]. onmsctl names the container after the upload, and
    /// there is no upload list endpoint, so the v2 container list is the index.
    /// Real graphs (no prefix) are never touched.
    pub async fn cleanup_graphs(&self) -> Result<usize> {
        let ids: Vec<String> = GraphApi::new(&self.client)
            .containers()
            .await
            .map_err(|e| anyhow!("graph containers: {e}"))?
            .into_iter()
            .map(|c| c.id)
            .filter(|id| id.starts_with(RESOURCE_PREFIX))
            .collect();
        let uploads = GraphmlApi::new(&self.client);
        for id in &ids {
            match uploads.delete(id).await {
                Ok(()) => {}
                Err(e) if is_not_found(&e) => {}
                Err(e) => return Err(anyhow!("graphml delete({id}): {e}")),
            }
        }
        Ok(ids.len())
    }

    /// Delete every requisition whose name starts with [`RESOURCE_PREFIX`],
    /// purging both pending and deployed snapshots. Mirrors the other cleanup
    /// sweeps; real requisitions (no prefix) are never touched.
    pub async fn cleanup_requisitions(&self) -> Result<usize> {
        let api = ProvisioningApi::new(&self.client);
        let names: Vec<String> = api
            .list_requisition_names()
            .await
            .map_err(|e| anyhow!("list_requisition_names: {e}"))?
            .into_iter()
            .filter(|n| n.starts_with(RESOURCE_PREFIX))
            .collect();
        let n = names.len();
        for name in names {
            // Best-effort dual-snapshot purge; 404 on either side is fine.
            let _ = api.delete_pending_requisition(&name).await;
            let _ = api.delete_deployed_requisition(&name).await;
        }
        Ok(n)
    }
}

/// Resolve the harness or skip the test. Designed to sit at the top of
/// every `#[tokio::test]` body in `tests/`.
#[macro_export]
macro_rules! harness_or_skip {
    () => {
        match $crate::Harness::from_env() {
            Ok($crate::Setup::Ready(h)) => h,
            Ok($crate::Setup::Skipped(reason)) => {
                eprintln!("SKIP: {reason}");
                return;
            }
            Err(e) => panic!("integration harness setup failed: {e:#}"),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use onmsctl_snmp::server::{Definition, Snmpv3User};

    fn stock_trapd() -> TrapdConfig {
        TrapdConfig {
            snmp_trap_port: Some(1162),
            new_suspect_on_trap: Some(false),
            ..Default::default()
        }
    }

    #[test]
    fn snapshot_accepts_a_plain_configuration() {
        let snap = SnmpSnapshot::new(SnmpConfig::default(), Some(stock_trapd())).unwrap();
        assert_eq!(snap.trapd, stock_trapd());
    }

    #[test]
    fn snapshot_refuses_a_server_without_trapd_config() {
        let err = SnmpSnapshot::new(SnmpConfig::default(), None).unwrap_err();
        assert!(err.to_string().contains("no trapd config"), "{err}");
    }

    #[test]
    fn snapshot_refuses_encrypted_secrets() {
        let mut snmp = SnmpConfig::default();
        snmp.definition.push(Definition::default());
        snmp.definition[0].config.encrypted = Some(true);
        let err = SnmpSnapshot::new(snmp, Some(stock_trapd())).unwrap_err();
        assert!(err.to_string().contains("encrypted"), "{err}");
    }

    #[test]
    fn snapshot_refuses_v3_credentials() {
        let mut snmp = SnmpConfig::default();
        snmp.definition.push(Definition::default());
        snmp.definition[0].config.security_name = Some("monitor".into());
        let err = SnmpSnapshot::new(snmp, Some(stock_trapd())).unwrap_err();
        assert!(err.to_string().contains("SNMPv3 credentials"), "{err}");
    }

    #[test]
    fn snapshot_refuses_trap_v3_users() {
        let mut trapd = stock_trapd();
        trapd.snmpv3_user.push(Snmpv3User::default());
        let err = SnmpSnapshot::new(SnmpConfig::default(), Some(trapd)).unwrap_err();
        assert!(err.to_string().contains("v3 users"), "{err}");
    }

    #[test]
    fn saved_snapshot_holds_both_captures() {
        let mut snmp = SnmpConfig::default();
        snmp.defaults.read_community = Some("s3cret".into());
        let snap = SnmpSnapshot::new(snmp, Some(stock_trapd())).unwrap();

        let file = snap.save().unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file.path()).unwrap()).unwrap();

        assert_eq!(saved["snmpConfig"]["readCommunity"], "s3cret");
        assert_eq!(saved["trapdConfig"]["snmpTrapPort"], 1162);
    }

    #[tokio::test]
    async fn settled_returns_a_panic_as_a_value() {
        assert!(settled(async {}).await.is_ok());
        let panic = settled(async { panic!("boom") }).await.unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"boom"));
    }
}
