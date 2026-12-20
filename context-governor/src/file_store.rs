//! Receipt persistence, lookup, retention and locking methods on [`FileContextStore`].
//!
//! Moved verbatim from `lib.rs`; the methods stay inherent methods of the same type.

use super::*;

impl FileContextStore {
    pub fn new(root: impl AsRef<std::path::Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
            integrity_key_ring: None,
        }
    }

    /// Return the store root for side-by-side, read-only migration projections.
    pub fn root_path(&self) -> &std::path::Path {
        &self.root
    }

    /// Construct the authoritative V2 store used by a certified runtime.
    /// This is intentionally explicit so legacy V1 inspection cannot be
    /// mistaken for admission of unsigned provenance into exact recovery.
    pub fn with_hmac_key(root: impl AsRef<std::path::Path>, hmac_key: &[u8]) -> Self {
        Self::with_key_ring(root, receipt_index::KeyRing::new(hmac_key.to_vec()))
    }

    pub fn with_key_ring(
        root: impl AsRef<std::path::Path>,
        integrity_key_ring: receipt_index::KeyRing,
    ) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
            integrity_key_ring: Some(integrity_key_ring),
        }
    }

    pub fn requires_verified_integrity(&self) -> bool {
        self.integrity_key_ring.is_some()
    }

    pub fn save(
        &self,
        response: &CompactResponse,
    ) -> Result<std::path::PathBuf, ContextGovernorError> {
        Ok(self.save_with_status(response)?.path)
    }

    pub fn save_with_status(
        &self,
        response: &CompactResponse,
    ) -> Result<FileContextStoreSaveResultV1, ContextGovernorError> {
        self.save_with_status_inner(response, None)
    }

    /// Persist a receipt after applying storage-derived fields, then sign those
    /// final durable fields with the supplied HMAC key.
    pub fn save_with_status_with_hmac_key(
        &self,
        response: &CompactResponse,
        hmac_key: &[u8],
    ) -> Result<FileContextStoreSaveResultV1, ContextGovernorError> {
        self.save_with_status_inner(response, Some(hmac_key))
    }

    fn save_with_status_inner(
        &self,
        response: &CompactResponse,
        hmac_key: Option<&[u8]>,
    ) -> Result<FileContextStoreSaveResultV1, ContextGovernorError> {
        if response.receipt.schema != "ContextCompactionReceiptV1" {
            return Err(ContextGovernorError::UnsupportedReceiptSchema(
                response.receipt.schema.clone(),
            ));
        }
        // Admission is the last safe point before an atomic rename replaces a
        // previously valid receipt. Reject stale hashes, missing exact source,
        // or mismatched fallback identities before creating durable bytes.
        verify_response_integrity(response)?;
        std::fs::create_dir_all(&self.root)?;
        let _lock = self.lock_store()?;
        let path = self.path_for_receipt(&response.receipt.receipt_id)?;
        let tmp_path = self.root.join(format!(
            ".{}.{}.json.tmp",
            response.receipt.receipt_id,
            Uuid::new_v4()
        ));
        let mut persisted = response.clone();
        let exact_recovered = !persisted.exact_store.is_empty();
        persisted.receipt.summary_loss_report.exact_recovery_state = if exact_recovered {
            ExactRecoveryStateV1::Persisted
        } else {
            ExactRecoveryStateV1::Unavailable
        };
        persisted.receipt.recovery_durability = if exact_recovered {
            RecoveryDurabilityV1::Persisted
        } else {
            RecoveryDurabilityV1::Unavailable
        };
        match hmac_key {
            Some(key) => {
                let ring = receipt_index::KeyRing::new(key.to_vec());
                let value = serde_json::to_value(&persisted)?;
                persisted.hmac = Some(ring.sign_json(&value, "hmac")?);
            }
            None if persisted.hmac.is_some() => {
                return Err(ContextGovernorError::SignedReceiptRequiresKey);
            }
            None => {}
        }
        let json = serde_json::to_vec_pretty(&persisted)?;
        let write_result = (|| -> Result<(), ContextGovernorError> {
            let mut temporary = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            temporary.write_all(&json)?;
            temporary.sync_all()?;
            std::fs::rename(&tmp_path, &path)?;
            Self::sync_directory(&self.root)?;
            // The receipt is authoritative and is fsync'd before the derived
            // index transaction. If the process crashes between these steps,
            // the next search reconciles the fingerprint mismatch.
            let fingerprint =
                receipt_index::fingerprint_for_path(&persisted.receipt.receipt_id, &path)?;
            if receipt_index::upsert_if_present(&self.root, &fingerprint, &persisted).is_err() {
                // A derived-index failure must not roll back an already durable
                // receipt. Remove the suspect cache and rebuild lazily.
                let _ = self.invalidate_index();
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        write_result?;
        let verified = self.load(&response.receipt.receipt_id).map(|loaded| {
            loaded.receipt.summary_loss_report.exact_recovery_state
                == persisted.receipt.summary_loss_report.exact_recovery_state
                && loaded.exact_store == persisted.exact_store
        })?;
        Ok(FileContextStoreSaveResultV1 {
            schema: "FileContextStoreSaveResultV1".to_string(),
            receipt_id: response.receipt.receipt_id.clone(),
            path,
            exact_recovery_state: persisted.receipt.summary_loss_report.exact_recovery_state,
            verified,
        })
    }

    fn load_unverified(&self, receipt_id: &str) -> Result<CompactResponse, ContextGovernorError> {
        let path = self.path_for_receipt(receipt_id)?;
        if !path.exists() {
            return Err(ContextGovernorError::ReceiptNotFound(
                receipt_id.to_string(),
            ));
        }
        let json = std::fs::read_to_string(path)?;
        let response: CompactResponse = serde_json::from_str(&json)?;
        if response.receipt.schema != "ContextCompactionReceiptV1" {
            return Err(ContextGovernorError::UnsupportedReceiptSchema(
                response.receipt.schema,
            ));
        }
        Ok(response)
    }

    /// Load an authoritative receipt only when its compacted projection still
    /// matches the receipt-bound BLAKE3 and SHA-256 transcript identities.
    pub fn load(&self, receipt_id: &str) -> Result<CompactResponse, ContextGovernorError> {
        let response = self.load_unverified(receipt_id)?;
        verify_response_integrity(&response)?;
        Ok(response)
    }

    pub fn list_receipts(&self) -> Result<Vec<String>, ContextGovernorError> {
        std::fs::create_dir_all(&self.root)?;
        let _lock = self.lock_store()?;
        Ok(self
            .scan_receipts()?
            .0
            .into_iter()
            .map(|info| info.receipt_id)
            .collect())
    }

    pub fn status(&self) -> Result<FileContextStoreStatusV1, ContextGovernorError> {
        std::fs::create_dir_all(&self.root)?;
        let _lock = self.lock_store()?;
        let (receipts, total_bytes, stale_tmp_files_removed) = self.scan_receipts()?;
        let fingerprints = receipt_index::scan_fingerprints(&self.root)?;
        let index_built = receipt_index::index_is_valid(&self.root, &fingerprints)?;
        Ok(FileContextStoreStatusV1 {
            schema: "FileContextStoreStatusV1".to_string(),
            root: self.root.display().to_string(),
            receipt_count: receipts.len(),
            total_bytes,
            stale_tmp_files_removed,
            index_built,
            // Search is available even before the lazy index exists: the first
            // query builds it, with an exact full-scan fallback for substrings.
            searchable: true,
            last_receipt: receipts.last().map(|info| info.receipt_id.clone()),
        })
    }

    pub fn prune_receipts_keep_last(
        &self,
        keep_last: usize,
    ) -> Result<FileContextStorePruneResultV1, ContextGovernorError> {
        std::fs::create_dir_all(&self.root)?;
        if let Some(ring) = self.integrity_key_ring.as_ref() {
            let fingerprints = receipt_index::scan_fingerprints(&self.root)?;
            receipt_index::ensure_lineage_index(&self.root, &fingerprints, ring)?;
        }
        let _lock = self.lock_store()?;
        let (receipts, _, _) = self.scan_receipts()?;
        let remove_count = receipts.len().saturating_sub(keep_last);
        let protected_ancestors = self.lineage_protected_ancestor_ids()?;
        let protected_receipt_ids = receipts
            .iter()
            .take(remove_count)
            .filter(|info| protected_ancestors.contains(&info.receipt_id))
            .map(|info| info.receipt_id.clone())
            .collect::<Vec<_>>();
        let removed_receipt_ids = receipts
            .iter()
            .take(remove_count)
            .filter(|info| !protected_ancestors.contains(&info.receipt_id))
            .map(|info| info.receipt_id.clone())
            .collect::<Vec<_>>();
        for info in receipts
            .iter()
            .take(remove_count)
            .filter(|info| !protected_ancestors.contains(&info.receipt_id))
        {
            std::fs::remove_file(&info.path)?;
        }
        if !removed_receipt_ids.is_empty() {
            Self::sync_directory(&self.root)?;
        }
        let index_built = match receipt_index::remove_if_present(
            &self.root,
            &removed_receipt_ids,
            self.integrity_key_ring.as_ref(),
        ) {
            Ok(index_built) => index_built,
            Err(_) => {
                let _ = self.invalidate_index();
                false
            }
        };
        let (remaining, total_bytes, _) = self.scan_receipts()?;
        Ok(FileContextStorePruneResultV1 {
            schema: "FileContextStorePruneResultV1".to_string(),
            kept_receipts: remaining.len(),
            removed_receipts: removed_receipt_ids.len(),
            protected_receipt_ids,
            total_bytes,
            index_built,
            last_receipt: remaining.last().map(|info| info.receipt_id.clone()),
        })
    }

    fn scan_receipts(&self) -> Result<(Vec<ReceiptFileInfo>, u64, usize), ContextGovernorError> {
        if !self.root.exists() {
            return Ok((Vec::new(), 0, 0));
        }
        let mut ids = Vec::new();
        let mut total_bytes = 0u64;
        let mut stale_tmp_files_removed = 0usize;
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            // Clean up stale .tmp files from interrupted save() calls
            if path.extension().and_then(|ext| ext.to_str()) == Some("tmp") {
                if std::fs::remove_file(&path).is_ok() {
                    stale_tmp_files_removed += 1;
                }
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if path.file_name().and_then(|name| name.to_str()) == Some(".receipt-index.json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if let Ok(metadata) = entry.metadata() {
                total_bytes = total_bytes.saturating_add(metadata.len());
                let created_utc = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|json| serde_json::from_str::<CompactResponse>(&json).ok())
                    .map(|response| response.receipt.created_utc);
                ids.push(ReceiptFileInfo {
                    receipt_id: stem.to_string(),
                    path,
                    created_utc,
                });
            }
        }
        ids.sort_by(|a, b| {
            a.created_utc
                .cmp(&b.created_utc)
                .then_with(|| a.receipt_id.cmp(&b.receipt_id))
        });
        Ok((ids, total_bytes, stale_tmp_files_removed))
    }

    pub fn expand(
        &self,
        receipt_id: &str,
        item_id: &str,
        max_chars: usize,
    ) -> Result<ContextExpandResult, ContextGovernorError> {
        // Exact recovery deliberately bypasses the projection validator: a
        // damaged summary must not block recovery of separately hash-validated
        // original bytes. It cannot return an approximate replacement because
        // `verified_exact_fallback_item` rejects any source/hash disagreement.
        let response = self.load_unverified(receipt_id)?;
        self.verify_versioned_for_use(
            &VersionedCompactResponse::V1(Box::new(response.clone())),
            false,
            "exact expansion",
        )?;
        verified_exact_fallback_item(&response, item_id)?;
        context_expand(&response, item_id, max_chars)
            .ok_or_else(|| ContextGovernorError::ReceiptNotFound(item_id.to_string()))
    }

    pub fn search(
        &self,
        query: &str,
        top_k: usize,
        scope: SearchScope,
    ) -> Result<Vec<StoredContextSearchHit>, ContextGovernorError> {
        self.require_authority_if_v2_present("receipt search")?;
        if top_k == 0 {
            return Ok(Vec::new());
        }
        std::fs::create_dir_all(&self.root)?;
        let _lock = self.lock_store()?;
        let fingerprints = receipt_index::scan_fingerprints(&self.root)?;
        receipt_index::ensure_index(&self.root, &fingerprints)?;
        let receipt_ids = receipt_index::ordered_receipt_ids(&self.root)?;
        let candidates = receipt_index::candidate_receipts(&self.root, &fingerprints, query)?;
        let candidate_set = candidates.map(|ids| ids.into_iter().collect::<BTreeSet<_>>());

        let mut out = Vec::new();
        for receipt_id in receipt_ids {
            if candidate_set
                .as_ref()
                .is_some_and(|candidates| !candidates.contains(&receipt_id))
            {
                continue;
            }
            let response = self.load_versioned(&receipt_id)?.as_v1_projection();
            for hit in context_search(&response, query, top_k, scope) {
                out.push(StoredContextSearchHit {
                    receipt_id: receipt_id.clone(),
                    hit,
                });
                if out.len() >= top_k {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn path_for_receipt(
        &self,
        receipt_id: &str,
    ) -> Result<std::path::PathBuf, ContextGovernorError> {
        if receipt_id.is_empty()
            || !receipt_id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            return Err(ContextGovernorError::ReceiptNotFound(format!(
                "unsafe receipt id: {receipt_id}"
            )));
        }
        Ok(self.root.join(format!("{receipt_id}.json")))
    }

    pub(crate) fn lock_store(&self) -> Result<rusqlite::Connection, ContextGovernorError> {
        let lock = rusqlite::Connection::open(self.root.join(".receipt-store-lock.sqlite3"))?;
        lock.busy_timeout(std::time::Duration::from_secs(30))?;
        lock.execute_batch(
            "PRAGMA journal_mode=DELETE;
             PRAGMA synchronous=FULL;
             BEGIN EXCLUSIVE;",
        )?;
        Ok(lock)
    }

    pub(crate) fn invalidate_index(&self) -> Result<(), ContextGovernorError> {
        receipt_index::invalidate(&self.root)
    }

    pub(crate) fn sync_directory(path: &std::path::Path) -> Result<(), ContextGovernorError> {
        std::fs::File::open(path)?.sync_all()?;
        Ok(())
    }
}
