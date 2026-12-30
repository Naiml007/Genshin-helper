//! Pure-data Zero-Login event-sourced `SyncJournalStore` (`gh-core::sync_journal`).
//!
//! Guarantees:
//! 1. Zero cookies, zero passwords, zero raw UIDs — only `"{provider}:{16 lowercase hex}"` hashes
//!    or `"local"` for Offline/Kongying.
//! 2. Event sourcing: `effective = apply_ordered_ops(baseline, journal_ops)` so stale web
//!    snapshots never erase fresh local `Alt+F` marks.
//! 3. Fail-closed baselines: rejects `logged_in == false` for cloud providers.
//! 4. Single-authority `flush_lease` so concurrent tabs never double-flush.
//! 5. Atomic persistence with `.bak` recovery and in-flight downgrade to `Queued` on reload.
//! 6. Explicit auto-flush (`<= 50` ops) vs user-confirmation (`> 50` ops) vs account-mismatch block.

use crate::atomic_io;
use crate::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SYNC_JOURNAL_SCHEMA_VERSION: u32 = 1;
pub const MAX_SNAPSHOT_IDS_PER_MAP: usize = 200_000;
pub const MAX_JOURNAL_OPS: usize = 50_000;
pub const MAX_FLUSH_BATCH_SIZE: usize = 50;
pub const AUTO_FLUSH_OP_THRESHOLD: usize = 50;
pub const FLUSH_LEASE_TTL_MS: u64 = 30_000;
pub const MAX_JOURNAL_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ACCOUNTS: usize = 16;
const MAX_PIN_ID_BYTES: usize = 128;
const MAX_ERROR_CODE_BYTES: usize = 64;
const MAX_TAB_ID_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncProvider {
    Hoyolab,
    Miyoushe,
    Appsample,
    Kongying,
    Offline,
}

impl SyncProvider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hoyolab => "hoyolab",
            Self::Miyoushe => "miyoushe",
            Self::Appsample => "appsample",
            Self::Kongying => "kongying",
            Self::Offline => "offline",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hoyolab" => Ok(Self::Hoyolab),
            "miyoushe" => Ok(Self::Miyoushe),
            "appsample" => Ok(Self::Appsample),
            "kongying" => Ok(Self::Kongying),
            "offline" => Ok(Self::Offline),
            other => Err(CoreError::InvalidArgument(format!(
                "unsupported sync provider: {other}"
            ))),
        }
    }
}

/// Validated account scope: `"{provider}:{16 lowercase hex}"` for cloud accounts,
/// or `"local"` for Offline / Kongying local progress.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountKey {
    pub provider: SyncProvider,
    pub account_hash: String,
}

impl AccountKey {
    pub fn offline_local() -> Self {
        Self {
            provider: SyncProvider::Offline,
            account_hash: "local".to_owned(),
        }
    }

    pub fn new(provider: SyncProvider, account_hash: &str) -> CoreResult<Self> {
        let trimmed = account_hash.trim();
        if trimmed == "local" && matches!(provider, SyncProvider::Offline | SyncProvider::Kongying) {
            return Ok(Self {
                provider,
                account_hash: "local".to_owned(),
            });
        }
        let expected_prefix = format!("{}:", provider.as_str());
        let Some(hex) = trimmed.strip_prefix(&expected_prefix) else {
            return Err(CoreError::InvalidArgument(
                "invalid account_hash prefix or format".into(),
            ));
        };
        if hex.len() != 16
            || !hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(CoreError::InvalidArgument(
                "account_hash must be '<provider>:<16 lowercase hex>'".into(),
            ));
        }
        Ok(Self {
            provider,
            account_hash: trimmed.to_owned(),
        })
    }

    pub fn validate(&self) -> CoreResult<()> {
        Self::new(self.provider, &self.account_hash).map(|_| ())
    }

    pub fn is_local(&self) -> bool {
        self.account_hash == "local"
    }

    pub fn storage_key(&self) -> String {
        if self.is_local() {
            format!("{}:local", self.provider.as_str())
        } else {
            self.account_hash.clone()
        }
    }
}

pub fn validate_pin_id(pin_id: &str) -> CoreResult<String> {
    let trimmed = pin_id.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PIN_ID_BYTES {
        return Err(CoreError::InvalidArgument("invalid pin_id length".into()));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
    {
        return Err(CoreError::InvalidArgument(
            "pin_id contains disallowed characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn sanitize_error_code(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
        .take(MAX_ERROR_CODE_BYTES)
        .map(char::from)
        .collect();
    if cleaned.is_empty() {
        "sync_error".to_owned()
    } else {
        cleaned
    }
}

fn validate_tab_id(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TAB_ID_BYTES {
        return Err(CoreError::InvalidArgument("invalid owner_tab_id".into()));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CoreError::InvalidArgument("owner_tab_id contains control chars".into()));
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinOpAction {
    Mark,
    Unmark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum OpStatus {
    Queued,
    InFlight {
        lease_id: String,
        leased_until_ms: u64,
        #[serde(default)]
        prev_attempts: u32,
    },
    FailedRetryable {
        attempts: u32,
        last_error_code: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalOp {
    pub op_id: u64,
    pub account: AccountKey,
    pub map_id: i32,
    pub pin_id: String,
    pub action: PinOpAction,
    pub created_at_ms: u64,
    pub status: OpStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderBaseline {
    pub account: AccountKey,
    #[serde(default)]
    pub marked_by_map: BTreeMap<i32, BTreeSet<String>>,
    pub snapshot_at_ms: u64,
    #[serde(default)]
    pub last_flush_at_ms: Option<u64>,
    #[serde(default)]
    pub last_sync_error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveFlushLease {
    pub lease_id: String,
    pub owner_tab_id: String,
    pub account: AccountKey,
    pub op_ids: Vec<u64>,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FlushDecision {
    NothingToFlush,
    AutoFlush {
        count: usize,
    },
    RequireUserConfirm {
        count: usize,
    },
    ConfirmAdoptOffline {
        count: usize,
    },
    BlockedAccountMismatch {
        expected_hash: String,
        actual_hash: String,
        pending_count: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalOpOutcome {
    AppliedOffline,
    Queued { op_id: u64 },
    CancelledPending { cancelled_op_id: u64 },
    Deduplicated { op_id: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotIngestOutcome {
    pub map_id: i32,
    pub baseline_count: usize,
    pub pruned_ops: usize,
    pub retained_pending_ops: usize,
    #[serde(default)]
    pub offline_pending_ops: usize,
    pub account_mismatch: bool,
    pub flush_decision: FlushDecision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlushBatch {
    pub lease_id: String,
    pub owner_tab_id: String,
    pub account: AccountKey,
    pub map_id: i32,
    pub action: PinOpAction,
    pub op_ids: Vec<u64>,
    pub pin_ids: Vec<String>,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckOutcome {
    pub acked_count: usize,
    pub failed_count: usize,
    pub remaining_pending_ops: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalLoadSource {
    Fresh,
    Primary,
    BackupRecovered,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncJournalDisk {
    schema_version: u32,
    active_account: AccountKey,
    next_op_id: u64,
    #[serde(default)]
    baselines: Vec<ProviderBaseline>,
    #[serde(default)]
    ops: Vec<JournalOp>,
}

type EffectiveMarkedCacheEntry = (Arc<BTreeSet<String>>, Arc<HashSet<u64>>);

/// Event-sourced local progress baseline + pending cloud flush journal.
#[derive(Debug, Clone)]
pub struct SyncJournalStore {
    active_account: AccountKey,
    next_op_id: u64,
    lease_seq: u64,
    baselines: BTreeMap<String, ProviderBaseline>,
    ops: Vec<JournalOp>,
    active_lease: Option<ActiveFlushLease>,
    effective_cache: HashMap<(String, i32), EffectiveMarkedCacheEntry>,
    conflict_count: u64,
    last_error_code: Option<String>,
}

impl Default for SyncJournalStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncJournalStore {
    pub fn new() -> Self {
        Self {
            active_account: AccountKey::offline_local(),
            next_op_id: 1,
            lease_seq: 1,
            baselines: BTreeMap::new(),
            ops: Vec::new(),
            active_lease: None,
            effective_cache: HashMap::new(),
            conflict_count: 0,
            last_error_code: None,
        }
    }

    pub fn active_account(&self) -> &AccountKey {
        &self.active_account
    }

    pub fn pending_ops_count(&self) -> usize {
        self.ops.len()
    }

    pub fn pending_ops_for_account(&self, account: &AccountKey) -> usize {
        self.ops.iter().filter(|op| &op.account == account).count()
    }

    pub fn has_baseline_for(&self, account: &AccountKey, map_id: i32) -> bool {
        self.baselines
            .get(&account.storage_key())
            .is_some_and(|b| b.marked_by_map.contains_key(&map_id))
    }

    pub fn pending_pin_overrides(
        &self,
        account: &AccountKey,
        map_id: i32,
    ) -> std::collections::HashMap<String, bool> {
        let mut out = std::collections::HashMap::new();
        for op in &self.ops {
            if &op.account == account && op.map_id == map_id {
                out.insert(op.pin_id.clone(), op.action == PinOpAction::Mark);
            }
        }
        out
    }

    /// Discards all pending (queued/in-flight/retryable) ops and clears any active flush lease.
    pub fn clear_pending_ops(&mut self) -> usize {
        let removed = self.ops.len();
        self.ops.clear();
        self.active_lease = None;
        self.effective_cache.clear();
        self.last_error_code = None;
        removed
    }

    fn invalidate_cache(&mut self, account: &AccountKey, map_id: i32) {
        self.effective_cache.remove(&(account.storage_key(), map_id));
    }

    fn build_effective_pair(
        &self,
        account: &AccountKey,
        map_id: i32,
    ) -> (Arc<BTreeSet<String>>, Arc<HashSet<u64>>) {
        let mut set = self
            .baselines
            .get(&account.storage_key())
            .and_then(|b| b.marked_by_map.get(&map_id))
            .cloned()
            .unwrap_or_default();
        for op in &self.ops {
            if &op.account == account && op.map_id == map_id {
                match op.action {
                    PinOpAction::Mark => {
                        set.insert(op.pin_id.clone());
                    }
                    PinOpAction::Unmark => {
                        set.remove(&op.pin_id);
                    }
                }
            }
        }
        let mut num_set = HashSet::new();
        if matches!(
            account.provider,
            SyncProvider::Hoyolab | SyncProvider::Miyoushe | SyncProvider::Offline
        ) {
            num_set.reserve(set.len());
            for pid in &set {
                if let Ok(n) = pid.parse::<u64>() {
                    num_set.insert(n);
                }
            }
        }
        (Arc::new(set), Arc::new(num_set))
    }

    pub fn validate_pin_id_for_provider(provider: SyncProvider, pin_id: &str) -> CoreResult<String> {
        let clean_pid = validate_pin_id(pin_id)?;
        // Guard cross-provider namespace integrity: never mix raw numeric HoYoLAB IDs with
        // Kongying or AppSample prefixed IDs across accounts.
        match provider {
            SyncProvider::Kongying if !clean_pid.starts_with("kongying:") => {
                return Err(CoreError::InvalidArgument(format!(
                    "pin_id namespace mismatch for kongying account: {clean_pid}"
                )));
            }
            SyncProvider::Appsample if !clean_pid.starts_with("appsample:") => {
                return Err(CoreError::InvalidArgument(format!(
                    "pin_id namespace mismatch for appsample account: {clean_pid}"
                )));
            }
            SyncProvider::Hoyolab | SyncProvider::Miyoushe if clean_pid.contains(':') => {
                return Err(CoreError::InvalidArgument(format!(
                    "pin_id namespace mismatch for {} account: {clean_pid}",
                    provider.as_str()
                )));
            }
            _ => {}
        }
        Ok(clean_pid)
    }

    pub fn effective_marked_arcs(
        &mut self,
        account: &AccountKey,
        map_id: i32,
    ) -> (Arc<BTreeSet<String>>, Arc<HashSet<u64>>) {
        let key = (account.storage_key(), map_id);
        if let Some(cached) = self.effective_cache.get(&key) {
            return (Arc::clone(&cached.0), Arc::clone(&cached.1));
        }
        let built = self.build_effective_pair(account, map_id);
        self.effective_cache
            .insert(key, (Arc::clone(&built.0), Arc::clone(&built.1)));
        built
    }

    pub fn effective_marked_set(&mut self, account: &AccountKey, map_id: i32) -> BTreeSet<String> {
        let (arc, _) = self.effective_marked_arcs(account, map_id);
        (*arc).clone()
    }

    pub fn account_for_pin_id(&self, pin_id: &str) -> AccountKey {
        let active = &self.active_account;
        if pin_id.starts_with("appsample:") {
            if active.provider == SyncProvider::Appsample {
                active.clone()
            } else {
                AccountKey::offline_local()
            }
        } else if pin_id.starts_with("kongying:") {
            if active.provider == SyncProvider::Kongying {
                active.clone()
            } else {
                AccountKey::new(SyncProvider::Kongying, "local")
                    .unwrap_or_else(|_| AccountKey::offline_local())
            }
        } else if !pin_id.contains(':') {
            if matches!(
                active.provider,
                SyncProvider::Hoyolab | SyncProvider::Miyoushe | SyncProvider::Offline
            ) {
                active.clone()
            } else {
                AccountKey::offline_local()
            }
        } else {
            active.clone()
        }
    }

    pub fn account_for_provider(&self, provider: &str) -> AccountKey {
        let active = &self.active_account;
        if active.provider.as_str() == provider {
            return active.clone();
        }
        if provider == "kongying" {
            return AccountKey::new(SyncProvider::Kongying, "local")
                .unwrap_or_else(|_| AccountKey::offline_local());
        }
        AccountKey::offline_local()
    }

    pub fn official_account(&self) -> AccountKey {
        let active = &self.active_account;
        if matches!(
            active.provider,
            SyncProvider::Hoyolab | SyncProvider::Miyoushe | SyncProvider::Offline
        ) {
            active.clone()
        } else {
            AccountKey::offline_local()
        }
    }

    pub fn is_effectively_marked_for(
        &mut self,
        account: &AccountKey,
        map_id: i32,
        pin_id: &str,
    ) -> bool {
        let key = (account.storage_key(), map_id);
        if !self.effective_cache.contains_key(&key) {
            let built = self.build_effective_pair(account, map_id);
            self.effective_cache.insert(key.clone(), built);
        }
        self.effective_cache
            .get(&key)
            .is_some_and(|(s, _)| s.contains(pin_id))
    }

    pub fn is_effectively_marked(&mut self, map_id: i32, pin_id: &str) -> bool {
        let acct = self.active_account.clone();
        self.is_effectively_marked_for(&acct, map_id, pin_id)
    }

    pub fn knows_pin(&self, map_id: i32, pin_id: &str) -> bool {
        let target_acct = self.account_for_pin_id(pin_id);
        if self.ops.iter().any(|op| {
            (op.account == self.active_account || op.account == target_acct)
                && op.map_id == map_id
                && op.pin_id == pin_id
        }) {
            return true;
        }
        let in_acct = |acct: &AccountKey| {
            self.baselines
                .get(&acct.storage_key())
                .and_then(|b| b.marked_by_map.get(&map_id))
                .is_some_and(|s| s.contains(pin_id))
        };
        in_acct(&self.active_account) || (target_acct != self.active_account && in_acct(&target_acct))
    }

    /// Mirrors a live browser mark/unmark into the active account's in-memory baseline without
    /// queueing a duplicate offline pending op or synthesizing a partial baseline for unsynced maps.
    pub fn apply_live_baseline_override(&mut self, map_id: i32, pin_id: &str, marked: bool) {
        let acct = self.active_account.clone();
        if map_id <= 0 || Self::validate_pin_id_for_provider(acct.provider, pin_id).is_err() {
            return;
        }
        let mut changed = false;
        if let Some(baseline) = self.baselines.get_mut(&acct.storage_key())
            && let Some(set) = baseline.marked_by_map.get_mut(&map_id)
        {
            if marked {
                changed |= set.insert(pin_id.to_owned());
            } else {
                changed |= set.remove(pin_id);
            }
        }
        // Remove queued/retryable ops for this exact pin now superseded or contradicted by the
        // live browser action; preserve InFlight ops so an active lease ack stays consistent.
        let before_ops = self.ops.len();
        self.ops.retain(|op| {
            !(op.account == acct
                && op.map_id == map_id
                && op.pin_id == pin_id
                && !matches!(op.status, OpStatus::InFlight { .. }))
        });
        if self.ops.len() != before_ops {
            changed = true;
        }
        if changed {
            self.invalidate_cache(&acct, map_id);
        }
    }

    fn expire_stale_lease(&mut self, now_ms: u64) {
        let expired = self
            .active_lease
            .as_ref()
            .is_some_and(|l| now_ms >= l.expires_at_ms);
        if !expired {
            return;
        }
        let Some(lease) = self.active_lease.take() else {
            return;
        };
        for op in &mut self.ops {
            if let OpStatus::InFlight {
                ref lease_id,
                prev_attempts,
                ..
            } = op.status
                && lease_id == &lease.lease_id
            {
                op.status = if prev_attempts > 0 {
                    OpStatus::FailedRetryable {
                        attempts: prev_attempts,
                        last_error_code: "lease_expired".to_owned(),
                    }
                } else {
                    OpStatus::Queued
                };
            }
        }
    }

    pub fn record_local_op(
        &mut self,
        map_id: i32,
        pin_id: &str,
        action: PinOpAction,
        now_ms: u64,
    ) -> CoreResult<LocalOpOutcome> {
        let acct = self.active_account.clone();
        self.record_local_op_for_account(&acct, map_id, pin_id, action, now_ms)
    }

    pub fn record_local_op_for_account(
        &mut self,
        account: &AccountKey,
        map_id: i32,
        pin_id: &str,
        action: PinOpAction,
        now_ms: u64,
    ) -> CoreResult<LocalOpOutcome> {
        if map_id <= 0 {
            return Err(CoreError::InvalidArgument(format!("invalid map_id: {map_id}")));
        }
        account.validate()?;
        let clean_pid = Self::validate_pin_id_for_provider(account.provider, pin_id)?;
        let acct = account.clone();
        if acct.provider == SyncProvider::Offline {
            let entry = self
                .baselines
                .entry(acct.storage_key())
                .or_insert_with(|| ProviderBaseline {
                    account: acct.clone(),
                    marked_by_map: BTreeMap::new(),
                    snapshot_at_ms: now_ms,
                    last_flush_at_ms: None,
                    last_sync_error_code: None,
                });
            let map_set = entry.marked_by_map.entry(map_id).or_default();
            if map_set.len() >= MAX_SNAPSHOT_IDS_PER_MAP
                && action == PinOpAction::Mark
                && !map_set.contains(&clean_pid)
            {
                return Err(CoreError::InvalidData("offline snapshot pin cap reached".into()));
            }
            match action {
                PinOpAction::Mark => {
                    map_set.insert(clean_pid);
                }
                PinOpAction::Unmark => {
                    map_set.remove(&clean_pid);
                }
            }
            entry.snapshot_at_ms = now_ms;
            self.invalidate_cache(&acct, map_id);
            return Ok(LocalOpOutcome::AppliedOffline);
        }

        // Check the latest op for this exact (account, map_id, pin_id).
        if let Some(pos) = self.ops.iter().rposition(|op| {
            op.account == acct && op.map_id == map_id && op.pin_id == clean_pid
        }) {
            let is_queued = !matches!(self.ops[pos].status, OpStatus::InFlight { .. });
            if is_queued {
                if self.ops[pos].action == action {
                    return Ok(LocalOpOutcome::Deduplicated {
                        op_id: self.ops[pos].op_id,
                    });
                }
                // Opposite queued op: cancel it instead of emitting a redundant network round-trip.
                let cancelled = self.ops.remove(pos);
                self.invalidate_cache(&acct, map_id);
                return Ok(LocalOpOutcome::CancelledPending {
                    cancelled_op_id: cancelled.op_id,
                });
            }
        }

        if self.ops.len() >= MAX_JOURNAL_OPS {
            return Err(CoreError::InvalidData(format!(
                "sync journal reached max pending ops ({MAX_JOURNAL_OPS})"
            )));
        }
        let op_id = self.next_op_id;
        self.next_op_id = self.next_op_id.saturating_add(1);
        self.ops.push(JournalOp {
            op_id,
            account: acct.clone(),
            map_id,
            pin_id: clean_pid,
            action,
            created_at_ms: now_ms,
            status: OpStatus::Queued,
        });
        self.invalidate_cache(&acct, map_id);
        Ok(LocalOpOutcome::Queued { op_id })
    }

    pub fn ingest_web_snapshot(
        &mut self,
        account: AccountKey,
        map_id: i32,
        marked_ids: BTreeSet<String>,
        logged_in: bool,
        now_ms: u64,
    ) -> CoreResult<SnapshotIngestOutcome> {
        account.validate()?;
        if map_id <= 0 {
            return Err(CoreError::InvalidArgument(format!("invalid map_id: {map_id}")));
        }
        // Fail-closed baseline: never accept an unauthenticated / empty response for cloud maps.
        if account.provider != SyncProvider::Kongying
            && account.provider != SyncProvider::Offline
            && !logged_in
        {
            self.last_error_code = Some("not_logged_in".to_owned());
            return Err(CoreError::Sync("refusing snapshot while logged out".into()));
        }
        if marked_ids.len() > MAX_SNAPSHOT_IDS_PER_MAP {
            return Err(CoreError::InvalidData(format!(
                "snapshot exceeds max ids per map ({MAX_SNAPSHOT_IDS_PER_MAP})"
            )));
        }
        let mut clean_ids = BTreeSet::new();
        for pid in marked_ids {
            clean_ids.insert(Self::validate_pin_id_for_provider(account.provider, &pid)?);
        }

        // Check for pending ops belonging to the same provider under a DIFFERENT account hash.
        if let Some(existing_pending) = self
            .ops
            .iter()
            .find(|op| op.account.provider == account.provider && op.account != account)
            .map(|op| op.account.account_hash.clone())
        {
            self.conflict_count = self.conflict_count.saturating_add(1);
            self.last_error_code = Some("account_mismatch".to_owned());
            let pending_count = self
                .ops
                .iter()
                .filter(|op| {
                    op.account.provider == account.provider
                        && op.account.account_hash == existing_pending
                })
                .count();
            return Ok(SnapshotIngestOutcome {
                map_id,
                baseline_count: 0,
                pruned_ops: 0,
                retained_pending_ops: pending_count,
                offline_pending_ops: 0,
                account_mismatch: true,
                flush_decision: FlushDecision::BlockedAccountMismatch {
                    expected_hash: existing_pending,
                    actual_hash: account.account_hash,
                    pending_count,
                },
            });
        }

        if !self.baselines.contains_key(&account.storage_key())
            && self.baselines.len() >= MAX_ACCOUNTS
        {
            return Err(CoreError::InvalidData(format!(
                "max stored accounts ({MAX_ACCOUNTS}) reached"
            )));
        }
        let baseline_count = clean_ids.len();
        let entry = self
            .baselines
            .entry(account.storage_key())
            .or_insert_with(|| ProviderBaseline {
                account: account.clone(),
                marked_by_map: BTreeMap::new(),
                snapshot_at_ms: now_ms,
                last_flush_at_ms: None,
                last_sync_error_code: None,
            });
        entry.marked_by_map.insert(map_id, clean_ids.clone());
        entry.snapshot_at_ms = now_ms;
        entry.last_sync_error_code = None;

        // Idempotently prune Queued ops ONLY when they are the latest op for that pin on
        // `(account, map_id)` AND cloud already reflects the desired state. Fresh local marks
        // absent from a stale snapshot remain queued!
        let mut last_idx_by_pin: HashMap<String, usize> = HashMap::new();
        for (idx, op) in self.ops.iter().enumerate() {
            if op.account == account && op.map_id == map_id {
                last_idx_by_pin.insert(op.pin_id.clone(), idx);
            }
        }
        let mut prune_flags = vec![false; self.ops.len()];
        let mut pruned_ops = 0usize;
        for (idx, op) in self.ops.iter().enumerate() {
            if op.account != account || op.map_id != map_id {
                continue;
            }
            if last_idx_by_pin.get(&op.pin_id).copied() != Some(idx) {
                continue;
            }
            if matches!(op.status, OpStatus::InFlight { .. }) {
                continue;
            }
            let cloud_has = clean_ids.contains(&op.pin_id);
            let satisfied = match op.action {
                PinOpAction::Mark => cloud_has,
                PinOpAction::Unmark => !cloud_has,
            };
            if satisfied {
                prune_flags[idx] = true;
                pruned_ops += 1;
            }
        }
        if pruned_ops > 0 {
            let mut keep_idx = 0usize;
            self.ops.retain(|_| {
                let keep = !prune_flags[keep_idx];
                keep_idx += 1;
                keep
            });
        }

        // Never mix `offline:local` marks into a cloud account silently; surface count for explicit consent.
        self.active_account = account.clone();
        self.invalidate_cache(&account, map_id);
        let offline_pending_ops = if account.provider == SyncProvider::Offline {
            0
        } else {
            self.count_adoptable_offline_marks(&account)
        };
        let retained_pending_ops = self.pending_ops_for_account(&account);
        let mut flush_decision = self.evaluate_flush_policy(&account);
        if flush_decision == FlushDecision::NothingToFlush && offline_pending_ops > 0 {
            flush_decision = FlushDecision::ConfirmAdoptOffline {
                count: offline_pending_ops,
            };
        }
        Ok(SnapshotIngestOutcome {
            map_id,
            baseline_count,
            pruned_ops,
            retained_pending_ops,
            offline_pending_ops,
            account_mismatch: false,
            flush_decision,
        })
    }

    fn count_adoptable_offline_marks(&self, target: &AccountKey) -> usize {
        if target.provider == SyncProvider::Offline {
            return 0;
        }
        let offline_key = AccountKey::offline_local().storage_key();
        let Some(offline_base) = self.baselines.get(&offline_key) else {
            return 0;
        };
        let target_base = self.baselines.get(&target.storage_key());
        let mut count = 0usize;
        for (&mid, pids) in &offline_base.marked_by_map {
            let existing = target_base.and_then(|b| b.marked_by_map.get(&mid));
            for pid in pids {
                if Self::validate_pin_id_for_provider(target.provider, pid).is_err() {
                    continue;
                }
                if existing.is_some_and(|s| s.contains(pid)) {
                    continue;
                }
                if self.ops.iter().any(|op| {
                    &op.account == target
                        && op.map_id == mid
                        && &op.pin_id == pid
                        && op.action == PinOpAction::Mark
                }) {
                    continue;
                }
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Explicitly queues `offline:local` marks that fit `target.provider` into `self.ops` for
    /// `target` (never called automatically). Returns how many marks were queued.
    pub fn adopt_offline_ops_into(&mut self, target: &AccountKey, now_ms: u64) -> CoreResult<usize> {
        target.validate()?;
        if target.provider == SyncProvider::Offline {
            return Err(CoreError::InvalidArgument("cannot adopt offline marks into offline account".into()));
        }
        if target != &self.active_account {
            return Err(CoreError::Sync("account_mismatch".into()));
        }
        if self
            .ops
            .iter()
            .any(|op| op.account.provider == target.provider && &op.account != target)
        {
            return Err(CoreError::Sync("account_mismatch".into()));
        }
        let offline_key = AccountKey::offline_local().storage_key();
        let offline_maps = match self.baselines.get(&offline_key) {
            Some(b) => b.marked_by_map.clone(),
            None => return Ok(0),
        };
        let target_maps = self
            .baselines
            .get(&target.storage_key())
            .map(|b| b.marked_by_map.clone())
            .unwrap_or_default();
        let mut adopted = 0usize;
        let mut migrated: Vec<(i32, String)> = Vec::new();
        let mut touched_maps: BTreeSet<i32> = BTreeSet::new();
        for (mid, pids) in offline_maps {
            let existing = target_maps.get(&mid);
            for pid in pids {
                if Self::validate_pin_id_for_provider(target.provider, &pid).is_err() {
                    continue;
                }
                if existing.is_some_and(|s| s.contains(&pid)) {
                    migrated.push((mid, pid));
                    touched_maps.insert(mid);
                    continue;
                }
                if self.ops.iter().any(|op| {
                    &op.account == target
                        && op.map_id == mid
                        && op.pin_id == pid
                        && op.action == PinOpAction::Mark
                }) {
                    migrated.push((mid, pid));
                    touched_maps.insert(mid);
                    continue;
                }
                if self.ops.len() >= MAX_JOURNAL_OPS {
                    break;
                }
                let op_id = self.next_op_id;
                self.next_op_id = self.next_op_id.saturating_add(1);
                self.ops.push(JournalOp {
                    op_id,
                    account: target.clone(),
                    map_id: mid,
                    pin_id: pid.clone(),
                    action: PinOpAction::Mark,
                    created_at_ms: now_ms,
                    status: OpStatus::Queued,
                });
                migrated.push((mid, pid));
                touched_maps.insert(mid);
                adopted = adopted.saturating_add(1);
            }
        }
        if let Some(entry) = self.baselines.get_mut(&offline_key) {
            for (mid, pid) in migrated {
                if let Some(set) = entry.marked_by_map.get_mut(&mid) {
                    set.remove(&pid);
                    if set.is_empty() {
                        entry.marked_by_map.remove(&mid);
                    }
                }
            }
            if entry.marked_by_map.is_empty() {
                self.baselines.remove(&offline_key);
            }
        }
        let offline_acct = AccountKey::offline_local();
        for mid in touched_maps {
            self.invalidate_cache(&offline_acct, mid);
            self.invalidate_cache(target, mid);
        }
        Ok(adopted)
    }

    /// Removes all stored `offline:local` marks and any stray offline ops after user declines adoption.
    pub fn discard_offline_ops(&mut self) -> usize {
        self.discard_offline_ops_for_provider(None)
    }

    /// Removes stored `offline:local` marks and stray offline ops matching `provider`'s pin-ID
    /// namespace (or all `offline:local` entries when `provider` is `None` / `Offline`), so
    /// declining adoption on one Web Map provider never erases offline marks belonging to another.
    pub fn discard_offline_ops_for_provider(&mut self, provider: Option<SyncProvider>) -> usize {
        let scoped_provider = provider.filter(|p| *p != SyncProvider::Offline);
        let offline_acct = AccountKey::offline_local();
        let offline_key = offline_acct.storage_key();
        let mut removed = 0usize;
        let mut touched_maps: BTreeSet<i32> = BTreeSet::new();
        if let Some(p) = scoped_provider {
            if let Some(entry) = self.baselines.get_mut(&offline_key) {
                let mut empty_maps = Vec::new();
                for (&mid, pids) in &mut entry.marked_by_map {
                    let before = pids.len();
                    pids.retain(|pid| Self::validate_pin_id_for_provider(p, pid).is_err());
                    let delta = before.saturating_sub(pids.len());
                    if delta > 0 {
                        removed = removed.saturating_add(delta);
                        touched_maps.insert(mid);
                    }
                    if pids.is_empty() {
                        empty_maps.push(mid);
                    }
                }
                for mid in empty_maps {
                    entry.marked_by_map.remove(&mid);
                }
                if entry.marked_by_map.is_empty() {
                    self.baselines.remove(&offline_key);
                }
            }
            let before = self.ops.len();
            self.ops.retain(|op| {
                if op.account == offline_acct
                    && Self::validate_pin_id_for_provider(p, &op.pin_id).is_ok()
                {
                    touched_maps.insert(op.map_id);
                    false
                } else {
                    true
                }
            });
            removed = removed.saturating_add(before.saturating_sub(self.ops.len()));
        } else {
            if let Some(entry) = self.baselines.remove(&offline_key) {
                for (mid, pids) in entry.marked_by_map {
                    removed = removed.saturating_add(pids.len());
                    touched_maps.insert(mid);
                }
            }
            let before = self.ops.len();
            self.ops.retain(|op| {
                if op.account == offline_acct {
                    touched_maps.insert(op.map_id);
                    false
                } else {
                    true
                }
            });
            removed = removed.saturating_add(before.saturating_sub(self.ops.len()));
        }
        for mid in touched_maps {
            self.invalidate_cache(&offline_acct, mid);
        }
        removed
    }

    pub fn evaluate_flush_policy(&self, account: &AccountKey) -> FlushDecision {
        if let Some(existing_pending) = self
            .ops
            .iter()
            .find(|op| op.account.provider == account.provider && &op.account != account)
            .map(|op| op.account.account_hash.clone())
        {
            let pending_count = self
                .ops
                .iter()
                .filter(|op| {
                    op.account.provider == account.provider
                        && op.account.account_hash == existing_pending
                })
                .count();
            return FlushDecision::BlockedAccountMismatch {
                expected_hash: existing_pending,
                actual_hash: account.account_hash.clone(),
                pending_count,
            };
        }
        let count = self.pending_ops_for_account(account);
        if count == 0 {
            FlushDecision::NothingToFlush
        } else if count <= AUTO_FLUSH_OP_THRESHOLD {
            FlushDecision::AutoFlush { count }
        } else {
            FlushDecision::RequireUserConfirm { count }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn acquire_flush_batch(
        &mut self,
        owner_tab_id: &str,
        account: &AccountKey,
        map_id_filter: Option<i32>,
        max_batch: usize,
        allow_confirmed_large: bool,
        now_ms: u64,
    ) -> CoreResult<Option<FlushBatch>> {
        let clean_tab = validate_tab_id(owner_tab_id)?;
        account.validate()?;
        self.expire_stale_lease(now_ms);

        match self.evaluate_flush_policy(account) {
            FlushDecision::NothingToFlush => return Ok(None),
            FlushDecision::BlockedAccountMismatch { .. } => {
                return Err(CoreError::Sync("account_mismatch".into()));
            }
            FlushDecision::RequireUserConfirm { .. } if !allow_confirmed_large => {
                return Err(CoreError::Sync("confirmation_required".into()));
            }
            _ => {}
        }

        if let Some(ref lease) = self.active_lease
            && lease.owner_tab_id != clean_tab
        {
            return Ok(None);
        }
        if self.active_lease.is_some() {
            return Ok(None);
        }

        let batch_cap = max_batch.clamp(1, MAX_FLUSH_BATCH_SIZE);
        let first_idx = self.ops.iter().position(|op| {
            &op.account == account
                && map_id_filter.is_none_or(|m| op.map_id == m)
                && matches!(op.status, OpStatus::Queued | OpStatus::FailedRetryable { .. })
        });
        let Some(first_idx) = first_idx else {
            return Ok(None);
        };
        let target_map_id = self.ops[first_idx].map_id;
        let target_action = self.ops[first_idx].action;

        let lease_id = format!("lease-{now_ms}-{}", self.lease_seq);
        self.lease_seq = self.lease_seq.saturating_add(1);
        let expires_at_ms = now_ms.saturating_add(FLUSH_LEASE_TTL_MS);

        let mut op_ids = Vec::new();
        let mut pin_ids = Vec::new();
        let mut seen_pins = BTreeSet::new();
        let mut blocked_pins: HashSet<String> = HashSet::new();
        for op in &mut self.ops {
            if &op.account != account || op.map_id != target_map_id {
                continue;
            }
            let eligible = op.action == target_action
                && matches!(op.status, OpStatus::Queued | OpStatus::FailedRetryable { .. });
            if !eligible {
                // Preserve strict per-pin causal ordering: never lease a later op for a pin
                // while an earlier op for that same pin (opposite action or already InFlight)
                // has not been acknowledged yet.
                blocked_pins.insert(op.pin_id.clone());
                continue;
            }
            if blocked_pins.contains(&op.pin_id) {
                continue;
            }
            if op_ids.len() >= batch_cap {
                break;
            }
            // Do not send the same pin twice in one batch.
            if !seen_pins.insert(op.pin_id.clone()) {
                continue;
            }
            let prev_attempts = match op.status {
                OpStatus::FailedRetryable { attempts, .. } => attempts,
                _ => 0,
            };
            op.status = OpStatus::InFlight {
                lease_id: lease_id.clone(),
                leased_until_ms: expires_at_ms,
                prev_attempts,
            };
            op_ids.push(op.op_id);
            pin_ids.push(op.pin_id.clone());
        }

        if op_ids.is_empty() {
            return Ok(None);
        }
        self.active_lease = Some(ActiveFlushLease {
            lease_id: lease_id.clone(),
            owner_tab_id: clean_tab.clone(),
            account: account.clone(),
            op_ids: op_ids.clone(),
            expires_at_ms,
        });
        Ok(Some(FlushBatch {
            lease_id,
            owner_tab_id: clean_tab,
            account: account.clone(),
            map_id: target_map_id,
            action: target_action,
            op_ids,
            pin_ids,
            expires_at_ms,
        }))
    }

    pub fn ack_flush_batch(
        &mut self,
        lease_id: &str,
        owner_tab_id: &str,
        acked_op_ids: &[u64],
        failed_op_ids: &[(u64, String)],
        now_ms: u64,
    ) -> CoreResult<AckOutcome> {
        let clean_tab = validate_tab_id(owner_tab_id)?;
        let Some(ref active) = self.active_lease else {
            return Err(CoreError::Sync("no_active_lease".into()));
        };
        if active.lease_id != lease_id || active.owner_tab_id != clean_tab {
            return Err(CoreError::Sync("lease_owner_mismatch".into()));
        }
        let leased_set: BTreeSet<u64> = active.op_ids.iter().copied().collect();
        let lease_account = active.account.clone();

        let acked_set: BTreeSet<u64> = acked_op_ids
            .iter()
            .copied()
            .filter(|id| leased_set.contains(id))
            .collect();
        let mut fail_map: HashMap<u64, String> = HashMap::new();
        for (id, code) in failed_op_ids {
            if leased_set.contains(id) && !acked_set.contains(id) {
                fail_map.insert(*id, sanitize_error_code(code));
            }
        }

        let mut invalidated_maps = BTreeSet::new();
        let mut acked_count = 0usize;
        let mut failed_count = 0usize;
        let mut last_err_seen: Option<String> = None;

        let lease_key = lease_account.storage_key();
        let mut remaining_ops = Vec::with_capacity(self.ops.len());
        for mut op in self.ops.drain(..) {
            if acked_set.contains(&op.op_id) {
                // Only update an already-ingested map baseline; never synthesize a partial
                // 1-pin baseline for a sub-map that has not received a full web snapshot yet.
                if let Some(baseline) = self.baselines.get_mut(&lease_key)
                    && let Some(map_set) = baseline.marked_by_map.get_mut(&op.map_id)
                {
                    match op.action {
                        PinOpAction::Mark => {
                            map_set.insert(op.pin_id);
                        }
                        PinOpAction::Unmark => {
                            map_set.remove(&op.pin_id);
                        }
                    }
                }
                invalidated_maps.insert(op.map_id);
                acked_count += 1;
                continue;
            }
            if let Some(code) = fail_map.get(&op.op_id) {
                let prev_attempts = match op.status {
                    OpStatus::FailedRetryable { attempts, .. } => attempts,
                    OpStatus::InFlight { prev_attempts, .. } => prev_attempts,
                    _ => 0,
                };
                op.status = OpStatus::FailedRetryable {
                    attempts: prev_attempts.saturating_add(1),
                    last_error_code: code.clone(),
                };
                last_err_seen = Some(code.clone());
                failed_count += 1;
            } else if let OpStatus::InFlight {
                lease_id: ref lid,
                prev_attempts,
                ..
            } = op.status
                && lid == lease_id
            {
                // Unmentioned leased ops safely return to Queued (or FailedRetryable preserving
                // prior attempt count) so nothing is lost on partial ack.
                op.status = if prev_attempts > 0 {
                    OpStatus::FailedRetryable {
                        attempts: prev_attempts,
                        last_error_code: "requeued".to_owned(),
                    }
                } else {
                    OpStatus::Queued
                };
            }
            remaining_ops.push(op);
        }
        self.ops = remaining_ops;

        if let Some(baseline) = self.baselines.get_mut(&lease_key) {
            if acked_count > 0 {
                baseline.last_flush_at_ms = Some(now_ms);
            }
            if let Some(ref code) = last_err_seen {
                baseline.last_sync_error_code = Some(code.clone());
            } else if acked_count > 0 && failed_count == 0 {
                baseline.last_sync_error_code = None;
            }
        }
        if let Some(code) = last_err_seen {
            self.last_error_code = Some(code);
        } else if acked_count > 0 && failed_count == 0 {
            self.last_error_code = None;
        }
        self.active_lease = None;
        for mid in invalidated_maps {
            self.invalidate_cache(&lease_account, mid);
        }
        let remaining_pending_ops = self.pending_ops_for_account(&lease_account);
        Ok(AckOutcome {
            acked_count,
            failed_count,
            remaining_pending_ops,
        })
    }

    fn backup_path(path: &Path) -> PathBuf {
        let mut s = path.as_os_str().to_os_string();
        s.push(".bak");
        PathBuf::from(s)
    }

    pub fn serialize_disk_bytes(&self) -> CoreResult<Vec<u8>> {
        let ops: Vec<JournalOp> = self
            .ops
            .iter()
            .cloned()
            .map(|mut op| {
                if let OpStatus::InFlight { prev_attempts, .. } = op.status {
                    op.status = if prev_attempts > 0 {
                        OpStatus::FailedRetryable {
                            attempts: prev_attempts,
                            last_error_code: "requeued".to_owned(),
                        }
                    } else {
                        OpStatus::Queued
                    };
                }
                op
            })
            .collect();
        let disk = SyncJournalDisk {
            schema_version: SYNC_JOURNAL_SCHEMA_VERSION,
            active_account: self.active_account.clone(),
            next_op_id: self.next_op_id,
            baselines: self.baselines.values().cloned().collect(),
            ops,
        };
        let encoded = serde_json::to_vec(&disk)?;
        if encoded.len() > MAX_JOURNAL_FILE_BYTES {
            return Err(CoreError::InvalidData(format!(
                "serialized sync journal exceeds size cap {MAX_JOURNAL_FILE_BYTES}"
            )));
        }
        Ok(encoded)
    }

    pub fn write_serialized_atomic(path: &Path, encoded: &[u8], write_backup: bool) -> CoreResult<()> {
        if write_backup && path.is_file() {
            let bak = Self::backup_path(path);
            let _ = atomic_io::copy_file_no_follow(path, &bak);
        }
        atomic_io::write_bytes_atomic(path, encoded)
    }

    pub fn save_atomic(&self, path: &Path) -> CoreResult<()> {
        let encoded = self.serialize_disk_bytes()?;
        Self::write_serialized_atomic(path, &encoded, true)
    }

    fn from_disk(disk: SyncJournalDisk) -> CoreResult<Self> {
        if disk.schema_version != SYNC_JOURNAL_SCHEMA_VERSION {
            return Err(CoreError::InvalidData(format!(
                "unsupported sync journal schema {}",
                disk.schema_version
            )));
        }
        disk.active_account.validate()?;
        if disk.baselines.len() > MAX_ACCOUNTS {
            return Err(CoreError::InvalidData("too many stored accounts".into()));
        }
        if disk.ops.len() > MAX_JOURNAL_OPS {
            return Err(CoreError::InvalidData("too many journal ops".into()));
        }
        let mut baselines = BTreeMap::new();
        for mut b in disk.baselines {
            b.account.validate()?;
            for (&mid, ids) in &b.marked_by_map {
                if mid <= 0 || ids.len() > MAX_SNAPSHOT_IDS_PER_MAP {
                    return Err(CoreError::InvalidData("invalid baseline map entry".into()));
                }
                for pid in ids {
                    let _ = Self::validate_pin_id_for_provider(b.account.provider, pid)?;
                }
            }
            if let Some(ref code) = b.last_sync_error_code {
                b.last_sync_error_code = Some(sanitize_error_code(code));
            }
            baselines.insert(b.account.storage_key(), b);
        }
        let mut max_op_id = 0u64;
        let mut ops = Vec::with_capacity(disk.ops.len());
        for mut op in disk.ops {
            op.account.validate()?;
            if op.map_id <= 0 {
                return Err(CoreError::InvalidData("invalid journal op map_id".into()));
            }
            op.pin_id = Self::validate_pin_id_for_provider(op.account.provider, &op.pin_id)?;
            if let OpStatus::InFlight { prev_attempts, .. } = op.status {
                op.status = if prev_attempts > 0 {
                    OpStatus::FailedRetryable {
                        attempts: prev_attempts,
                        last_error_code: "requeued".to_owned(),
                    }
                } else {
                    OpStatus::Queued
                };
            }
            max_op_id = max_op_id.max(op.op_id);
            ops.push(op);
        }
        let next_op_id = disk.next_op_id.max(max_op_id.saturating_add(1));
        Ok(Self {
            active_account: disk.active_account,
            next_op_id,
            lease_seq: 1,
            baselines,
            ops,
            active_lease: None,
            effective_cache: HashMap::new(),
            conflict_count: 0,
            last_error_code: None,
        })
    }

    fn load_single_file(path: &Path) -> CoreResult<Self> {
        let raw = atomic_io::read_to_string_no_follow_bounded(path, MAX_JOURNAL_FILE_BYTES)?;
        let disk: SyncJournalDisk = serde_json::from_str(&raw)?;
        Self::from_disk(disk)
    }

    pub fn load_with_backup(path: &Path) -> CoreResult<(Self, JournalLoadSource)> {
        if std::fs::symlink_metadata(path).is_err() {
            let bak = Self::backup_path(path);
            if std::fs::symlink_metadata(&bak).is_ok()
                && let Ok(recovered) = Self::load_single_file(&bak)
            {
                return Ok((recovered, JournalLoadSource::BackupRecovered));
            }
            return Ok((Self::new(), JournalLoadSource::Fresh));
        }
        match Self::load_single_file(path) {
            Ok(store) => Ok((store, JournalLoadSource::Primary)),
            Err(primary_err) => {
                let bak = Self::backup_path(path);
                if std::fs::symlink_metadata(&bak).is_ok()
                    && let Ok(recovered) = Self::load_single_file(&bak)
                {
                    return Ok((recovered, JournalLoadSource::BackupRecovered));
                }
                Err(primary_err)
            }
        }
    }

    /// Strictly PII-free summary for `03_report.json` (`schema_version: 3`) and `GET /local_sync`.
    pub fn diagnostics_summary(&self, now_ms: u64) -> Value {
        let active_baseline = self.baselines.get(&self.active_account.storage_key());
        let snapshot_age_sec = active_baseline.map(|b| now_ms.saturating_sub(b.snapshot_at_ms) / 1000);
        let baseline_counts: BTreeMap<i32, usize> = active_baseline
            .map(|b| {
                b.marked_by_map
                    .iter()
                    .map(|(&mid, set)| (mid, set.len()))
                    .collect()
            })
            .unwrap_or_default();
        let in_flight = self
            .ops
            .iter()
            .filter(|op| matches!(op.status, OpStatus::InFlight { .. }))
            .count();
        let retryable = self
            .ops
            .iter()
            .filter(|op| matches!(op.status, OpStatus::FailedRetryable { .. }))
            .count();
        json!({
            "active_provider": self.active_account.provider.as_str(),
            "account_hash_present": !self.active_account.is_local(),
            "pending_ops": self.ops.len(),
            "in_flight_ops": in_flight,
            "retryable_ops": retryable,
            "conflicts": self.conflict_count,
            "snapshot_age_sec": snapshot_age_sec,
            "baseline_counts_by_map": baseline_counts,
            "flush_lease_active": self.active_lease.is_some(),
            "last_sync_error_code": self.last_error_code,
            "flush_policy": self.evaluate_flush_policy(&self.active_account),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gh_core_journal_{label}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hoyo_acct(suffix: &str) -> AccountKey {
        AccountKey::new(SyncProvider::Hoyolab, &format!("hoyolab:{suffix}")).unwrap()
    }

    #[test]
    fn account_key_rejects_raw_uid_cookies_and_bad_prefixes() {
        assert!(AccountKey::new(SyncProvider::Hoyolab, "123456789").is_err());
        assert!(AccountKey::new(SyncProvider::Hoyolab, "ltoken_v2=secret").is_err());
        assert!(AccountKey::new(SyncProvider::Hoyolab, "local").is_err());
        assert!(AccountKey::new(SyncProvider::Hoyolab, "appsample:0123456789abcdef").is_err());
        assert!(AccountKey::new(SyncProvider::Hoyolab, "hoyolab:0123456789ABCDEF").is_err());
        assert!(AccountKey::new(SyncProvider::Offline, "local").is_ok());
        assert!(AccountKey::new(SyncProvider::Kongying, "local").is_ok());
        assert!(AccountKey::new(SyncProvider::Hoyolab, "hoyolab:0123456789abcdef").is_ok());
    }

    #[test]
    fn stale_snapshot_never_erases_fresh_mark_and_idempotently_prunes_synced_ops() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, ["100".into()].into_iter().collect(), true, 1000)
            .unwrap();
        j.record_local_op(2, "200", PinOpAction::Mark, 1100).unwrap();
        j.record_local_op(2, "300", PinOpAction::Mark, 1200).unwrap();

        // Stale snapshot has 100 and 200 (already on cloud), missing 300.
        let out = j
            .ingest_web_snapshot(
                a.clone(),
                2,
                ["100".into(), "200".into()].into_iter().collect(),
                true,
                2000,
            )
            .unwrap();
        assert!(!out.account_mismatch);
        assert_eq!(out.pruned_ops, 1);
        assert_eq!(out.retained_pending_ops, 1);
        assert!(j.is_effectively_marked(2, "300"));
        assert!(j.is_effectively_marked(2, "200"));
    }

    #[test]
    fn fail_closed_rejects_logged_out_snapshot() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, ["100".into()].into_iter().collect(), true, 1000)
            .unwrap();
        assert!(
            j.ingest_web_snapshot(a.clone(), 2, BTreeSet::new(), false, 2000)
                .is_err()
        );
        assert!(j.is_effectively_marked(2, "100"));
    }

    #[test]
    fn account_mismatch_blocks_flush_and_preserves_pending_ops() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        let b = hoyo_acct("fedcba9876543210");
        j.ingest_web_snapshot(a.clone(), 2, BTreeSet::new(), true, 1000)
            .unwrap();
        j.record_local_op(2, "501", PinOpAction::Mark, 1100).unwrap();

        let out = j
            .ingest_web_snapshot(b.clone(), 2, BTreeSet::new(), true, 2000)
            .unwrap();
        assert!(out.account_mismatch);
        assert_eq!(j.active_account(), &a);
        assert_eq!(j.pending_ops_count(), 1);
        assert!(j.acquire_flush_batch("tab-1", &b, None, 50, false, 2100).is_err());
    }

    #[test]
    fn undo_cancels_queued_mark_or_queues_cloud_unmark() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, ["100".into()].into_iter().collect(), true, 1000)
            .unwrap();

        let o1 = j.record_local_op(2, "200", PinOpAction::Mark, 1100).unwrap();
        assert!(matches!(o1, LocalOpOutcome::Queued { .. }));
        let o2 = j.record_local_op(2, "200", PinOpAction::Unmark, 1200).unwrap();
        assert!(matches!(o2, LocalOpOutcome::CancelledPending { .. }));
        assert_eq!(j.pending_ops_count(), 0);
        assert!(!j.is_effectively_marked(2, "200"));

        let o3 = j.record_local_op(2, "100", PinOpAction::Unmark, 1300).unwrap();
        assert!(matches!(o3, LocalOpOutcome::Queued { .. }));
        assert!(!j.is_effectively_marked(2, "100"));
    }

    #[test]
    fn concurrent_tab_lease_partial_ack_and_expiry_recovery() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, BTreeSet::new(), true, 1000)
            .unwrap();
        j.record_local_op(2, "10", PinOpAction::Mark, 1001).unwrap();
        j.record_local_op(2, "20", PinOpAction::Mark, 1002).unwrap();

        let batch = j
            .acquire_flush_batch("tab-owner", &a, None, 50, false, 2000)
            .unwrap()
            .expect("batch");
        // Concurrent second tab gets None.
        assert!(
            j.acquire_flush_batch("tab-other", &a, None, 50, false, 2100)
                .unwrap()
                .is_none()
        );
        // Rogue tab ack rejected.
        assert!(
            j.ack_flush_batch(&batch.lease_id, "tab-other", &batch.op_ids, &[], 2200)
                .is_err()
        );
        // Partial ack: op 0 succeeded, op 1 failed.
        let ack = j
            .ack_flush_batch(
                &batch.lease_id,
                "tab-owner",
                &[batch.op_ids[0]],
                &[(batch.op_ids[1], "http_500".into())],
                2300,
            )
            .unwrap();
        assert_eq!(ack.acked_count, 1);
        assert_eq!(ack.failed_count, 1);
        assert_eq!(ack.remaining_pending_ops, 1);

        // Next lease expires without ack -> re-queued cleanly.
        let b2 = j
            .acquire_flush_batch("tab-owner", &a, None, 50, false, 3000)
            .unwrap()
            .expect("retry batch");
        assert_eq!(b2.pin_ids, vec!["20".to_owned()]);
        let b3 = j
            .acquire_flush_batch("tab-other", &a, None, 50, false, 3000 + FLUSH_LEASE_TTL_MS + 1)
            .unwrap()
            .expect("re-acquired after expiry");
        assert_eq!(b3.pin_ids, vec!["20".to_owned()]);
    }

    #[test]
    fn auto_flush_threshold_50_vs_51() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, BTreeSet::new(), true, 1000)
            .unwrap();
        for i in 1..=50 {
            j.record_local_op(2, &i.to_string(), PinOpAction::Mark, 1000 + i)
                .unwrap();
        }
        assert_eq!(
            j.evaluate_flush_policy(&a),
            FlushDecision::AutoFlush { count: 50 }
        );
        j.record_local_op(2, "51", PinOpAction::Mark, 1051).unwrap();
        assert_eq!(
            j.evaluate_flush_policy(&a),
            FlushDecision::RequireUserConfirm { count: 51 }
        );
        assert!(j.acquire_flush_batch("tab-1", &a, None, 50, false, 2000).is_err());
        assert!(
            j.acquire_flush_batch("tab-1", &a, None, 50, true, 2000)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn backup_recovery_and_inflight_downgrade() {
        let dir = temp_dir("bak");
        let path = dir.join("sync_journal.json");
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, BTreeSet::new(), true, 1000)
            .unwrap();
        j.record_local_op(2, "777", PinOpAction::Mark, 1010).unwrap();
        j.save_atomic(&path).unwrap();
        // Put op in-flight, save again so .bak has the valid first save.
        let _ = j.acquire_flush_batch("tab-1", &a, None, 50, false, 1020).unwrap();
        j.save_atomic(&path).unwrap();

        let (reloaded, src) = SyncJournalStore::load_with_backup(&path).unwrap();
        assert_eq!(src, JournalLoadSource::Primary);
        assert_eq!(reloaded.pending_ops_count(), 1);
        assert!(matches!(reloaded.ops[0].status, OpStatus::Queued));

        // Corrupt primary -> recovers from .bak.
        std::fs::write(&path, b"{not valid json").unwrap();
        let (rec, rec_src) = SyncJournalStore::load_with_backup(&path).unwrap();
        assert_eq!(rec_src, JournalLoadSource::BackupRecovered);
        assert_eq!(rec.pending_ops_count(), 1);

        let diag = rec.diagnostics_summary(5000);
        let diag_str = diag.to_string();
        assert!(!diag_str.contains("0123456789abcdef"));
        assert!(!diag_str.contains("777"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_namespace_enforced_across_ingest_override_disk_and_num_set() {
        let mut j = SyncJournalStore::new();
        let ky = AccountKey::new(SyncProvider::Kongying, "local").unwrap();
        let app_s =
            AccountKey::new(SyncProvider::Appsample, "appsample:0123456789abcdef").unwrap();
        let hoyo = hoyo_acct("0123456789abcdef");

        // Reject cross-provider IDs on ingest_web_snapshot.
        assert!(
            j.ingest_web_snapshot(ky.clone(), 2, ["12345".into()].into_iter().collect(), true, 1000)
                .is_err()
        );
        assert!(
            j.ingest_web_snapshot(
                app_s.clone(),
                2,
                ["kongying:123".into()].into_iter().collect(),
                true,
                1000
            )
            .is_err()
        );
        assert!(
            j.ingest_web_snapshot(
                hoyo.clone(),
                2,
                ["appsample:123".into()].into_iter().collect(),
                true,
                1000
            )
            .is_err()
        );

        // Valid Kongying ingest succeeds, override ignores foreign pin_ids, num_set stays empty for foreign providers.
        j.ingest_web_snapshot(
            ky.clone(),
            2,
            ["kongying:101".into()].into_iter().collect(),
            true,
            1000,
        )
        .unwrap();
        j.apply_live_baseline_override(2, "99999", true);
        assert!(!j.is_effectively_marked(2, "99999"));
        let (_, num_set) = j.effective_marked_arcs(&ky, 2);
        assert!(num_set.is_empty(), "foreign provider num_set must remain empty");

        // from_disk rejects mismatched baseline pin_id namespaces.
        let bad_disk = SyncJournalDisk {
            schema_version: SYNC_JOURNAL_SCHEMA_VERSION,
            active_account: ky.clone(),
            next_op_id: 1,
            baselines: vec![ProviderBaseline {
                account: ky,
                marked_by_map: [(2, ["99999".into()].into_iter().collect())]
                    .into_iter()
                    .collect(),
                snapshot_at_ms: 1000,
                last_flush_at_ms: None,
                last_sync_error_code: None,
            }],
            ops: Vec::new(),
        };
        assert!(SyncJournalStore::from_disk(bad_disk).is_err());
    }

    #[test]
    fn offline_local_ops_require_explicit_adoption_and_never_mix_silently() {
        let mut j = SyncJournalStore::new();
        let offline = AccountKey::offline_local();
        let hoyo = AccountKey::new(SyncProvider::Hoyolab, "hoyolab:1111111111111111").unwrap();
        let hoyo_other = AccountKey::new(SyncProvider::Hoyolab, "hoyolab:2222222222222222").unwrap();

        // Mark two numeric pins and one foreign-namespace pin while offline.
        j.record_local_op_for_account(&offline, 2, "101", PinOpAction::Mark, 100)
            .unwrap();
        j.record_local_op_for_account(&offline, 2, "102", PinOpAction::Mark, 101)
            .unwrap();
        j.record_local_op_for_account(&offline, 2, "appsample:55", PinOpAction::Mark, 102)
            .unwrap();

        // First cloud login snapshot already has 101 marked: only 102 is adoptable (appsample:55 skipped).
        let out = j
            .ingest_web_snapshot(hoyo.clone(), 2, ["101".into()].into_iter().collect(), true, 200)
            .unwrap();
        assert_eq!(out.offline_pending_ops, 1);
        assert_eq!(out.flush_decision, FlushDecision::ConfirmAdoptOffline { count: 1 });
        assert_eq!(j.pending_ops_for_account(&hoyo), 0, "must never auto-queue offline marks");

        // Wrong account cannot adopt into active account.
        assert!(j.adopt_offline_ops_into(&hoyo_other, 210).is_err());

        // Explicit adoption queues 102 for hoyo, removes 101+102 from offline, leaves appsample:55 untouched.
        let adopted = j.adopt_offline_ops_into(&hoyo, 220).unwrap();
        assert_eq!(adopted, 1);
        assert_eq!(j.pending_ops_for_account(&hoyo), 1);
        assert_eq!(j.count_adoptable_offline_marks(&hoyo), 0);
        assert!(j.baselines.get(&offline.storage_key()).unwrap().marked_by_map[&2].contains("appsample:55"));

        // Discard clears remaining offline marks cleanly.
        let discarded = j.discard_offline_ops();
        assert_eq!(discarded, 1);
        assert!(!j.baselines.contains_key(&offline.storage_key()));
    }

    #[test]
    fn miyoushe_account_isolates_from_hoyolab_and_adopts_offline_numeric_marks() {
        let mut j = SyncJournalStore::new();
        let offline = AccountKey::offline_local();
        let hoyo = AccountKey::new(SyncProvider::Hoyolab, "hoyolab:1111111111111111").unwrap();
        let mhy = AccountKey::new(SyncProvider::Miyoushe, "miyoushe:1111111111111111").unwrap();

        assert!(AccountKey::new(SyncProvider::Miyoushe, "local").is_err());
        assert!(AccountKey::new(SyncProvider::Miyoushe, "hoyolab:1111111111111111").is_err());
        assert!(j.record_local_op_for_account(&mhy, 2, "appsample:9", PinOpAction::Mark, 10).is_err());

        j.record_local_op_for_account(&offline, 2, "501", PinOpAction::Mark, 100)
            .unwrap();
        let out = j
            .ingest_web_snapshot(mhy.clone(), 2, ["101".into()].into_iter().collect(), true, 200)
            .unwrap();
        assert_eq!(out.flush_decision, FlushDecision::ConfirmAdoptOffline { count: 1 });
        assert_eq!(j.adopt_offline_ops_into(&mhy, 210).unwrap(), 1);
        assert_eq!(j.pending_ops_for_account(&mhy), 1);
        assert_eq!(j.pending_ops_for_account(&hoyo), 0);
        assert!(j.effective_marked_set(&mhy, 2).contains("501"));
        assert!(!j.effective_marked_set(&hoyo, 2).contains("501"));
    }

    #[test]
    fn acquire_flush_batch_enforces_strict_per_pin_causal_order() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, ["10".into()].into_iter().collect(), true, 1000)
            .unwrap();
        // Queue op1: Mark pin 20 (sets target_action = Mark), op2: Unmark pin 10,
        // and a later op3: Mark pin 10 (e.g. queued while op2 was previously in-flight).
        j.record_local_op(2, "20", PinOpAction::Mark, 1001).unwrap();
        j.ops.push(JournalOp {
            op_id: 2,
            account: a.clone(),
            map_id: 2,
            pin_id: "10".to_owned(),
            action: PinOpAction::Unmark,
            created_at_ms: 1002,
            status: OpStatus::Queued,
        });
        j.ops.push(JournalOp {
            op_id: 3,
            account: a.clone(),
            map_id: 2,
            pin_id: "10".to_owned(),
            action: PinOpAction::Mark,
            created_at_ms: 1003,
            status: OpStatus::Queued,
        });
        j.next_op_id = 4;

        // First Mark batch must lease ONLY pin 20 and skip pin 10's later Mark because pin 10
        // has an earlier Unmark op pending.
        let b1 = j
            .acquire_flush_batch("tab-1", &a, None, 50, false, 2000)
            .unwrap()
            .expect("batch 1");
        assert_eq!(b1.action, PinOpAction::Mark);
        assert_eq!(b1.pin_ids, vec!["20".to_owned()]);
        j.ack_flush_batch(&b1.lease_id, "tab-1", &b1.op_ids, &[], 2100)
            .unwrap();

        // Next batch must lease pin 10's Unmark before its later Mark.
        let b2 = j
            .acquire_flush_batch("tab-1", &a, None, 50, false, 2200)
            .unwrap()
            .expect("batch 2");
        assert_eq!(b2.action, PinOpAction::Unmark);
        assert_eq!(b2.pin_ids, vec!["10".to_owned()]);
        assert_eq!(b2.op_ids, vec![2]);
        j.ack_flush_batch(&b2.lease_id, "tab-1", &b2.op_ids, &[], 2300)
            .unwrap();

        // Finally, pin 10's Mark is eligible and flushed.
        let b3 = j
            .acquire_flush_batch("tab-1", &a, None, 50, false, 2400)
            .unwrap()
            .expect("batch 3");
        assert_eq!(b3.action, PinOpAction::Mark);
        assert_eq!(b3.pin_ids, vec!["10".to_owned()]);
        assert_eq!(b3.op_ids, vec![3]);
    }

    #[test]
    fn retry_attempts_preserved_across_inflight_ack_and_lease_expiry() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, BTreeSet::new(), true, 1000)
            .unwrap();
        j.record_local_op(2, "99", PinOpAction::Mark, 1001).unwrap();

        // Attempt 1 fails -> attempts == 1.
        let b1 = j
            .acquire_flush_batch("tab-1", &a, None, 50, false, 2000)
            .unwrap()
            .expect("b1");
        j.ack_flush_batch(
            &b1.lease_id,
            "tab-1",
            &[],
            &[(b1.op_ids[0], "http_502".into())],
            2100,
        )
        .unwrap();
        assert!(matches!(
            j.ops[0].status,
            OpStatus::FailedRetryable { attempts: 1, .. }
        ));

        // Attempt 2 is leased -> prev_attempts == 1, then lease expires -> attempts stays 1.
        let _b2 = j
            .acquire_flush_batch("tab-1", &a, None, 50, false, 3000)
            .unwrap()
            .expect("b2");
        assert!(matches!(
            j.ops[0].status,
            OpStatus::InFlight {
                prev_attempts: 1,
                ..
            }
        ));
        let b3 = j
            .acquire_flush_batch(
                "tab-2",
                &a,
                None,
                50,
                false,
                3000 + FLUSH_LEASE_TTL_MS + 10,
            )
            .unwrap()
            .expect("b3 after expiry");
        assert!(matches!(
            j.ops[0].status,
            OpStatus::InFlight {
                prev_attempts: 1,
                ..
            }
        ));

        // Failing again increments attempts to 2 (not reset to 1).
        j.ack_flush_batch(
            &b3.lease_id,
            "tab-2",
            &[],
            &[(b3.op_ids[0], "http_503".into())],
            4000 + FLUSH_LEASE_TTL_MS,
        )
        .unwrap();
        assert!(matches!(
            j.ops[0].status,
            OpStatus::FailedRetryable { attempts: 2, .. }
        ));

        // Partial ack omitting op preserves attempts == 2.
        let b4 = j
            .acquire_flush_batch("tab-2", &a, None, 50, false, 5000 + FLUSH_LEASE_TTL_MS)
            .unwrap()
            .expect("b4");
        j.ack_flush_batch(&b4.lease_id, "tab-2", &[], &[], 5100 + FLUSH_LEASE_TTL_MS)
            .unwrap();
        assert!(matches!(
            j.ops[0].status,
            OpStatus::FailedRetryable { attempts: 2, .. }
        ));
    }

    #[test]
    fn live_override_and_ack_never_synthesize_partial_submap_baseline() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        // Only map 2 has a full baseline; map 7 (Enkanomiya) has never been snapshotted.
        j.ingest_web_snapshot(a.clone(), 2, ["100".into()].into_iter().collect(), true, 1000)
            .unwrap();
        assert!(j.has_baseline_for(&a, 2));
        assert!(!j.has_baseline_for(&a, 7));

        // Live override on unsynced map 7 must NOT create a 1-pin baseline for map 7.
        j.apply_live_baseline_override(7, "7001", true);
        assert!(
            !j.has_baseline_for(&a, 7),
            "apply_live_baseline_override must not synthesize partial baseline on unsynced submap"
        );

        // Flushing an offline op on unsynced map 7 must NOT synthesize a baseline either.
        j.record_local_op(7, "7002", PinOpAction::Mark, 1100).unwrap();
        let batch = j
            .acquire_flush_batch("tab-1", &a, Some(7), 50, false, 1200)
            .unwrap()
            .expect("batch");
        let ack = j
            .ack_flush_batch(&batch.lease_id, "tab-1", &batch.op_ids, &[], 1300)
            .unwrap();
        assert_eq!(ack.acked_count, 1);
        assert!(
            !j.has_baseline_for(&a, 7),
            "ack_flush_batch must not synthesize partial baseline on unsynced submap"
        );

        // Existing baseline on map 2 IS updated normally.
        j.apply_live_baseline_override(2, "101", true);
        assert!(j.is_effectively_marked(2, "101"));
    }

    #[test]
    fn live_override_prunes_contradicting_queued_ops_but_keeps_inflight() {
        let mut j = SyncJournalStore::new();
        let a = hoyo_acct("0123456789abcdef");
        j.ingest_web_snapshot(a.clone(), 2, ["100".into()].into_iter().collect(), true, 1000)
            .unwrap();
        j.record_local_op(2, "200", PinOpAction::Mark, 1100).unwrap();
        j.record_local_op(2, "300", PinOpAction::Mark, 1101).unwrap();
        // Lease pin 200 (keep 300 queued via batch cap = 1).
        let _b = j
            .acquire_flush_batch("tab-1", &a, Some(2), 1, false, 1200)
            .unwrap()
            .expect("batch");

        // Live unmark of queued pin 300 drops its queued Mark op; live unmark of in-flight 200 keeps op.
        j.apply_live_baseline_override(2, "300", false);
        j.apply_live_baseline_override(2, "200", false);
        assert!(
            !j.ops.iter().any(|op| op.pin_id == "300"),
            "queued contradicting op must be pruned"
        );
        assert!(
            j.ops.iter().any(|op| op.pin_id == "200"),
            "in-flight leased op must remain until acked"
        );
        assert!(!j.is_effectively_marked(2, "300"));
    }

    #[test]
    fn discard_offline_ops_for_provider_preserves_other_providers() {
        let mut j = SyncJournalStore::new();
        let offline = AccountKey::offline_local();
        j.record_local_op_for_account(&offline, 2, "101", PinOpAction::Mark, 100)
            .unwrap();
        j.record_local_op_for_account(&offline, 2, "appsample:55", PinOpAction::Mark, 101)
            .unwrap();
        j.record_local_op_for_account(&offline, 2, "kongying:77", PinOpAction::Mark, 102)
            .unwrap();

        let removed_hoyo = j.discard_offline_ops_for_provider(Some(SyncProvider::Hoyolab));
        assert_eq!(removed_hoyo, 1);
        assert!(!j.is_effectively_marked_for(&offline, 2, "101"));
        assert!(j.is_effectively_marked_for(&offline, 2, "appsample:55"));
        assert!(j.is_effectively_marked_for(&offline, 2, "kongying:77"));

        let removed_as = j.discard_offline_ops_for_provider(Some(SyncProvider::Appsample));
        assert_eq!(removed_as, 1);
        assert!(!j.is_effectively_marked_for(&offline, 2, "appsample:55"));
        assert!(j.is_effectively_marked_for(&offline, 2, "kongying:77"));
    }
}
