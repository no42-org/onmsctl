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
//! harness's cleanup sweep [`Harness::cleanup_event_sources`] uses that
//! prefix to find and delete leftover state from prior runs.

use std::env;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow};
use onmsctl_businessservice::api::BusinessServiceApi;
use onmsctl_core::{
    ApplyOutcome, ApplyParams, AuthCreds, Context, OnmsClient, OutputFormat, Registry, Url,
    apply_documents, parse_documents,
};
use onmsctl_eventconf::EventConfApi;
use onmsctl_graph::api::{GraphApi, GraphmlApi, is_not_found};
use onmsctl_iam::api::IamApi;
use onmsctl_provisioning::api::ProvisioningApi;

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

    /// True when the server has the threshold API (Horizon 37.0.0 or later). Threshold tests
    /// skip themselves otherwise, so `make integration` still passes against
    /// older servers.
    pub async fn thresholds_supported(&self) -> bool {
        onmsctl_thresholding::api::ThresholdingApi::new(&self.client)
            .metadata()
            .await
            .is_ok()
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
