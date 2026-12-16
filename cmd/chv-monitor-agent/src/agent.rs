//! The agent run loop: enroll, collect, deliver, rotate.
//!
//! Invariants (ADR-026 / ingestion contract v1):
//! - Identity is the TLS credential; the claim is consumed exactly
//!   once and removed from disk on success.
//! - Sequence numbers are allocated durably before use and never
//!   reused within a boot.
//! - Undeliverable batches live in a bounded, age-pruned disk spool
//!   and are replayed oldest-first; the agent never fabricates or
//!   zeroes data, and never blocks shutdown on the network.
//! - Rotation happens when the manager says `renewal_due` or expiry
//!   is imminent; the old credential keeps working through the
//!   manager's grace window while rotation is retried.

use crate::checks::{CheckOutcome, LocalChecks, ServiceChecks};
use crate::client::{ClientError, ManagerClient};
use crate::config::AgentConfig;
use crate::credential::StoredCredential;
use crate::plugins::PluginEngine;
use crate::spool::{DrainResult, DrainSummary, Spool, SpoolEntry};
use crate::state::AgentState;
use crate::wire::{
    CheckJson, EnvelopeJson, OsJson, SampleJson, QUALITY_VALID, SCHEMA_VERSION, SOURCE_GUEST_AGENT,
    TARGET_KIND_VM,
};
use chv_monitor_collectors::{CollectedSample, GuestCollectors, SampleValue};
use std::collections::{BTreeMap, HashMap};

/// Rotate when the credential expires within this horizon, even if
/// the manager has not flagged renewal yet (covers agents that were
/// offline across the renewal window).
const PROACTIVE_ROTATION_WINDOW_MS: i64 = 48 * 3600 * 1000;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("configuration: {0}")]
    Config(#[from] crate::config::ConfigError),
    #[error("state: {0}")]
    State(#[from] crate::state::StateError),
    #[error("spool: {0}")]
    Spool(#[from] crate::spool::SpoolError),
    #[error("credential: {0}")]
    Credential(#[from] crate::credential::CredentialError),
    #[error("manager CA: {0}")]
    ManagerCa(String),
    #[error("transport: {0}")]
    Transport(String),
}

#[derive(Debug, PartialEq)]
pub enum TickOutcome {
    /// No credential and no claim to redeem: nothing to do.
    Idle,
    /// Enrolled through a claim during this tick.
    Enrolled,
    /// At least the current batch reached the manager.
    Delivered { samples: usize },
    /// Nothing delivered; data is durably spooled for replay.
    Spooled,
    /// The manager refused the credential; operator action (revoke +
    /// fresh claim) is required.
    Unauthorized,
}

pub struct Agent {
    config: AgentConfig,
    collectors: GuestCollectors,
    /// Per-family collection cadence (component spec profiles):
    /// baseline resources + network ride every tick (15 s default);
    /// filesystems, checks (60 s) and processes (30 s) are time-gated
    /// so one interval setting cannot starve or flood a family.
    cadence: FamilyCadence,
    /// The check engines (G4): systemd services, declarative local
    /// http/tcp, and the opt-in plugin sandbox (constructed only when
    /// `[plugins] enabled` — disabled means no engine, no directory
    /// scan, nothing executed).
    service_checks: ServiceChecks,
    local_checks: LocalChecks,
    plugin_engine: Option<PluginEngine>,
    /// Per-plugin last-run stamps for interval due-ness (caller-owned
    /// by the engine's contract; agent restart simply re-runs).
    plugin_last_run: HashMap<String, i64>,
    state: AgentState,
    spool: Spool,
    credential: Option<StoredCredential>,
    client: Option<ManagerClient>,
    /// The credential `client` was actually built with. After a
    /// rotation rebuild failure the old client remains usable through
    /// the manager's grace window, so envelope identity must come from
    /// this matching credential rather than the newly persisted one.
    client_credential: Option<StoredCredential>,
    enroll_client: ManagerClient,
    manager_ca_pem: String,
    /// G5: the vsock loopback forwarder, alive exactly as long as the
    /// agent (`[transport] type = "vsock"`). `None` = plain TCP to the
    /// management network.
    transport: Option<crate::transport::VsockTransport>,
    /// Set when the manager answered 401 — suppresses ingestion until
    /// a fresh claim re-enrolls (or the manager clears the conflict).
    unauthorized: bool,
    /// Unit-test fault injection: fail the next client construction once.
    #[cfg(test)]
    fail_next_client_build: bool,
}

/// Time-gated family scheduling. `due` is true on the first tick and
/// again after the family's interval has elapsed — a pure decision
/// over the last-collection timestamp, unit-tested without a clock.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FamilyCadence {
    last_filesystems_ms: Option<i64>,
    last_processes_ms: Option<i64>,
    last_checks_ms: Option<i64>,
}

/// Component spec profile intervals.
const FILESYSTEMS_INTERVAL_MS: i64 = 60_000;
const PROCESSES_INTERVAL_MS: i64 = 30_000;
/// The checks family (systemd services, local http/tcp, plugins)
/// rides the same 60 s profile as the service discovery it serves.
const CHECKS_INTERVAL_MS: i64 = 60_000;

impl FamilyCadence {
    fn filesystems_due(&self, now_ms: i64) -> bool {
        self.last_filesystems_ms
            .is_none_or(|last| now_ms - last >= FILESYSTEMS_INTERVAL_MS)
    }
    fn processes_due(&self, now_ms: i64) -> bool {
        self.last_processes_ms
            .is_none_or(|last| now_ms - last >= PROCESSES_INTERVAL_MS)
    }
    fn checks_due(&self, now_ms: i64) -> bool {
        self.last_checks_ms
            .is_none_or(|last| now_ms - last >= CHECKS_INTERVAL_MS)
    }
}

impl Agent {
    pub fn start(config: AgentConfig) -> Result<Self, AgentError> {
        let manager_ca_pem = std::fs::read_to_string(&config.manager_ca_path).map_err(|e| {
            AgentError::ManagerCa(format!(
                "failed to read {}: {e}",
                config.manager_ca_path.display()
            ))
        })?;
        let state = AgentState::load(&config.state_dir)?;
        state.prune_sequences(8).ok();
        let spool = Spool::open(
            &config.spool_dir,
            config.max_spool_batches,
            config.spool_max_age_seconds,
        )?;
        let credential = StoredCredential::load(&config.credential_path)?;
        // G5: start the vsock forwarder FIRST when configured — every
        // client built below redirects its dial onto it. Fail loudly:
        // the operator asked for vsock, and silently falling back to
        // the management network would be a wrong-network behavior.
        // (The forwarder's own dial failures are per-connection and
        // degrade to the client's normal retry/backoff.)
        let transport = match config.transport.kind {
            crate::config::TransportKind::Tcp => None,
            crate::config::TransportKind::Vsock => Some(
                crate::transport::VsockTransport::spawn(&config.server_url).map_err(|e| {
                    AgentError::Transport(format!(
                        "vsock transport failed to start: {e}. The forwarder listens on \
                         127.0.0.1:<server_url's port>: server_url must carry an explicit \
                         unprivileged port (a portless https URL means 443, which this \
                         non-root service cannot bind), and nothing else in the guest may \
                         already hold that port"
                    ))
                })?,
            ),
        };
        let client = match &credential {
            Some(cred) => Some(
                ManagerClient::new(
                    &config.server_url,
                    &manager_ca_pem,
                    Some(cred),
                    transport.as_ref(),
                )
                .map_err(|e| AgentError::ManagerCa(e.to_string()))?,
            ),
            None => None,
        };
        // `client` is `Some` exactly when a persisted credential exists
        // (construction above is fatal on failure), so the pair starts
        // consistent.
        let client_credential = if client.is_some() {
            credential.clone()
        } else {
            None
        };
        let enroll_client = ManagerClient::new(
            &config.server_url,
            &manager_ca_pem,
            None,
            transport.as_ref(),
        )
        .map_err(|e| AgentError::ManagerCa(e.to_string()))?;
        // Collector opt-ins come from config (validated at load).
        let mut collectors = GuestCollectors::new();
        if config.collectors.filesystems {
            collectors = collectors.enable_filesystems();
        }
        if config.collectors.network {
            collectors = collectors.enable_network();
        }
        if config.collectors.processes {
            collectors = collectors.enable_processes(config.collectors.process_selectors.clone());
        }
        // The plugin engine exists only when explicitly enabled: a
        // disabled config never touches the allowlist directory.
        let plugin_engine = config
            .plugins
            .enabled
            .then(|| PluginEngine::new(config.plugins.directory.clone()));
        Ok(Self {
            config,
            collectors,
            cadence: FamilyCadence::default(),
            service_checks: ServiceChecks::new(),
            local_checks: LocalChecks::new(),
            plugin_engine,
            plugin_last_run: HashMap::new(),
            state,
            spool,
            credential,
            client,
            client_credential,
            enroll_client,
            manager_ca_pem,
            transport,
            unauthorized: false,
            #[cfg(test)]
            fail_next_client_build: false,
        })
    }

    pub fn spool_len(&self) -> usize {
        self.spool.len()
    }

    pub fn is_enrolled(&self) -> bool {
        self.credential.is_some()
    }

    /// True when the current client was built for exactly `credential`.
    fn client_matches_credential(&self, credential: &StoredCredential) -> bool {
        self.client.is_some()
            && self.client_credential.as_ref().is_some_and(|active| {
                active.agent_id == credential.agent_id
                    && active.credential_epoch == credential.credential_epoch
                    && active.certificate_pem == credential.certificate_pem
            })
    }

    /// Build and install a client for `credential`, mutating the client
    /// slot only after construction succeeds. On failure the previous
    /// client (if any) remains available for the rotation grace window.
    fn try_install_client(&mut self, credential: StoredCredential) -> Result<(), ClientError> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_client_build) {
            return Err(ClientError::InvalidServerUrl(
                "injected test client-build failure".to_string(),
            ));
        }
        let client = ManagerClient::new(
            &self.config.server_url,
            &self.manager_ca_pem,
            Some(&credential),
            self.transport.as_ref(),
        )?;
        self.client = Some(client);
        self.client_credential = Some(credential);
        Ok(())
    }

    /// Reconcile the client with the persisted credential. This is the
    /// retry path for the window where enrollment/rotation has durably
    /// stored a credential but the immediately-following client build
    /// failed. Without it a credential-present/client-absent agent would
    /// skip enrollment forever and spool indefinitely.
    fn ensure_manager_client(&mut self) -> bool {
        let Some(credential) = self.credential.clone() else {
            return false;
        };
        if self.client_matches_credential(&credential) {
            return true;
        }
        match self.try_install_client(credential) {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    %error,
                    "failed to rebuild manager client for the persisted credential; will retry"
                );
                false
            }
        }
    }

    /// The credential matching the client that will actually send the
    /// batch. If no client exists, the desired credential is used so the
    /// batch is already consistent when a client is rebuilt and drains it.
    fn active_credential(&self) -> Option<StoredCredential> {
        if self.client.is_some() {
            if let Some(credential) = &self.client_credential {
                return Some(credential.clone());
            }
        }
        self.credential.clone()
    }

    /// Install a freshly enrolled identity. Any previous client belongs
    /// to the old/revoked identity and must not survive a failed build.
    fn adopt_enrolled_credential(&mut self, credential: StoredCredential) {
        self.credential = Some(credential.clone());
        if let Err(error) = self.try_install_client(credential) {
            self.client = None;
            self.client_credential = None;
            tracing::error!(
                %error,
                "enrolled but failed to rebuild manager client; will retry"
            );
        }
    }

    /// Install a rotated identity. If construction fails, retain the old
    /// client (and its matching credential) for the manager's grace
    /// window while the next tick retries the persisted credential.
    fn adopt_rotated_credential(&mut self, credential: StoredCredential) {
        self.credential = Some(credential.clone());
        if let Err(error) = self.try_install_client(credential) {
            tracing::error!(
                %error,
                "rotated but failed to rebuild manager client; \
                 retaining the previous client and retrying"
            );
        }
    }

    /// One collection/delivery cycle. Never panics, never blocks
    /// indefinitely; all failures degrade to spooling or idling.
    pub async fn tick(&mut self) -> TickOutcome {
        // A previous tick may have persisted a credential but failed to
        // build its client. Retry that reconstruction before deciding
        // whether enrollment is needed; otherwise the credential would
        // suppress enrollment forever while every batch stayed spooled.
        self.ensure_manager_client();
        let enrolled_this_tick = self.ensure_enrolled().await;
        if enrolled_this_tick {
            // Enrollment is a complete, auditable step on its own; the
            // first collection follows on the next tick.
            return TickOutcome::Enrolled;
        }
        if self.credential.is_none() {
            return TickOutcome::Idle;
        }
        if self.unauthorized {
            return TickOutcome::Unauthorized;
        }
        let Some(credential) = self.active_credential() else {
            return TickOutcome::Idle;
        };

        let now_ms = system_now_unix_ms();
        let envelope = match self.build_envelope(&credential, now_ms).await {
            Ok(envelope) => envelope,
            Err(error) => {
                tracing::error!(%error, "failed to allocate a telemetry sequence");
                return TickOutcome::Idle;
            }
        };
        let samples = envelope.samples.len();
        if let Err(e) = self.spool.push(SpoolEntry {
            agent_id: envelope.agent_id.clone(),
            boot_id: envelope.boot_id.clone(),
            sequence: envelope.sequence,
            envelope,
        }) {
            tracing::warn!(error = %e, "failed to spool batch; data loss this tick");
            return TickOutcome::Spooled;
        }

        let Some(client) = self.client.clone() else {
            tracing::error!("credential present without a manager client; batch remains spooled");
            return TickOutcome::Spooled;
        };
        let drain_summary: DrainSummary = match self
            .spool
            .drain(|entry| {
                let client = client.clone();
                async move {
                    match client.ingest(&entry.envelope).await {
                        Ok(resp) => {
                            tracing::debug!(
                                status = %resp.status,
                                sequence = entry.sequence,
                                "ingest acknowledged"
                            );
                            DrainResult::Delivered {
                                renewal_due: resp.is_renewal_due(),
                            }
                        }
                        Err(e) => classify(&e, &entry),
                    }
                }
            })
            .await
        {
            Ok(summary) => summary,
            Err(e) => {
                tracing::warn!(error = %e, "spool drain failed");
                return TickOutcome::Spooled;
            }
        };

        if drain_summary.unauthorized {
            self.unauthorized = true;
        }

        let outcome = if self.unauthorized {
            TickOutcome::Unauthorized
        } else if drain_summary.delivered_any {
            TickOutcome::Delivered { samples }
        } else {
            TickOutcome::Spooled
        };

        // Rotation: when the manager asked for it, or expiry is close
        // enough that the next outage could strand the credential.
        let expires_within_window =
            credential.expires_at_ms - now_ms <= PROACTIVE_ROTATION_WINDOW_MS;
        if drain_summary.renewal_due || expires_within_window {
            self.rotate_now().await;
        }

        outcome
    }

    /// Redeem a claim when one is available and no usable credential
    /// exists. Returns true when enrollment happened this call.
    async fn ensure_enrolled(&mut self) -> bool {
        let needs_enroll =
            self.credential.is_none() || (self.unauthorized && self.claim_available());
        if !needs_enroll {
            return false;
        }
        let Some(claim) = self.read_claim() else {
            return false;
        };
        let (csr_pem, key_pem) = match generate_csr() {
            Ok(material) => material,
            Err(error) => {
                tracing::error!(%error, "failed to generate enrollment key material");
                return false;
            }
        };
        let install_id = self.state.install_id().to_string();
        match self
            .enroll_client
            .enroll(&claim, &install_id, &csr_pem)
            .await
        {
            Ok(resp) => {
                let credential = StoredCredential::from_enroll(&resp, key_pem);
                if let Err(e) = credential.store(&self.config.credential_path) {
                    tracing::error!(error = %e, "enrolled but failed to persist credential");
                    return false;
                }
                // The claim is consumed server-side; remove the local
                // copy so a restart cannot replay it.
                let _ = std::fs::remove_file(&self.config.claim_path);
                // Anything spooled under a revoked prior identity can
                // never be attributed; drop it rather than let it
                // starve the replay queue.
                if let Err(e) = self.spool.purge_other_agents(&resp.agent_id) {
                    tracing::warn!(error = %e, "failed to purge stale spool entries");
                }
                // The old client (if any) belonged to the revoked identity, so
                // the enrolled path clears it on a rebuild failure. The
                // credential is already durable; the next tick's
                // ensure_manager_client retries reconstruction.
                self.adopt_enrolled_credential(credential);
                self.unauthorized = false;
                tracing::info!(
                    agent_id = %resp.agent_id,
                    vm_id = %resp.vm_id,
                    "enrolled with the manager over mutual TLS"
                );
                true
            }
            Err(e) => {
                tracing::warn!(
                    error = %error_chain(&e),
                    "enrollment attempt failed; will retry"
                );
                false
            }
        }
    }

    async fn rotate_now(&mut self) {
        // Rotate the credential that matches the active client, not a
        // newer persisted credential whose client build is still failing.
        let Some(credential) = self.client_credential.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let (csr_pem, key_pem) = match generate_csr() {
            Ok(material) => material,
            Err(error) => {
                tracing::error!(%error, "failed to generate rotation key material");
                return;
            }
        };
        match client.rotate(&csr_pem).await {
            Ok(resp) => {
                let mut cred = credential;
                cred.apply_rotation(
                    resp.certificate_pem,
                    resp.credential_epoch,
                    resp.expires_at_ms,
                );
                // The new private key replaces the old one atomically
                // in the stored credential.
                cred.private_key_pem = key_pem;
                if let Err(e) = cred.store(&self.config.credential_path) {
                    tracing::error!(error = %e, "rotated but failed to persist credential");
                    return;
                }
                // Keep the old client AND its matching credential on failure so
                // the grace window remains usable; the next tick retries
                // the persisted credential before collecting.
                self.adopt_rotated_credential(cred);
                tracing::info!(epoch = resp.credential_epoch, "credential rotated");
            }
            Err(e) => {
                // The manager's grace window keeps the old credential
                // usable; retry next tick.
                tracing::warn!(error = %e, "credential rotation failed; retrying next tick");
            }
        }
    }

    fn claim_available(&self) -> bool {
        self.config.claim_path.exists()
    }

    fn read_claim(&self) -> Option<String> {
        let claim = std::fs::read_to_string(&self.config.claim_path).ok()?;
        let claim = claim.trim();
        if claim.is_empty() {
            None
        } else {
            Some(claim.to_string())
        }
    }

    async fn build_envelope(
        &mut self,
        credential: &StoredCredential,
        now_ms: i64,
    ) -> Result<EnvelopeJson, crate::state::StateError> {
        // Baseline (resources profile) rides every tick; the G4
        // families follow their profile cadence. Everything collected
        // in one cycle forms one batch, bounded by the family budgets
        // (worst case stays under the contract's 512 samples).
        //
        // Cadence and plugin due-ness are staged locally: sequence
        // allocation below is fallible, and a failure discards this
        // envelope. Committing the schedule before allocation would
        // skip the affected due windows on the retry.
        let mut next_cadence = self.cadence;
        let mut next_plugin_last_run = self.plugin_last_run.clone();
        let mut collected = self.collectors.collect();
        if next_cadence.filesystems_due(now_ms) {
            collected.extend(self.collectors.collect_filesystems());
            next_cadence.last_filesystems_ms = Some(now_ms);
        }
        // The network profile is 15 s — the default tick — so it
        // rides every tick rather than its own gate.
        collected.extend(self.collectors.collect_network());
        if next_cadence.processes_due(now_ms) {
            collected.extend(self.collectors.collect_processes(now_ms.unsigned_abs()));
            next_cadence.last_processes_ms = Some(now_ms);
        }
        // The checks family (60 s profile): systemd services,
        // declarative local http/tcp and due plugins. The outcomes
        // become the envelope's checks array AND the check.status /
        // check.duration_seconds samples (dimensioned by check_id);
        // service outcomes additionally justify their
        // vm.guest.service.up samples. The agent is the authoritative
        // timekeeper — durations are engine-measured, never trusted
        // from check output. Worst case stays inside the ingest
        // contract's 512-sample batch ceiling (see the budget note on
        // the collectors' bound constants).
        let mut checks_json: Vec<CheckJson> = Vec::new();
        if next_cadence.checks_due(now_ms) {
            next_cadence.last_checks_ms = Some(now_ms);
            let mut outcomes: Vec<CheckOutcome> = Vec::new();
            if self.config.collectors.services {
                let services = self
                    .service_checks
                    .run(
                        &self.config.services.configured,
                        self.config.services.discover,
                        now_ms,
                    )
                    .await;
                collected.extend(services.service_up_samples);
                outcomes.extend(services.outcomes);
            }
            if !self.config.checks.http.is_empty() || !self.config.checks.tcp.is_empty() {
                outcomes.extend(self.local_checks.run(&self.config.checks, now_ms).await);
            }
            if let Some(engine) = &self.plugin_engine {
                outcomes.extend(engine.run_due(now_ms, &mut next_plugin_last_run).await);
            }
            let (records, samples) = outcomes_to_wire(outcomes);
            checks_json = records;
            collected.extend(samples);
        }
        let os = self.collectors.os_identity();
        let boot_id = {
            let b = self.collectors.boot_id();
            if b.is_empty() {
                // No procfs boot id (non-Linux dev run): the install id
                // keeps the dedup key sound (sequences are persisted
                // and never reused).
                self.state.install_id().to_string()
            } else {
                b
            }
        };
        let sequence = commit_collection_schedule(
            &self.state,
            &boot_id,
            next_cadence,
            next_plugin_last_run,
            &mut self.cadence,
            &mut self.plugin_last_run,
        )?;
        let identity_epoch = credential.identity_epoch();
        let samples = build_samples(
            &collected,
            &credential.vm_id,
            &boot_id,
            &identity_epoch,
            now_ms,
        );
        Ok(EnvelopeJson {
            schema_version: SCHEMA_VERSION,
            agent_id: credential.agent_id.clone(),
            install_id: self.state.install_id().to_string(),
            boot_id,
            sequence,
            sent_at_ms: now_ms,
            os: Some(OsJson {
                name: os.name,
                version: os.version,
                kernel_release: os.kernel_release,
            }),
            samples,
            // The 60 s checks family's records (empty when no checks
            // are configured or the family is between cadence ticks).
            checks: checks_json,
        })
    }
}

/// Allocate the durable sequence first, then publish the collection
/// schedule that produced its envelope. If allocation fails, neither
/// cadence nor plugin last-run state advances, so the next tick sees the
/// same due windows instead of silently skipping them.
fn commit_collection_schedule(
    state: &AgentState,
    boot_id: &str,
    next_cadence: FamilyCadence,
    next_plugin_last_run: HashMap<String, i64>,
    cadence: &mut FamilyCadence,
    plugin_last_run: &mut HashMap<String, i64>,
) -> Result<u64, crate::state::StateError> {
    let sequence = state.next_sequence(boot_id)?;
    *cadence = next_cadence;
    *plugin_last_run = next_plugin_last_run;
    Ok(sequence)
}

/// Map check-engine outcomes to their envelope forms: the records
/// for the `checks` array plus the `check.status` (typed integer
/// state, never a float) and `check.duration_seconds` samples, each
/// dimensioned by `check_id`. Pure — unit-tested without engines.
/// The agent is the authoritative timekeeper: durations here are the
/// engine-measured values, never a check's own claim.
fn outcomes_to_wire(outcomes: Vec<CheckOutcome>) -> (Vec<CheckJson>, Vec<CollectedSample>) {
    let mut records = Vec::with_capacity(outcomes.len());
    let mut samples = Vec::with_capacity(outcomes.len() * 2);
    let mut seen = std::collections::HashSet::with_capacity(outcomes.len());
    for outcome in outcomes {
        // The manager whole-batch-rejects a duplicate check_id —
        // one misconfigured allowlist (two plugins claiming the
        // same id, or a rejected manifest's sanitized stem
        // colliding with a declared id) must not discard the
        // entire envelope's telemetry. The first outcome wins
        // (the merge order is deterministic: services, local
        // checks, plugins); the duplicate degrades to a warn,
        // never a poison.
        if !seen.insert(outcome.check.check_id.clone()) {
            tracing::warn!(
                check_id = %outcome.check.check_id,
                "duplicate check id across engines; keeping the first outcome"
            );
            continue;
        }
        samples.push(CollectedSample {
            metric_id: "check.status",
            value: SampleValue::Integer(outcome.status().code()),
            dimension: Some(("check_id", outcome.check.check_id.clone())),
        });
        samples.push(CollectedSample {
            metric_id: "check.duration_seconds",
            value: SampleValue::Float(outcome.duration_ms as f64 / 1000.0),
            dimension: Some(("check_id", outcome.check.check_id.clone())),
        });
        records.push(outcome.check);
    }
    (records, samples)
}

/// Map a transport result to the spool's drain decision. Pure
/// classification, extracted for clarity.
fn classify(e: &ClientError, entry: &SpoolEntry) -> DrainResult {
    match e {
        // InvalidServerUrl can only surface at client construction,
        // never from a request — classified as retry for
        // exhaustiveness, not because it is expected here.
        ClientError::Transport(_) | ClientError::Decode(_) | ClientError::InvalidServerUrl(_) => {
            DrainResult::Retry
        }
        ClientError::Api { status, code, .. } => match (*status, code.as_str()) {
            (409, "replay_conflict") | (409, "resync_required") => {
                // The manager can never accept this batch; dropping it
                // is the only forward path (the durable high-water
                // mark already holds the sequence).
                tracing::warn!(
                    sequence = entry.sequence,
                    code,
                    "manager rejected a spooled batch permanently; discarding"
                );
                DrainResult::Discard
            }
            (401, _) => {
                tracing::error!(
                    "manager refused the credential (revoked or identity conflict); \
                     waiting for operator re-enrollment (revoke + fresh claim)"
                );
                DrainResult::Unauthorized
            }
            (400, "invalid_batch") => {
                // A permanently malformed batch (e.g. spooled under a
                // previous agent identity before re-enrollment):
                // retrying can never succeed, and keeping it at the
                // spool head would starve every later batch.
                tracing::warn!(
                    sequence = entry.sequence,
                    "manager rejected a spooled batch as invalid; discarding"
                );
                DrainResult::Discard
            }
            (429, _) => DrainResult::Retry,
            // 5xx and anything unexpected: retry later.
            _ => DrainResult::Retry,
        },
    }
}

/// Map collected values to contract samples, resolving kind/unit from
/// the shared registry (the agent never hard-codes them).
fn build_samples(
    collected: &[CollectedSample],
    vm_id: &str,
    boot_id: &str,
    identity_epoch: &str,
    now_ms: i64,
) -> Vec<SampleJson> {
    collected
        .iter()
        .filter_map(|s| {
            let def = chv_monitoring_core::registry::lookup(s.metric_id)?;
            let value = match s.value {
                SampleValue::Float(v) => {
                    if !v.is_finite() {
                        return None;
                    }
                    serde_json::json!(v)
                }
                SampleValue::Integer(v) => {
                    // Contract: exact integers above the JavaScript
                    // safe range (2^53 - 1) travel as decimal strings
                    // — the manager parses them back exactly, and a
                    // JSON number would lose precision in any JS hop.
                    if v > (1u64 << 53) - 1 {
                        serde_json::json!(v.to_string())
                    } else {
                        serde_json::json!(v)
                    }
                }
            };
            let mut dimensions = BTreeMap::new();
            if let Some((key, dim)) = &s.dimension {
                dimensions.insert(key.to_string(), dim.clone());
            }
            Some(SampleJson {
                schema_version: SCHEMA_VERSION,
                target_kind: TARGET_KIND_VM.to_string(),
                target_id: vm_id.to_string(),
                metric_id: s.metric_id.to_string(),
                source: SOURCE_GUEST_AGENT.to_string(),
                kind: def.kind.as_str().to_string(),
                unit: def.unit.as_str().to_string(),
                observed_at_ms: now_ms,
                value,
                quality: QUALITY_VALID.to_string(),
                dimensions,
                boot_id: boot_id.to_string(),
                identity_epoch: identity_epoch.to_string(),
            })
        })
        .collect()
}

fn generate_csr() -> Result<(String, String), String> {
    let key = rcgen::KeyPair::generate().map_err(|error| format!("key generation: {error}"))?;
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    // The manager overrides the subject to CN=agent_id; the CSR
    // subject is decorative.
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "chv-monitor-agent");
    let csr = params
        .serialize_request(&key)
        .map_err(|error| format!("CSR serialization: {error}"))?
        .pem()
        .map_err(|error| format!("CSR PEM encoding: {error}"))?;
    Ok((csr, key.serialize_pem()))
}

fn system_now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Full `caused by` chain — reqwest's own Display stops at the first
/// layer, which is useless in operations logs.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        out.push_str("; caused by: ");
        out.push_str(&s.to_string());
        src = s.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_monitor_collectors::SampleValue;

    fn test_agent() -> (tempfile::TempDir, Agent) {
        let directory = tempfile::tempdir().unwrap();
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.distinguished_name = rcgen::DistinguishedName::new();
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "monitor-agent-unit-test-ca");
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let ca_path = directory.path().join("manager-ca.pem");
        std::fs::write(&ca_path, ca.pem()).unwrap();

        let config = AgentConfig {
            server_url: "https://127.0.0.1:9".to_string(),
            manager_ca_path: ca_path,
            claim_path: directory.path().join("claim"),
            credential_path: directory.path().join("credential.json"),
            state_dir: directory.path().join("state"),
            spool_dir: directory.path().join("spool"),
            interval_seconds: 15,
            max_spool_batches: 16,
            spool_max_age_seconds: 60,
            log_level: "info".to_string(),
            collectors: Default::default(),
            services: Default::default(),
            checks: Default::default(),
            plugins: Default::default(),
            transport: Default::default(),
        };
        let agent = Agent::start(config).unwrap();
        (directory, agent)
    }

    fn test_credential(agent_id: &str, credential_epoch: u64) -> StoredCredential {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, agent_id);
        let certificate = params.self_signed(&key).unwrap();
        StoredCredential {
            agent_id: agent_id.to_string(),
            vm_id: "vm-unit-test".to_string(),
            certificate_pem: certificate.pem(),
            private_key_pem: key.serialize_pem(),
            credential_epoch,
            expires_at_ms: i64::MAX,
        }
    }

    #[test]
    fn family_cadence_gates_sixty_and_thirty_second_families() {
        let mut c = FamilyCadence::default();
        // First tick: everything due.
        assert!(c.filesystems_due(1_000));
        assert!(c.processes_due(1_000));
        c.last_filesystems_ms = Some(1_000);
        c.last_processes_ms = Some(1_000);
        // +15 s: neither due yet.
        assert!(!c.filesystems_due(16_000));
        assert!(!c.processes_due(16_000));
        // +30 s: processes due, filesystems not.
        assert!(!c.filesystems_due(31_000));
        assert!(c.processes_due(31_000));
        // +60 s: both due.
        assert!(c.filesystems_due(61_000));
        assert!(c.processes_due(61_000));
        // A backwards clock never re-arms a family.
        c.last_filesystems_ms = Some(100_000);
        assert!(!c.filesystems_due(61_000));
    }

    #[test]
    fn family_cadence_gates_the_sixty_second_checks_family() {
        let mut c = FamilyCadence::default();
        assert!(c.checks_due(1_000), "first tick: checks due");
        c.last_checks_ms = Some(1_000);
        assert!(!c.checks_due(16_000), "+15 s: not due");
        assert!(!c.checks_due(60_000), "+59 s: not due");
        assert!(c.checks_due(61_000), "+60 s: due");
        c.last_checks_ms = Some(100_000);
        assert!(!c.checks_due(61_000), "backwards clock never re-arms");
    }

    #[test]
    fn outcomes_to_wire_maps_records_and_typed_state_samples() {
        use crate::checks::CheckOutcome;
        use crate::wire::CheckJson;
        use chv_monitoring_core::model::CheckStatus;

        let outcome = |check_id: &str, status: CheckStatus, duration_ms: u64| CheckOutcome {
            check: CheckJson {
                schema_version: 1,
                check_id: check_id.to_string(),
                service_key: Some("nginx.service".to_string()),
                status: status.as_str().to_string(),
                summary: Some("active (running)".to_string()),
                observed_at_ms: 1_000,
            },
            duration_ms,
        };
        let (records, samples) = outcomes_to_wire(vec![
            outcome("service:nginx.service", CheckStatus::Ok, 42),
            outcome("http:app", CheckStatus::Critical, 5_100),
        ]);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].check_id, "service:nginx.service");
        // One status + one duration sample per record, dimensioned by
        // check_id, statuses as TYPED INTEGER state codes (never
        // floats), durations as engine-measured seconds.
        assert_eq!(samples.len(), 4);
        let status = samples
            .iter()
            .find(|s| {
                s.metric_id == "check.status"
                    && s.dimension.as_ref().map(|d| d.1.as_str()) == Some("http:app")
            })
            .expect("http:app status sample");
        assert_eq!(status.value, SampleValue::Integer(2), "critical = code 2");
        let duration = samples
            .iter()
            .find(|s| {
                s.metric_id == "check.duration_seconds"
                    && s.dimension.as_ref().map(|d| d.1.as_str()) == Some("http:app")
            })
            .expect("http:app duration sample");
        match duration.value {
            SampleValue::Float(v) => assert!((v - 5.1).abs() < 1e-9, "5100 ms -> 5.1 s"),
            other => panic!("duration must be a float, got {other:?}"),
        }
        // Empty outcomes: empty wire forms (no fabricated samples).
        let (records, samples) = outcomes_to_wire(Vec::new());
        assert!(records.is_empty());
        assert!(samples.is_empty());
    }

    #[test]
    fn outcomes_to_wire_dedupes_colliding_check_ids() {
        use crate::checks::CheckOutcome;
        use crate::wire::CheckJson;
        use chv_monitoring_core::model::CheckStatus;

        let outcome = |check_id: &str| CheckOutcome {
            check: CheckJson {
                schema_version: 1,
                check_id: check_id.to_string(),
                service_key: None,
                status: CheckStatus::Ok.as_str().to_string(),
                summary: None,
                observed_at_ms: 1_000,
            },
            duration_ms: 10,
        };
        // Review-round-2 lesson: the manager whole-batch-rejects a
        // duplicate check_id, and the merge order is deterministic
        // (services, local checks, plugins) — a misconfigured
        // allowlist (two plugins claiming one id, a rejected
        // manifest's sanitized stem colliding with a declared id)
        // must degrade to ONE outcome, never poison the envelope.
        let (records, samples) = outcomes_to_wire(vec![
            outcome("service:ssh.service"),
            outcome("plugin:colliding"),
            outcome("plugin:colliding"),
        ]);
        assert_eq!(records.len(), 2, "first outcome wins, duplicate drops");
        assert_eq!(
            records
                .iter()
                .filter(|r| r.check_id == "plugin:colliding")
                .count(),
            1
        );
        // Exactly one status + one duration sample per surviving id
        // (the duplicate's samples drop with its record).
        assert_eq!(samples.len(), 4);
        assert_eq!(
            samples
                .iter()
                .filter(|s| s.dimension.as_ref().map(|d| d.1.as_str()) == Some("plugin:colliding"))
                .count(),
            2
        );
    }

    #[test]
    fn build_samples_encodes_big_integers_as_decimal_strings() {
        // Contract: integers above the JS-safe range (2^53 - 1)
        // travel as decimal strings; smaller ones stay JSON numbers.
        let collected = vec![
            CollectedSample {
                metric_id: "vm.guest.net.rx_bytes_total",
                value: SampleValue::Integer((1u64 << 53) - 1),
                dimension: Some(("interface_id", "phys:eth0".to_string())),
            },
            CollectedSample {
                metric_id: "vm.guest.net.tx_bytes_total",
                value: SampleValue::Integer(1u64 << 53),
                dimension: Some(("interface_id", "phys:eth0".to_string())),
            },
        ];
        let out = build_samples(&collected, "vm-1", "boot", "epoch-1", 1_000);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].value, serde_json::json!((1u64 << 53) - 1));
        assert_eq!(
            out[1].value,
            serde_json::json!((1u64 << 53).to_string()),
            "2^53 must encode as a decimal string"
        );
        assert_eq!(
            out[0].dimensions.get("interface_id").map(String::as_str),
            Some("phys:eth0")
        );
        // Kind/unit resolve from the registry, never hard-coded.
        assert_eq!(out[0].kind, "counter");
        assert_eq!(out[0].unit, "bytes");
    }

    #[test]
    fn enrolled_client_failure_is_retried_from_the_persisted_credential() {
        let (_directory, mut agent) = test_agent();
        let old = test_credential("agent-old", 1);
        agent.adopt_enrolled_credential(old.clone());
        assert!(agent.client_matches_credential(&old));

        // Simulate a transient client-construction failure after the new
        // credential was durably stored: enrollment must not retain the
        // old identity's client, and the next tick must rebuild it.
        let enrolled = test_credential("agent-new", 1);
        agent.fail_next_client_build = true;
        agent.adopt_enrolled_credential(enrolled.clone());
        assert!(agent.client.is_none());
        assert!(agent.client_credential.is_none());
        assert_eq!(
            agent
                .credential
                .as_ref()
                .map(|credential| credential.agent_id.as_str()),
            Some("agent-new")
        );

        assert!(
            agent.ensure_manager_client(),
            "the persisted credential must be retried, not stranded"
        );
        assert!(agent.client_matches_credential(&enrolled));
    }

    #[test]
    fn rotation_client_failure_retains_old_client_and_retries_new_credential() {
        let (_directory, mut agent) = test_agent();
        let old = test_credential("agent-rotation", 1);
        agent.adopt_enrolled_credential(old.clone());

        let rotated = test_credential("agent-rotation", 2);
        agent.fail_next_client_build = true;
        agent.adopt_rotated_credential(rotated.clone());

        // The old client (and its matching envelope identity) remains
        // usable through the manager's grace window; the new credential
        // is the desired state and must be retried.
        assert!(agent.client.is_some());
        assert!(agent.client_matches_credential(&old));
        assert_eq!(
            agent
                .active_credential()
                .map(|credential| credential.credential_epoch),
            Some(1)
        );
        assert_eq!(
            agent
                .credential
                .as_ref()
                .map(|credential| credential.credential_epoch),
            Some(2)
        );

        assert!(agent.ensure_manager_client());
        assert!(agent.client_matches_credential(&rotated));
        assert_eq!(
            agent
                .active_credential()
                .map(|credential| credential.credential_epoch),
            Some(2)
        );
    }

    #[test]
    fn failed_sequence_allocation_leaves_due_schedule_for_retry() {
        let directory = tempfile::tempdir().unwrap();
        let state = AgentState::load(directory.path()).unwrap();
        let original_cadence = FamilyCadence::default();
        let pending_cadence = FamilyCadence {
            last_filesystems_ms: Some(1_000),
            last_processes_ms: Some(1_000),
            last_checks_ms: Some(1_000),
        };
        let pending_plugin_last_run = || HashMap::from([("plugin:test".to_string(), 1_000)]);
        let mut cadence = original_cadence;
        let mut plugin_last_run = HashMap::from([("plugin:test".to_string(), 500)]);

        // Force next_sequence's create_dir_all to fail after the
        // collection phase has staged every cadence/plugin update.
        let sequences = directory.path().join("sequences");
        std::fs::write(&sequences, b"not a directory").unwrap();
        let result = commit_collection_schedule(
            &state,
            "boot-test",
            pending_cadence,
            pending_plugin_last_run(),
            &mut cadence,
            &mut plugin_last_run,
        );
        assert!(result.is_err());
        assert_eq!(cadence, original_cadence);
        assert_eq!(plugin_last_run.get("plugin:test"), Some(&500));
        assert!(
            cadence.filesystems_due(61_000)
                && cadence.processes_due(31_000)
                && cadence.checks_due(61_000),
            "failed allocation must leave every due window retryable"
        );

        std::fs::remove_file(&sequences).unwrap();
        let sequence = commit_collection_schedule(
            &state,
            "boot-test",
            pending_cadence,
            pending_plugin_last_run(),
            &mut cadence,
            &mut plugin_last_run,
        )
        .unwrap();
        assert_eq!(sequence, 1);
        assert_eq!(cadence, pending_cadence);
        assert_eq!(plugin_last_run.get("plugin:test"), Some(&1_000));
    }
}
