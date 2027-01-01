//! Versioned (V1/V2) receipt admission, lineage and append-only persistence methods on [`FileContextStore`].
//!
//! Moved verbatim from `lineage.rs`; the methods stay inherent methods of the same type.

use super::*;

impl FileContextStore {
    /// The sole persisted-receipt admission boundary. Callers must use this
    /// before receipt data can select a parent, contribute lineage, satisfy an
    /// exact expansion, or protect retention. Structural hashes alone detect
    /// corruption; the configured key ring authenticates the durable evidence.
    pub(crate) fn verify_versioned_for_use(
        &self,
        response: &VersionedCompactResponse,
        full_projection: bool,
        operation: &str,
    ) -> Result<(), ContextGovernorError> {
        match (response, &self.integrity_key_ring) {
            (VersionedCompactResponse::V2(_), None) => {
                return Err(ContextGovernorError::ReceiptIntegrityUnavailable {
                    operation: operation.to_string(),
                    reason: "V2 authority requires governed key descriptors".to_string(),
                });
            }
            (VersionedCompactResponse::V2(response), Some(ring)) => {
                verify_v2_authentication(response, ring, full_projection, operation)?;
            }
            (VersionedCompactResponse::V1(response), Some(ring)) => {
                let receipt_id = response.receipt.receipt_id.clone();
                let value = serde_json::to_value(response.as_ref())?;
                if value
                    .get("hmac")
                    .and_then(serde_json::Value::as_str)
                    .is_none()
                {
                    return Err(ContextGovernorError::ReceiptIntegrityMissing {
                        receipt_id,
                        operation: operation.to_string(),
                    });
                }
                if !ring.verify_json(&value, "hmac") {
                    return Err(ContextGovernorError::ReceiptIntegrityFailed {
                        receipt_id,
                        operation: operation.to_string(),
                    });
                }
            }
            (VersionedCompactResponse::V1(_), None) => {}
        }
        verify_versioned(response, full_projection)?;
        Ok(())
    }

    pub(crate) fn verify_versioned_for_use_raw(
        &self,
        response: &VersionedCompactResponse,
        value: &serde_json::Value,
        full_projection: bool,
        operation: &str,
    ) -> Result<(), ContextGovernorError> {
        match (response, &self.integrity_key_ring) {
            (VersionedCompactResponse::V2(_), None) => {
                return Err(ContextGovernorError::ReceiptIntegrityUnavailable {
                    operation: operation.to_string(),
                    reason: "V2 authority requires governed key descriptors".to_string(),
                });
            }
            (VersionedCompactResponse::V2(response), Some(ring)) => {
                verify_v2_authentication_raw(response, value, ring, full_projection, operation)?;
            }
            (VersionedCompactResponse::V1(response), Some(ring)) => {
                let receipt_id = response.receipt.receipt_id.clone();
                if value
                    .get("hmac")
                    .and_then(serde_json::Value::as_str)
                    .is_none()
                {
                    return Err(ContextGovernorError::ReceiptIntegrityMissing {
                        receipt_id,
                        operation: operation.to_string(),
                    });
                }
                if !ring.verify_json(value, "hmac") {
                    return Err(ContextGovernorError::ReceiptIntegrityFailed {
                        receipt_id,
                        operation: operation.to_string(),
                    });
                }
            }
            (VersionedCompactResponse::V1(_), None) => {}
        }
        verify_versioned(response, full_projection)?;
        Ok(())
    }

    fn read_versioned_unverified_with_raw(
        &self,
        receipt_id: &str,
    ) -> Result<(VersionedCompactResponse, serde_json::Value), ContextGovernorError> {
        let path = self.path_for_receipt(receipt_id)?;
        if !path.exists() {
            return Err(ContextGovernorError::ReceiptNotFound(
                receipt_id.to_string(),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        let response: VersionedCompactResponse = serde_json::from_value(value.clone())?;
        if response.receipt_id() != receipt_id {
            return Err(lineage_error(
                receipt_id,
                format!(
                    "path identity disagrees with payload {}",
                    response.receipt_id()
                ),
            ));
        }
        Ok((response, value))
    }

    fn read_versioned_unverified(
        &self,
        receipt_id: &str,
    ) -> Result<VersionedCompactResponse, ContextGovernorError> {
        Ok(self.read_versioned_unverified_with_raw(receipt_id)?.0)
    }

    pub(crate) fn collect_lineage(
        &self,
        receipt_id: &str,
        full_projection: bool,
    ) -> Result<Vec<VersionedCompactResponse>, ContextGovernorError> {
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let mut current_id = receipt_id.to_string();
        loop {
            if !seen.insert(current_id.clone()) {
                return Err(lineage_error(receipt_id, "cycle in parent receipt graph"));
            }
            let (current, raw_value) = match self.read_versioned_unverified_with_raw(&current_id) {
                Ok(response) => response,
                Err(ContextGovernorError::ReceiptNotFound(_)) if !chain.is_empty() => {
                    return Err(ContextGovernorError::LineageMissingAncestor {
                        receipt_id: receipt_id.to_string(),
                        ancestor_id: current_id,
                    });
                }
                Err(error) => return Err(error),
            };
            self.verify_versioned_for_use_raw(
                &current,
                &raw_value,
                full_projection,
                "lineage traversal",
            )?;
            let parent_ref = match &current {
                VersionedCompactResponse::V1(_) => None,
                VersionedCompactResponse::V2(response) => response.receipt.parent_receipt.clone(),
            };
            chain.push(current);
            let Some(parent_ref) = parent_ref else {
                break;
            };
            current_id = parent_ref.receipt_id;
        }

        for index in 0..chain.len().saturating_sub(1) {
            let child = match &chain[index] {
                VersionedCompactResponse::V2(response) => response,
                VersionedCompactResponse::V1(_) => {
                    return Err(lineage_error(
                        receipt_id,
                        "V1 receipt cannot contain a parent edge",
                    ));
                }
            };
            let parent = &chain[index + 1];
            let expected_parent = parent_reference(parent)?;
            let parent_matches = child.receipt.parent_receipt.as_ref().is_some_and(|actual| {
                if full_projection {
                    actual == &expected_parent
                } else {
                    actual.receipt_schema == expected_parent.receipt_schema
                        && actual.receipt_id == expected_parent.receipt_id
                        && actual.generation == expected_parent.generation
                        && actual.lineage_epoch == expected_parent.lineage_epoch
                        && actual.lineage_blake3 == expected_parent.lineage_blake3
                        && actual.lineage_sha256 == expected_parent.lineage_sha256
                }
            });
            if !parent_matches {
                return Err(lineage_error(
                    &child.receipt.receipt_id,
                    "parent provenance identity mismatch",
                ));
            }
            if child.receipt.session_id != parent.session_id() {
                return Err(lineage_error(
                    &child.receipt.receipt_id,
                    "parent and child session IDs differ",
                ));
            }
            let mut expected_sources = parent_sources(parent)?;
            expected_sources.extend(child.source_evidence.iter().map(source_ref));
            expected_sources.sort();
            if expected_sources != child.receipt.covered_original_sources {
                return Err(lineage_error(
                    &child.receipt.receipt_id,
                    "transitive source manifest differs from parent plus local evidence",
                ));
            }
        }

        if let Some(VersionedCompactResponse::V2(root)) = chain.last() {
            if root.receipt.parent_receipt.is_none() {
                let mut local = root
                    .source_evidence
                    .iter()
                    .map(source_ref)
                    .collect::<Vec<_>>();
                local.sort();
                if local != root.receipt.covered_original_sources {
                    return Err(lineage_error(
                        &root.receipt.receipt_id,
                        "root source manifest differs from local evidence",
                    ));
                }
            }
        }
        Ok(chain)
    }

    /// Load V1 or V2 without silently downgrading a V2 schema to V1 fields.
    pub fn load_versioned(
        &self,
        receipt_id: &str,
    ) -> Result<VersionedCompactResponse, ContextGovernorError> {
        let (response, raw_value) = self.read_versioned_unverified_with_raw(receipt_id)?;
        match response {
            VersionedCompactResponse::V1(response) => {
                let response = VersionedCompactResponse::V1(response);
                self.verify_versioned_for_use_raw(&response, &raw_value, true, "receipt load")?;
                Ok(response)
            }
            VersionedCompactResponse::V2(_) => self
                .collect_lineage(receipt_id, true)?
                .into_iter()
                .next()
                .ok_or_else(|| ContextGovernorError::ReceiptNotFound(receipt_id.to_string())),
        }
    }

    pub fn load_v2(&self, receipt_id: &str) -> Result<CompactResponseV2, ContextGovernorError> {
        match self.load_versioned(receipt_id)? {
            VersionedCompactResponse::V2(response) => Ok(*response),
            VersionedCompactResponse::V1(_) => Err(ContextGovernorError::UnsupportedReceiptSchema(
                V1_SCHEMA.to_string(),
            )),
        }
    }

    fn receipt_paths(&self) -> Result<Vec<PathBuf>, ContextGovernorError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            if path.file_name().and_then(|name| name.to_str()) == Some(".receipt-index.json") {
                continue;
            }
            paths.push(path);
        }
        paths.sort();
        Ok(paths)
    }

    pub(crate) fn require_authority_if_v2_present(
        &self,
        operation: &str,
    ) -> Result<(), ContextGovernorError> {
        if self.integrity_key_ring.is_some() {
            return Ok(());
        }
        for path in self.receipt_paths()? {
            let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
            if value
                .get("receipt")
                .and_then(|receipt| receipt.get("schema"))
                .and_then(serde_json::Value::as_str)
                == Some(V2_SCHEMA)
            {
                return Err(ContextGovernorError::ReceiptIntegrityUnavailable {
                    operation: operation.to_string(),
                    reason: "V2 authority requires governed key descriptors".to_string(),
                });
            }
        }
        Ok(())
    }

    /// The catalog rows of one chat.
    ///
    /// A receipt is published before its catalog row, so a look in between
    /// finds the two apart although nothing is wrong: another chat is being
    /// shortened at the same moment. Only what is still apart once no one is
    /// publishing calls for a rebuild. `publishing` says that the caller holds
    /// the store's publication lock already.
    fn indexed_lineage_rows(
        &self,
        session_id: &str,
        operation: &str,
        publishing: bool,
    ) -> Result<Vec<receipt_index::IndexedLineageRow>, ContextGovernorError> {
        let ring = self.require_v2_authority(operation)?;
        let look_up = || {
            let fingerprints = receipt_index::scan_fingerprints(&self.root)?;
            receipt_index::lineage_rows_for_session(&self.root, &fingerprints, session_id, ring)
        };
        match look_up() {
            Err(ContextGovernorError::LineageIndexRebuildRequired { .. }) if !publishing => {
                let _publication_lock = self.lock_store()?;
                look_up()
            }
            result => result,
        }
    }

    /// Resolve the single unsuperseded V2 tip using the authenticated metadata
    /// catalog. Only the selected chain is then loaded from authoritative JSON.
    pub fn resolve_lineage_tip(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, ContextGovernorError> {
        Ok(self
            .verified_tip(session_id)?
            .map(|tip| tip.receipt_id().to_string()))
    }

    /// The id of the chat's tip according to the authenticated catalog alone.
    fn catalog_tip(
        &self,
        session_id: &str,
        publishing: bool,
    ) -> Result<Option<String>, ContextGovernorError> {
        let rows = self.indexed_lineage_rows(session_id, "lineage tip resolution", publishing)?;
        let session_rows = rows
            .into_iter()
            .filter(|row| row.receipt_schema == V2_SCHEMA)
            .collect::<Vec<_>>();
        let parent_ids = session_rows
            .iter()
            .filter_map(|row| row.parent_receipt_id.as_deref())
            .collect::<BTreeSet<_>>();
        let mut tips = session_rows
            .iter()
            .filter(|row| !parent_ids.contains(row.receipt_id.as_str()))
            .map(|row| row.receipt_id.clone())
            .collect::<Vec<_>>();
        tips.sort();
        match tips.as_slice() {
            [] => Ok(None),
            [tip] => Ok(Some(tip.clone())),
            _ => Err(ContextGovernorError::AmbiguousLineageTip {
                session_id: session_id.to_string(),
                receipt_ids: tips,
            }),
        }
    }

    /// The chat's tip, with its whole chain verified.
    ///
    /// The catalog selects a candidate; the direct authoritative traversal
    /// remains the final recursive-integrity check. It reads every receipt of
    /// the chat, so callers use the receipt returned here instead of loading
    /// it again.
    fn verified_tip(
        &self,
        session_id: &str,
    ) -> Result<Option<VersionedCompactResponse>, ContextGovernorError> {
        let Some(tip) = self.catalog_tip(session_id, false)? else {
            return Ok(None);
        };
        Ok(self.collect_lineage(&tip, true)?.into_iter().next())
    }

    pub fn lineage_tip_projection(
        &self,
        session_id: &str,
    ) -> Result<LineageTipProjectionV1, ContextGovernorError> {
        let Some(VersionedCompactResponse::V2(response)) = self.verified_tip(session_id)? else {
            return Ok(LineageTipProjectionV1 {
                schema: "LineageTipProjectionV1".to_string(),
                session_id: session_id.to_string(),
                receipt_id: None,
                generation: None,
                lineage_epoch: 0,
                compacted_messages: Vec::new(),
                verified: true,
            });
        };
        Ok(LineageTipProjectionV1 {
            schema: "LineageTipProjectionV1".to_string(),
            session_id: response.receipt.session_id.clone(),
            receipt_id: Some(response.receipt.receipt_id.clone()),
            generation: Some(response.receipt.generation),
            lineage_epoch: response.receipt.lineage_epoch,
            compacted_messages: response.compacted_messages,
            verified: true,
        })
    }

    /// Rebuild the single receipt/search/lineage projection from authoritative
    /// receipt files. The projection is disposable; JSON receipts remain the
    /// sole durable authority.
    pub fn rebuild_lineage_index(
        &self,
    ) -> Result<LineageIndexRebuildResultV1, ContextGovernorError> {
        let ring = self.require_v2_authority("lineage index rebuild")?;
        std::fs::create_dir_all(&self.root)?;
        let _publication_lock = self.lock_store()?;
        let fingerprints = receipt_index::scan_fingerprints(&self.root)?;
        receipt_index::rebuild_lineage_index(&self.root, &fingerprints, ring)?;
        Ok(LineageIndexRebuildResultV1 {
            schema: "LineageIndexRebuildResultV1".to_string(),
            path: receipt_index::index_path(&self.root),
            receipt_count: fingerprints.len(),
            verified: true,
        })
    }

    /// Construct the next receipt using the canonical store for restart-safe
    /// parent selection. An explicit parent may select a verified V1 bridge.
    pub fn compact_next_v2(
        &self,
        request: CompactRequest,
        explicit_parent_receipt_id: Option<&str>,
    ) -> Result<CompactResponseV2, ContextGovernorError> {
        let governed_authority = self.integrity_key_ring.as_ref().ok_or_else(|| {
            ContextGovernorError::ReceiptIntegrityUnavailable {
                operation: "V2 compaction".to_string(),
                reason: "governed key descriptors are required".to_string(),
            }
        })?;
        let parent = match explicit_parent_receipt_id {
            Some(receipt_id) => Some(self.load_versioned(receipt_id)?),
            None => self.verified_tip(&request.session_id)?,
        };
        compact_context_v2_with_parent(request, parent.as_ref(), Some(governed_authority), false)
    }

    /// Start the next authenticated lineage epoch after the configured
    /// per-epoch generation ceiling has been reached. The existing verified tip
    /// remains the immutable parent, so exact expansion, retention, and
    /// duplicate-child race checks keep using the canonical receipt graph.
    pub fn compact_continuation_v2(
        &self,
        request: CompactRequest,
        explicit_parent_receipt_id: Option<&str>,
    ) -> Result<CompactResponseV2, ContextGovernorError> {
        let governed_authority = self.integrity_key_ring.as_ref().ok_or_else(|| {
            ContextGovernorError::ReceiptIntegrityUnavailable {
                operation: "V2 lineage continuation".to_string(),
                reason: "governed key descriptors are required".to_string(),
            }
        })?;
        let parent = match explicit_parent_receipt_id {
            Some(receipt_id) => Some(self.load_versioned(receipt_id)?),
            None => self.verified_tip(&request.session_id)?,
        };
        compact_context_v2_with_parent(request, parent.as_ref(), Some(governed_authority), true)
    }

    pub fn save_v2(
        &self,
        response: &CompactResponseV2,
    ) -> Result<FileContextStoreSaveResultV1, ContextGovernorError> {
        let pending = self.prepare_v2(response)?;
        let activated = self.activate_v2(ReceiptActivationRequestV2 {
            receipt_id: pending.receipt_id.clone(),
            committed_messages: pending.expected_compacted_messages,
        })?;
        Ok(FileContextStoreSaveResultV1 {
            schema: "FileContextStoreSaveResultV1".to_string(),
            receipt_id: activated.receipt_id,
            path: activated.path,
            exact_recovery_state: if response.receipt.covered_original_sources.is_empty()
                && response.exact_store.is_empty()
            {
                ExactRecoveryStateV1::Unavailable
            } else {
                ExactRecoveryStateV1::Persisted
            },
            verified: activated.verified,
        })
    }

    /// Compatibility helper for an in-process certified caller. It validates
    /// that the supplied key is exactly the store's governed active key, then
    /// performs prepare+activate. Hosts with a separate transcript commit must
    /// call `prepare_v2` and `activate_v2` around that commit instead.
    pub fn save_v2_with_hmac_key(
        &self,
        response: &CompactResponseV2,
        hmac_key: &[u8],
    ) -> Result<FileContextStoreSaveResultV1, ContextGovernorError> {
        let ring = self.require_v2_authority("V2 receipt save")?;
        let supplied_key_id = receipt_index::key_id(hmac_key)?;
        let governed_key_id = ring.active_key_id()?;
        if supplied_key_id != governed_key_id {
            return Err(ContextGovernorError::WrongConfiguredKeyId {
                expected: governed_key_id,
                actual: supplied_key_id,
            });
        }
        self.save_v2(response)
    }

    fn require_v2_authority(
        &self,
        operation: &str,
    ) -> Result<&receipt_index::KeyRing, ContextGovernorError> {
        self.integrity_key_ring.as_ref().ok_or_else(|| {
            ContextGovernorError::ReceiptIntegrityUnavailable {
                operation: operation.to_string(),
                reason: "governed key descriptors are required".to_string(),
            }
        })
    }

    fn validate_v2_append_position(
        &self,
        response: &CompactResponseV2,
    ) -> Result<(), ContextGovernorError> {
        let active_tip = self.verified_tip(&response.receipt.session_id)?;
        let tip_id = active_tip.as_ref().map(|tip| tip.receipt_id().to_string());
        match &response.receipt.parent_receipt {
            None => {
                if let Some(tip) = tip_id {
                    return Err(lineage_error(
                        &response.receipt.receipt_id,
                        format!("cannot append a second root while tip {tip} exists"),
                    ));
                }
            }
            Some(parent_ref) => {
                let parent = match active_tip {
                    Some(tip) if tip.receipt_id() == parent_ref.receipt_id => tip,
                    _ => self
                        .load_versioned(&parent_ref.receipt_id)
                        .map_err(|error| {
                            if matches!(error, ContextGovernorError::ReceiptNotFound(_)) {
                                ContextGovernorError::LineageMissingAncestor {
                                    receipt_id: response.receipt.receipt_id.clone(),
                                    ancestor_id: parent_ref.receipt_id.clone(),
                                }
                            } else {
                                error
                            }
                        })?,
                };
                if parent_reference(&parent)? != *parent_ref {
                    return Err(lineage_error(
                        &response.receipt.receipt_id,
                        "parent changed after child construction",
                    ));
                }
                if let Some(tip) = tip_id {
                    if tip != parent_ref.receipt_id {
                        return Err(lineage_error(
                            &response.receipt.receipt_id,
                            format!("parent was already superseded by active tip {tip}"),
                        ));
                    }
                } else if parent_ref.receipt_schema == V2_SCHEMA {
                    return Err(lineage_error(
                        &response.receipt.receipt_id,
                        "V2 parent is not the active session tip",
                    ));
                }
            }
        }
        Ok(())
    }

    fn lock_lineage(&self, session_id: &str) -> Result<rusqlite::Connection, ContextGovernorError> {
        let lock_root = self.root.join(".lineage-locks");
        fs::create_dir_all(&lock_root)?;
        let digest = blake3::hash(session_id.as_bytes()).to_hex().to_string();
        let connection = rusqlite::Connection::open(lock_root.join(format!("{digest}.sqlite3")))?;
        connection.busy_timeout(std::time::Duration::from_secs(30))?;
        connection.execute_batch(
            "PRAGMA journal_mode=DELETE;
             PRAGMA synchronous=FULL;
             BEGIN EXCLUSIVE;",
        )?;
        Ok(connection)
    }

    /// The same check for the moment of publication, while the whole store
    /// waits. The chain has just been verified under this chat's own lock, so
    /// the catalog alone says whether another receipt took the place.
    fn validate_v2_append_position_fast(
        &self,
        response: &CompactResponseV2,
    ) -> Result<(), ContextGovernorError> {
        let active_tip = self.catalog_tip(&response.receipt.session_id, true)?;
        match &response.receipt.parent_receipt {
            None => {
                if let Some(tip) = active_tip {
                    return Err(lineage_error(
                        &response.receipt.receipt_id,
                        format!("cannot append a second root while tip {tip} exists"),
                    ));
                }
            }
            Some(parent) => {
                if parent.receipt_schema == V1_SCHEMA && active_tip.is_none() {
                    return Ok(());
                }
                if active_tip.as_deref() != Some(parent.receipt_id.as_str()) {
                    return Err(lineage_error(
                        &response.receipt.receipt_id,
                        format!(
                            "parent was already superseded by active tip {}",
                            active_tip.unwrap_or_else(|| "<none>".to_string())
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn pending_root(&self) -> PathBuf {
        self.root.join(".pending")
    }

    fn pending_path_for_receipt(&self, receipt_id: &str) -> Result<PathBuf, ContextGovernorError> {
        self.path_for_receipt(receipt_id)?;
        Ok(self.pending_root().join(format!("{receipt_id}.json")))
    }

    fn persisted_v2_candidate(
        &self,
        response: &CompactResponseV2,
        ring: &receipt_index::KeyRing,
    ) -> Result<CompactResponseV2, ContextGovernorError> {
        let mut persisted = response.clone();
        let exact_recoverable = !persisted.receipt.covered_original_sources.is_empty()
            || !persisted.exact_store.is_empty();
        persisted.receipt.summary_loss_report.exact_recovery_state = if exact_recoverable {
            ExactRecoveryStateV1::Persisted
        } else {
            ExactRecoveryStateV1::Unavailable
        };
        persisted.receipt.recovery_durability = if exact_recoverable {
            RecoveryDurabilityV1::Persisted
        } else {
            RecoveryDurabilityV1::Unavailable
        };
        persisted.hmac = None;
        persisted.evidence_hmac = None;
        refresh_v2_integrity(&mut persisted)?;
        sign_v2_response(&mut persisted, ring)?;
        verify_v2_full_integrity(&persisted)?;
        verify_v2_authentication(&persisted, ring, true, "V2 receipt preparation")?;
        Ok(persisted)
    }

    /// Stage a fully authenticated receipt without publishing it as a lineage
    /// tip. Every signer/ring/structural/ancestry check completes before the
    /// atomic pending-file rename.
    pub fn prepare_v2(
        &self,
        response: &CompactResponseV2,
    ) -> Result<PendingReceiptInfoV2, ContextGovernorError> {
        let ring = self.require_v2_authority("V2 receipt preparation")?;
        verify_v2_authentication(response, ring, true, "V2 receipt preparation")?;
        verify_v2_full_integrity(response)?;

        let persisted = self.persisted_v2_candidate(response, ring)?;
        let bytes = serde_json::to_vec_pretty(&persisted)?;
        // Prove that the exact bytes about to be written decode and verify;
        // no signer or ring admission error is allowed after publication.
        let decoded: CompactResponseV2 = serde_json::from_slice(&bytes)?;
        verify_v2_full_integrity(&decoded)?;
        verify_v2_authentication(&decoded, ring, true, "V2 receipt preparation")?;

        fs::create_dir_all(&self.root)?;
        fs::create_dir_all(self.pending_root())?;
        let _lineage_lock = self.lock_lineage(&persisted.receipt.session_id)?;
        // Ensure the existing receipt/search/lineage projection is healthy.
        // The index rebuild is the explicit degraded recovery path; ordinary
        // indexed lookups do not parse unrelated payloads after this boundary.
        self.indexed_lineage_rows(
            &persisted.receipt.session_id,
            "V2 receipt preparation",
            false,
        )?;
        let path = self.path_for_receipt(&response.receipt.receipt_id)?;
        let pending_path = self.pending_path_for_receipt(&response.receipt.receipt_id)?;
        if path.exists() || pending_path.exists() {
            return Err(ContextGovernorError::ReceiptAlreadyExists(
                response.receipt.receipt_id.clone(),
            ));
        }
        self.validate_v2_append_position(&persisted)?;

        let temporary_path = self.pending_root().join(format!(
            ".{}.{}.json.tmp",
            response.receipt.receipt_id,
            Uuid::new_v4()
        ));
        let write_result = (|| -> Result<(), ContextGovernorError> {
            let mut temporary = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary_path)?;
            temporary.write_all(&bytes)?;
            temporary.sync_all()?;
            fs::rename(&temporary_path, &pending_path)?;
            Self::sync_directory(&self.pending_root())?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temporary_path);
        }
        write_result?;

        Ok(PendingReceiptInfoV2 {
            schema: "PendingReceiptInfoV2".to_string(),
            receipt_id: persisted.receipt.receipt_id.clone(),
            session_id: persisted.receipt.session_id.clone(),
            generation: persisted.receipt.generation,
            lineage_epoch: persisted.receipt.lineage_epoch,
            created_utc: persisted.receipt.created_utc,
            pending_path,
            expected_compacted_message_count: persisted.compacted_messages.len(),
            expected_compacted_transcript_blake3: persisted
                .receipt
                .compacted_transcript_blake3
                .clone(),
            expected_compacted_transcript_sha256: persisted
                .receipt
                .compacted_transcript_sha256
                .clone(),
            expected_compacted_messages: persisted.compacted_messages,
            verified: true,
        })
    }

    fn read_pending_v2(
        &self,
        receipt_id: &str,
        operation: &str,
    ) -> Result<CompactResponseV2, ContextGovernorError> {
        let ring = self.require_v2_authority(operation)?;
        let path = self.pending_path_for_receipt(receipt_id)?;
        if !path.exists() {
            return Err(ContextGovernorError::PendingReceiptNotFound(
                receipt_id.to_string(),
            ));
        }
        let response: CompactResponseV2 = serde_json::from_slice(&fs::read(path)?)?;
        if response.receipt.receipt_id != receipt_id {
            return Err(lineage_error(receipt_id, "pending path identity mismatch"));
        }
        verify_v2_full_integrity(&response)?;
        verify_v2_authentication(&response, ring, true, operation)?;
        Ok(response)
    }

    pub fn list_pending_v2(
        &self,
        receipt_id: Option<&str>,
    ) -> Result<Vec<PendingReceiptInfoV2>, ContextGovernorError> {
        self.require_v2_authority("pending V2 receipt inspection")?;
        let pending_root = self.pending_root();
        if !pending_root.exists() {
            return Ok(Vec::new());
        }
        let mut ids = fs::read_dir(&pending_root)?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension().and_then(|value| value.to_str()) == Some("json"))
                    .then(|| path.file_stem()?.to_str().map(str::to_string))
                    .flatten()
            })
            .filter(|id| receipt_id.map_or(true, |expected| expected == id))
            .collect::<Vec<_>>();
        ids.sort();
        ids.into_iter()
            .map(|id| {
                let response = self.read_pending_v2(&id, "pending V2 receipt inspection")?;
                Ok(PendingReceiptInfoV2 {
                    schema: "PendingReceiptInfoV2".to_string(),
                    receipt_id: id.clone(),
                    session_id: response.receipt.session_id.clone(),
                    generation: response.receipt.generation,
                    lineage_epoch: response.receipt.lineage_epoch,
                    created_utc: response.receipt.created_utc,
                    pending_path: self.pending_path_for_receipt(&id)?,
                    expected_compacted_message_count: response.compacted_messages.len(),
                    expected_compacted_transcript_blake3: response
                        .receipt
                        .compacted_transcript_blake3
                        .clone(),
                    expected_compacted_transcript_sha256: response
                        .receipt
                        .compacted_transcript_sha256
                        .clone(),
                    expected_compacted_messages: response.compacted_messages,
                    verified: true,
                })
            })
            .collect()
    }

    fn verify_activation_projection(
        response: &CompactResponseV2,
        request: &ReceiptActivationRequestV2,
    ) -> Result<(), ContextGovernorError> {
        let actual_count = request.committed_messages.len();
        let actual_blake3 = crate::hash_messages(&request.committed_messages)?;
        let actual_sha256 = crate::hash_messages_sha256(&request.committed_messages)?;
        if actual_count != response.compacted_messages.len()
            || actual_blake3 != response.receipt.compacted_transcript_blake3
            || actual_sha256 != response.receipt.compacted_transcript_sha256
        {
            return Err(ContextGovernorError::CommittedTranscriptMismatch(Box::new(
                crate::CommittedTranscriptMismatchV2 {
                    receipt_id: request.receipt_id.clone(),
                    expected_count: response.compacted_messages.len(),
                    actual_count,
                    expected_blake3: response.receipt.compacted_transcript_blake3.clone(),
                    actual_blake3,
                    expected_sha256: response.receipt.compacted_transcript_sha256.clone(),
                    actual_sha256,
                },
            )));
        }
        Ok(())
    }

    fn existing_activation_result(
        &self,
        request: &ReceiptActivationRequestV2,
    ) -> Result<Option<ReceiptActivationResultV2>, ContextGovernorError> {
        let path = self.path_for_receipt(&request.receipt_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let committed = self.load_v2(&request.receipt_id)?;
        Self::verify_activation_projection(&committed, request)?;
        Ok(Some(ReceiptActivationResultV2 {
            schema: "ReceiptActivationResultV2".to_string(),
            receipt_id: request.receipt_id.clone(),
            path,
            activated: true,
            verified: true,
            already_activated: true,
        }))
    }

    /// Activate a staged receipt only when the host's committed canonical
    /// projection is exactly the one bound by the pending receipt. Exact
    /// replays are idempotent so a host can reconcile a lost success response
    /// without guessing whether publication occurred.
    pub fn activate_v2(
        &self,
        request: ReceiptActivationRequestV2,
    ) -> Result<ReceiptActivationResultV2, ContextGovernorError> {
        let response = match self.read_pending_v2(&request.receipt_id, "V2 receipt activation") {
            Ok(response) => response,
            Err(ContextGovernorError::PendingReceiptNotFound(_)) => {
                return self.existing_activation_result(&request)?.ok_or_else(|| {
                    ContextGovernorError::PendingReceiptNotFound(request.receipt_id.clone())
                });
            }
            Err(error) => return Err(error),
        };
        Self::verify_activation_projection(&response, &request)?;

        fs::create_dir_all(&self.root)?;
        let _lineage_lock = self.lock_lineage(&response.receipt.session_id)?;
        self.validate_v2_append_position(&response)?;
        let path = self.path_for_receipt(&response.receipt.receipt_id)?;
        if path.exists() {
            return self.existing_activation_result(&request)?.ok_or_else(|| {
                ContextGovernorError::ReceiptAlreadyExists(response.receipt.receipt_id.clone())
            });
        }

        // The per-lineage lock performs the expensive lineage validation before
        // this short final publication fence. The store-wide lock only covers
        // the receipt rename plus derived-catalog update so unrelated sessions
        // do not observe a receipt/index split.
        let _publication_lock = self.lock_store()?;
        self.validate_v2_append_position_fast(&response)?;
        let pending_path = self.pending_path_for_receipt(&request.receipt_id)?;
        fs::rename(&pending_path, &path)?;
        Self::sync_directory(&self.root)?;
        if let Ok(fingerprint) =
            receipt_index::fingerprint_for_path(&response.receipt.receipt_id, &path)
        {
            let versioned = VersionedCompactResponse::V2(Box::new(response.clone()));
            match receipt_index::upsert_versioned_if_present(
                &self.root,
                &fingerprint,
                &versioned,
                self.integrity_key_ring
                    .as_ref()
                    .expect("V2 authority is required"),
            ) {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    let _ = self.invalidate_index();
                }
            }
        } else {
            let _ = self.invalidate_index();
        }
        Ok(ReceiptActivationResultV2 {
            schema: "ReceiptActivationResultV2".to_string(),
            receipt_id: response.receipt.receipt_id,
            path,
            activated: true,
            verified: true,
            already_activated: false,
        })
    }

    pub fn discard_pending_v2(
        &self,
        receipt_id: &str,
    ) -> Result<ReceiptDiscardResultV2, ContextGovernorError> {
        let response = self.read_pending_v2(receipt_id, "pending V2 receipt discard")?;
        let _lineage_lock = self.lock_lineage(&response.receipt.session_id)?;
        let path = self.pending_path_for_receipt(receipt_id)?;
        fs::remove_file(path)?;
        Self::sync_directory(&self.pending_root())?;
        Ok(ReceiptDiscardResultV2 {
            schema: "ReceiptDiscardResultV2".to_string(),
            receipt_id: receipt_id.to_string(),
            discarded: true,
        })
    }

    /// Return exact bytes from a V1 local fallback or a verified V2 origin.
    /// Projection integrity is intentionally not required on this path.
    pub fn expand_lineage(
        &self,
        receipt_id: &str,
        source_or_item_id: &str,
        max_chars: usize,
    ) -> Result<ContextExpandResult, ContextGovernorError> {
        let first = self.read_versioned_unverified(receipt_id)?;
        if let VersionedCompactResponse::V1(response) = first {
            let versioned = VersionedCompactResponse::V1(response.clone());
            self.verify_versioned_for_use(&versioned, false, "exact expansion")?;
            verify_exact_fallback_integrity(&response)?;
            verified_exact_fallback_item(&response, source_or_item_id)?;
            return context_expand(&response, source_or_item_id, max_chars).ok_or_else(|| {
                ContextGovernorError::ReceiptNotFound(source_or_item_id.to_string())
            });
        }

        let chain = self.collect_lineage(receipt_id, false)?;
        let newest = match &chain[0] {
            VersionedCompactResponse::V2(response) => response,
            VersionedCompactResponse::V1(_) => unreachable!("handled above"),
        };
        let matches = newest
            .receipt
            .covered_original_sources
            .iter()
            .filter(|source| {
                source.source_id == source_or_item_id
                    || source.origin_item_id.as_deref() == Some(source_or_item_id)
            })
            .collect::<Vec<_>>();
        // The same recent message is stored again at every compaction that
        // still covers it. Copies with the same bytes are one answer.
        if matches
            .iter()
            .any(|source| source.content_sha256 != matches[0].content_sha256)
        {
            return Err(ContextGovernorError::AmbiguousLineageTarget(
                source_or_item_id.to_string(),
            ));
        }
        if let Some(source) = matches.iter().max_by_key(|source| {
            (
                source.origin_lineage_epoch,
                source.origin_generation,
                source.origin_message_index,
            )
        }) {
            let origin = chain
                .iter()
                .find(|response| response.receipt_id() == source.origin_receipt_id)
                .ok_or_else(|| ContextGovernorError::LineageMissingAncestor {
                    receipt_id: receipt_id.to_string(),
                    ancestor_id: source.origin_receipt_id.clone(),
                })?;
            return match origin {
                VersionedCompactResponse::V1(response) => {
                    let item_id = source.origin_item_id.as_deref().ok_or_else(|| {
                        lineage_error(receipt_id, "legacy source has no exact item ID")
                    })?;
                    let item = verified_exact_fallback_item(response, item_id)?;
                    if item.content_blake3 != source.content_blake3
                        || hash_text_sha256(&item.content) != source.content_sha256
                    {
                        return Err(lineage_error(receipt_id, "legacy source hash mismatch"));
                    }
                    expand_content(
                        source_or_item_id,
                        &item.content,
                        &source.content_blake3,
                        max_chars,
                    )
                }
                VersionedCompactResponse::V2(response) => {
                    let item = response
                        .source_evidence
                        .iter()
                        .find(|item| item.source_id == source.source_id)
                        .ok_or_else(|| {
                            lineage_error(
                                receipt_id,
                                format!("original source {} is missing", source.source_id),
                            )
                        })?;
                    if source_ref(item) != **source {
                        return Err(lineage_error(receipt_id, "source reference hash mismatch"));
                    }
                    // The stored hash covers the message's text. What it did
                    // through tools is covered by the message hash that
                    // `source_ref` has just compared.
                    let text = recoverable_text(&item.message);
                    let hash = match &text {
                        Cow::Borrowed(_) => item.content_blake3.clone(),
                        Cow::Owned(text) => hash_text(text),
                    };
                    expand_content(source_or_item_id, &text, &hash, max_chars)
                }
            };
        }

        // Preserve existing item-ID behavior for local/ancestor exact stores.
        let exact_matches = chain
            .iter()
            .filter_map(|response| {
                let projection = response.as_v1_projection();
                projection
                    .exact_store
                    .iter()
                    .any(|item| item.item_id == source_or_item_id)
                    .then_some(projection)
            })
            .collect::<Vec<_>>();
        // Newest first. An older copy must be the same text, or the id names
        // two different things and neither is a safe answer.
        let item = exact_matches
            .first()
            .ok_or_else(|| ContextGovernorError::ReceiptNotFound(source_or_item_id.to_string()))
            .and_then(|projection| verified_exact_fallback_item(projection, source_or_item_id))?;
        for older in &exact_matches[1..] {
            if verified_exact_fallback_item(older, source_or_item_id)?.content != item.content {
                return Err(ContextGovernorError::AmbiguousLineageTarget(
                    source_or_item_id.to_string(),
                ));
            }
        }
        expand_content(
            source_or_item_id,
            &item.content,
            &item.content_blake3,
            max_chars,
        )
    }

    /// Ancestors referenced by any retained V2 receipt are ineligible for the
    /// legacy count-based prune operation.
    pub(crate) fn lineage_protected_ancestor_ids(
        &self,
    ) -> Result<BTreeSet<String>, ContextGovernorError> {
        let mut protected = BTreeSet::new();
        for path in self.receipt_paths()? {
            let response: VersionedCompactResponse = serde_json::from_slice(&fs::read(&path)?)?;
            let VersionedCompactResponse::V2(response) = response else {
                continue;
            };
            let chain = self.collect_lineage(&response.receipt.receipt_id, false)?;
            for ancestor in chain.iter().skip(1) {
                protected.insert(ancestor.receipt_id().to_string());
            }
        }
        Ok(protected)
    }
}
