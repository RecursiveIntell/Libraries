use crate::error::MemoryError;
use crate::types::{
    ProjectionClaimVersion, ProjectionEntityAlias, ProjectionEpisode, ProjectionEvidenceRef,
    ProjectionQuery, ProjectionRelationVersion,
};
use chrono::{DateTime, Utc};
use stack_ids::{
    ClaimId, ClaimVersionId, EntityId, EnvelopeId, EpisodeId, RelationVersionId, ScopeKey,
};

/// Words that are in nearly every sentence. A row that shares only these with a
/// question doesn't answer it.
const COMMON_WORDS: &[&str] = &[
    "a", "about", "an", "and", "are", "as", "at", "be", "by", "can", "could", "did", "do", "does",
    "for", "from", "had", "has", "have", "how", "i", "in", "is", "it", "its", "me", "my", "of",
    "on", "or", "our", "should", "that", "the", "their", "there", "these", "they", "this", "to",
    "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with", "would",
    "you", "your",
];

/// The words to look for: lower case, without the punctuation around them, each
/// once. Common words only count when there is nothing else.
fn query_terms(text_query: Option<&str>) -> Vec<String> {
    let punctuation = |c: char| "?!.,;:\"'()[]{}".contains(c);
    let mut terms: Vec<String> = Vec::new();
    for word in text_query.unwrap_or("").split_whitespace() {
        let word = word.trim_matches(punctuation).to_lowercase();
        if !word.is_empty() && !terms.contains(&word) {
            terms.push(word);
        }
    }
    let is_common = |term: &String| COMMON_WORDS.contains(&term.as_str());
    if !terms.iter().all(is_common) {
        terms.retain(|term| !is_common(term));
    }
    terms
}

/// A time filter. Stored times keep the offset they arrived with, so they are
/// compared as moments. Text that is no RFC 3339 time is compared as text.
struct TimeFilter<'a> {
    text: &'a str,
    moment: Option<DateTime<Utc>>,
}

impl<'a> TimeFilter<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            moment: parse_moment(text),
        }
    }

    fn is_before(&self, stored: &str) -> bool {
        match (self.moment, parse_moment(stored)) {
            (Some(filter), Some(stored)) => filter < stored,
            _ => self.text < stored,
        }
    }
}

fn parse_moment(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// What decides the order of two rows: how many words match, then whether the
/// row is the preferred one, then the newer one.
type Rank = (usize, bool, String);

/// The best rows seen so far. Every row of the scope is looked at, so an old
/// one that matches is found however many newer ones there are, but only
/// `limit` of them are kept in memory.
struct BestRows<T> {
    limit: usize,
    rows: Vec<(Rank, T)>,
}

impl<T> BestRows<T> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            rows: Vec::new(),
        }
    }

    /// The place for a row of this rank, or `None` when it isn't good enough.
    /// Rows of the same rank stay in the order they were read.
    fn place(&self, rank: &Rank) -> Option<usize> {
        let place = self.rows.partition_point(|(kept, _)| kept >= rank);
        (place < self.limit).then_some(place)
    }

    fn insert(&mut self, place: usize, rank: Rank, row: T) {
        self.rows.insert(place, (rank, row));
        self.rows.truncate(self.limit);
    }

    fn into_rows(self) -> Vec<T> {
        self.rows.into_iter().map(|(_, row)| row).collect()
    }
}

/// The part of a [`ProjectionQuery`] that is checked row by row.
struct RowFilter<'a> {
    terms: Vec<String>,
    recorded_at_or_before: Option<TimeFilter<'a>>,
    valid_at: Option<TimeFilter<'a>>,
}

impl<'a> RowFilter<'a> {
    fn new(query: &'a ProjectionQuery) -> Self {
        Self {
            terms: query_terms(query.text_query.as_deref()),
            recorded_at_or_before: query.recorded_at_or_before.as_deref().map(TimeFilter::new),
            valid_at: query.valid_at.as_deref().map(TimeFilter::new),
        }
    }

    /// How many of the words are in the text, or `None` when the row is out.
    fn score(&self, searchable: &str, recorded_at: &str) -> Option<usize> {
        if self.recorded_later(recorded_at) {
            return None;
        }
        let score = text_score(&self.terms, searchable);
        (score > 0).then_some(score)
    }

    fn recorded_later(&self, recorded_at: &str) -> bool {
        self.recorded_at_or_before
            .as_ref()
            .is_some_and(|cutoff| cutoff.is_before(recorded_at))
    }

    fn is_valid(&self, valid_from: Option<&str>, valid_to: Option<&str>) -> bool {
        let Some(at) = &self.valid_at else {
            return true;
        };
        !valid_from.is_some_and(|from| at.is_before(from))
            && !valid_to.is_some_and(|to| !at.is_before(to))
    }

    /// A newer version closes the one it replaces. Seen from before the newer
    /// one was recorded, that had not happened yet.
    fn as_known_then(
        &self,
        stored: VersionState,
        closed_by_recorded_at: Option<&str>,
    ) -> VersionState {
        if closed_by_recorded_at.is_some_and(|recorded_at| self.recorded_later(recorded_at)) {
            VersionState {
                valid_to: None,
                preferred_open: true,
                freshness: "current".to_string(),
            }
        } else {
            stored
        }
    }
}

/// The columns of a version that change when a newer one replaces it.
struct VersionState {
    valid_to: Option<String>,
    preferred_open: bool,
    freshness: String,
}

fn optional_search_token(value: Option<&str>) -> &str {
    value.unwrap_or("")
}

fn text_score(terms: &[String], searchable: &str) -> usize {
    if terms.is_empty() {
        return 1;
    }
    let haystack = searchable.to_lowercase();
    terms
        .iter()
        .filter(|term| haystack.contains(term.as_str()))
        .count()
}

fn decode_scope_key(
    namespace: String,
    domain: Option<String>,
    workspace_id: Option<String>,
    repo_id: Option<String>,
) -> ScopeKey {
    ScopeKey {
        namespace,
        domain,
        workspace_id,
        repo_id,
    }
}

fn decode_json_value(
    table: &'static str,
    row_id: &str,
    column: &'static str,
    raw: &str,
) -> Result<serde_json::Value, MemoryError> {
    serde_json::from_str(raw).map_err(|err| MemoryError::CorruptData {
        table,
        row_id: row_id.to_string(),
        detail: format!("invalid {column} JSON: {err}"),
    })
}

fn decode_optional_json_value(
    table: &'static str,
    row_id: &str,
    column: &'static str,
    raw: Option<String>,
) -> Result<Option<serde_json::Value>, MemoryError> {
    raw.map(|value| decode_json_value(table, row_id, column, &value))
        .transpose()
}

fn decode_string_vec(
    table: &'static str,
    row_id: &str,
    column: &'static str,
    raw: &str,
) -> Result<Vec<String>, MemoryError> {
    serde_json::from_str(raw).map_err(|err| MemoryError::CorruptData {
        table,
        row_id: row_id.to_string(),
        detail: format!("invalid {column} JSON: {err}"),
    })
}

/// Query imported claim versions with full scope and temporal filters.
pub(crate) fn query_claim_versions(
    conn: &rusqlite::Connection,
    query: &ProjectionQuery,
) -> Result<Vec<ProjectionClaimVersion>, MemoryError> {
    if query.limit == 0 {
        return Ok(Vec::new());
    }

    let filter = RowFilter::new(query);
    let mut stmt = conn.prepare(
        "SELECT cv.claim_version_id, cv.claim_id, cv.claim_state, cv.projection_family,
                cv.subject_entity_id, cv.predicate, cv.object_anchor,
                cv.scope_namespace, cv.scope_domain, cv.scope_workspace_id, cv.scope_repo_id,
                cv.valid_from, cv.valid_to, cv.recorded_at, cv.preferred_open,
                cv.source_envelope_id, cv.source_authority, cv.trace_id,
                cv.freshness, cv.contradiction_status, cv.supersedes_claim_version_id,
                cv.content, cv.confidence, cv.metadata,
                pil.source_exported_at, pil.transformed_at,
                (SELECT newer.recorded_at FROM claim_versions newer
                 WHERE newer.claim_id = cv.claim_id
                   AND cv.freshness = 'superseded' AND cv.preferred_open = 0
                   AND newer.supersedes_claim_version_id = cv.claim_version_id
                   AND newer.valid_from = cv.valid_to)
         FROM claim_versions cv
         LEFT JOIN projection_import_log pil
           ON pil.source_envelope_id = cv.source_envelope_id
          AND pil.imported_at = cv.recorded_at
         WHERE cv.scope_namespace = ?1
           AND NOT EXISTS (
               SELECT 1 FROM forgetting_artifact_invalidations fai
               WHERE (fai.surface_kind = 'claim_version' AND fai.artifact_id = cv.claim_version_id)
                  OR (fai.surface_kind = 'claim' AND fai.artifact_id = cv.claim_id)
           )
           AND ((?2 IS NULL AND cv.scope_domain IS NULL) OR cv.scope_domain = ?2)
           AND ((?3 IS NULL AND cv.scope_workspace_id IS NULL) OR cv.scope_workspace_id = ?3)
           AND ((?4 IS NULL AND cv.scope_repo_id IS NULL) OR cv.scope_repo_id = ?4)
           AND (?5 IS NULL OR cv.subject_entity_id = ?5)
           AND (?6 IS NULL OR cv.claim_state = ?6)
           AND (?7 IS NULL OR cv.claim_id = ?7)
           AND (?8 IS NULL OR cv.claim_version_id = ?8)",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        query.scope.namespace.as_str(),
        query.scope.domain.as_deref(),
        query.scope.workspace_id.as_deref(),
        query.scope.repo_id.as_deref(),
        query.subject_entity_id.as_ref().map(|id| id.as_str()),
        query.claim_state.as_deref(),
        query.claim_id.as_ref().map(|id| id.as_str()),
        query.claim_version_id.as_ref().map(|id| id.as_str()),
    ])?;

    let mut best = BestRows::new(query.limit);
    while let Some(row) = rows.next()? {
        let claim_version_id = row.get::<_, String>(0)?;
        let claim_id = row.get::<_, String>(1)?;
        let subject_entity_id = row.get::<_, String>(4)?;
        let object_anchor_raw = row.get::<_, String>(6)?;
        let searchable = format!(
            "{} {} {} {} {}",
            row.get::<_, String>(21)?,
            row.get::<_, String>(5)?,
            subject_entity_id,
            object_anchor_raw,
            claim_id
        );
        let recorded_at = row.get::<_, String>(13)?;
        let Some(score) = filter.score(&searchable, &recorded_at) else {
            continue;
        };
        let valid_from = row.get::<_, Option<String>>(11)?;
        let state = filter.as_known_then(
            VersionState {
                valid_to: row.get(12)?,
                preferred_open: row.get::<_, i32>(14)? != 0,
                freshness: row.get(18)?,
            },
            row.get::<_, Option<String>>(26)?.as_deref(),
        );
        if !filter.is_valid(valid_from.as_deref(), state.valid_to.as_deref()) {
            continue;
        }
        let rank = (score, state.preferred_open, recorded_at.clone());
        let Some(place) = best.place(&rank) else {
            continue;
        };

        best.insert(
            place,
            rank,
            ProjectionClaimVersion {
                claim_version_id: ClaimVersionId::new(claim_version_id.clone()),
                claim_id: ClaimId::new(claim_id.clone()),
                claim_state: row.get(2)?,
                projection_family: row.get(3)?,
                subject_entity_id: EntityId::new(subject_entity_id.clone()),
                predicate: row.get(5)?,
                object_anchor: decode_json_value(
                    "claim_versions",
                    &claim_version_id,
                    "object_anchor",
                    &object_anchor_raw,
                )?,
                scope_key: decode_scope_key(row.get(7)?, row.get(8)?, row.get(9)?, row.get(10)?),
                valid_from,
                valid_to: state.valid_to,
                recorded_at,
                preferred_open: state.preferred_open,
                source_envelope_id: EnvelopeId::new(row.get::<_, String>(15)?),
                source_authority: row.get(16)?,
                trace_id: row.get(17)?,
                freshness: state.freshness,
                contradiction_status: row.get(19)?,
                supersedes_claim_version_id: row
                    .get::<_, Option<String>>(20)?
                    .map(ClaimVersionId::new),
                content: row.get(21)?,
                confidence: row.get(22)?,
                metadata: decode_optional_json_value(
                    "claim_versions",
                    &claim_version_id,
                    "metadata",
                    row.get(23)?,
                )?,
                source_exported_at: row.get(24)?,
                transformed_at: row.get(25)?,
            },
        );
    }

    Ok(best.into_rows())
}

/// Query imported relation versions with full scope and temporal filters.
pub(crate) fn query_relation_versions(
    conn: &rusqlite::Connection,
    query: &ProjectionQuery,
) -> Result<Vec<ProjectionRelationVersion>, MemoryError> {
    if query.limit == 0 {
        return Ok(Vec::new());
    }

    let filter = RowFilter::new(query);
    let mut stmt = conn.prepare(
        "SELECT rv.relation_version_id, rv.subject_entity_id, rv.predicate, rv.object_anchor,
                rv.scope_namespace, rv.scope_domain, rv.scope_workspace_id, rv.scope_repo_id,
                rv.claim_id, rv.source_episode_id, rv.valid_from, rv.valid_to,
                rv.recorded_at, rv.preferred_open, rv.supersedes_relation_version_id,
                rv.contradiction_status, rv.source_confidence, rv.projection_family,
                rv.source_envelope_id, rv.source_authority, rv.trace_id,
                rv.freshness, rv.metadata,
                pil.source_exported_at, pil.transformed_at,
                (SELECT newer.recorded_at FROM relation_versions newer
                 WHERE newer.subject_entity_id = rv.subject_entity_id
                   AND rv.freshness = 'superseded' AND rv.preferred_open = 0
                   AND newer.supersedes_relation_version_id = rv.relation_version_id
                   AND newer.valid_from = rv.valid_to)
         FROM relation_versions rv
         LEFT JOIN projection_import_log pil
           ON pil.source_envelope_id = rv.source_envelope_id
          AND pil.imported_at = rv.recorded_at
         WHERE rv.scope_namespace = ?1
           AND NOT EXISTS (
               SELECT 1 FROM forgetting_artifact_invalidations fai
               WHERE fai.surface_kind = 'relation_version'
                 AND fai.artifact_id = rv.relation_version_id
           )
           AND ((?2 IS NULL AND rv.scope_domain IS NULL) OR rv.scope_domain = ?2)
           AND ((?3 IS NULL AND rv.scope_workspace_id IS NULL) OR rv.scope_workspace_id = ?3)
           AND ((?4 IS NULL AND rv.scope_repo_id IS NULL) OR rv.scope_repo_id = ?4)
           AND (?5 IS NULL OR rv.subject_entity_id = ?5)",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        query.scope.namespace.as_str(),
        query.scope.domain.as_deref(),
        query.scope.workspace_id.as_deref(),
        query.scope.repo_id.as_deref(),
        query.subject_entity_id.as_ref().map(|id| id.as_str()),
    ])?;

    let mut best = BestRows::new(query.limit);
    while let Some(row) = rows.next()? {
        let relation_version_id = row.get::<_, String>(0)?;
        let subject_entity_id = row.get::<_, String>(1)?;
        let object_anchor_raw = row.get::<_, String>(3)?;
        let claim_id = row.get::<_, Option<String>>(8)?;
        let source_episode_id = row.get::<_, Option<String>>(9)?;
        let searchable = format!(
            "{} {} {} {} {}",
            row.get::<_, String>(2)?,
            subject_entity_id,
            object_anchor_raw,
            optional_search_token(claim_id.as_deref()),
            optional_search_token(source_episode_id.as_deref())
        );
        let recorded_at = row.get::<_, String>(12)?;
        let Some(score) = filter.score(&searchable, &recorded_at) else {
            continue;
        };
        let valid_from = row.get::<_, Option<String>>(10)?;
        let state = filter.as_known_then(
            VersionState {
                valid_to: row.get(11)?,
                preferred_open: row.get::<_, i32>(13)? != 0,
                freshness: row.get(21)?,
            },
            row.get::<_, Option<String>>(25)?.as_deref(),
        );
        if !filter.is_valid(valid_from.as_deref(), state.valid_to.as_deref()) {
            continue;
        }
        let rank = (score, state.preferred_open, recorded_at.clone());
        let Some(place) = best.place(&rank) else {
            continue;
        };

        best.insert(
            place,
            rank,
            ProjectionRelationVersion {
                relation_version_id: RelationVersionId::new(relation_version_id.clone()),
                subject_entity_id: EntityId::new(subject_entity_id),
                predicate: row.get(2)?,
                object_anchor: decode_json_value(
                    "relation_versions",
                    &relation_version_id,
                    "object_anchor",
                    &object_anchor_raw,
                )?,
                scope_key: decode_scope_key(row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?),
                claim_id: claim_id.map(ClaimId::new),
                source_episode_id: source_episode_id.map(EpisodeId::new),
                valid_from,
                valid_to: state.valid_to,
                recorded_at,
                preferred_open: state.preferred_open,
                supersedes_relation_version_id: row
                    .get::<_, Option<String>>(14)?
                    .map(RelationVersionId::new),
                contradiction_status: row.get(15)?,
                source_confidence: row.get(16)?,
                projection_family: row.get(17)?,
                source_envelope_id: EnvelopeId::new(row.get::<_, String>(18)?),
                source_authority: row.get(19)?,
                trace_id: row.get(20)?,
                freshness: state.freshness,
                metadata: decode_optional_json_value(
                    "relation_versions",
                    &relation_version_id,
                    "metadata",
                    row.get(22)?,
                )?,
                source_exported_at: row.get(23)?,
                transformed_at: row.get(24)?,
            },
        );
    }

    Ok(best.into_rows())
}

/// Query imported episode rows with full scope and recorded-time filters.
pub(crate) fn query_episode_rows(
    conn: &rusqlite::Connection,
    query: &ProjectionQuery,
) -> Result<Vec<ProjectionEpisode>, MemoryError> {
    if query.limit == 0 {
        return Ok(Vec::new());
    }

    let filter = RowFilter::new(query);
    let mut stmt = conn.prepare(
        "SELECT el.episode_id, el.document_id, el.cause_ids, el.effect_type, el.outcome,
                el.confidence, el.experiment_id, el.source_envelope_id, el.source_authority,
                el.trace_id, el.recorded_at, el.metadata,
                pil.scope_namespace, pil.scope_domain, pil.scope_workspace_id, pil.scope_repo_id,
                pil.source_exported_at, pil.transformed_at
         FROM episode_links el
         JOIN projection_import_log pil
           ON pil.source_envelope_id = el.source_envelope_id
          AND pil.imported_at = el.recorded_at
         WHERE pil.scope_namespace = ?1
           AND NOT EXISTS (
               SELECT 1 FROM forgetting_artifact_invalidations fai
               WHERE fai.surface_kind = 'episode' AND fai.artifact_id = el.episode_id
           )
           AND ((?2 IS NULL AND pil.scope_domain IS NULL) OR pil.scope_domain = ?2)
           AND ((?3 IS NULL AND pil.scope_workspace_id IS NULL) OR pil.scope_workspace_id = ?3)
           AND ((?4 IS NULL AND pil.scope_repo_id IS NULL) OR pil.scope_repo_id = ?4)",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        query.scope.namespace.as_str(),
        query.scope.domain.as_deref(),
        query.scope.workspace_id.as_deref(),
        query.scope.repo_id.as_deref(),
    ])?;

    let mut best = BestRows::new(query.limit);
    while let Some(row) = rows.next()? {
        let episode_id = row.get::<_, String>(0)?;
        let cause_ids_raw = row.get::<_, String>(2)?;
        let searchable = format!(
            "{} {} {} {}",
            row.get::<_, String>(1)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            cause_ids_raw
        );
        let recorded_at = row.get::<_, String>(10)?;
        let Some(score) = filter.score(&searchable, &recorded_at) else {
            continue;
        };
        let rank = (score, false, recorded_at.clone());
        let Some(place) = best.place(&rank) else {
            continue;
        };

        best.insert(
            place,
            rank,
            ProjectionEpisode {
                episode_id: EpisodeId::new(episode_id.clone()),
                document_id: row.get(1)?,
                cause_ids: decode_string_vec(
                    "episode_links",
                    &episode_id,
                    "cause_ids",
                    &cause_ids_raw,
                )?,
                effect_type: row.get(3)?,
                outcome: row.get(4)?,
                confidence: row.get(5)?,
                experiment_id: row.get(6)?,
                scope_key: decode_scope_key(row.get(12)?, row.get(13)?, row.get(14)?, row.get(15)?),
                source_envelope_id: EnvelopeId::new(row.get::<_, String>(7)?),
                source_authority: row.get(8)?,
                trace_id: row.get(9)?,
                recorded_at,
                metadata: decode_optional_json_value(
                    "episode_links",
                    &episode_id,
                    "metadata",
                    row.get(11)?,
                )?,
                source_exported_at: row.get(16)?,
                transformed_at: row.get(17)?,
            },
        );
    }

    Ok(best.into_rows())
}

/// Query imported alias rows with full scope and recorded-time filters.
pub(crate) fn query_entity_aliases(
    conn: &rusqlite::Connection,
    query: &ProjectionQuery,
) -> Result<Vec<ProjectionEntityAlias>, MemoryError> {
    if query.limit == 0 {
        return Ok(Vec::new());
    }

    let filter = RowFilter::new(query);
    let mut stmt = conn.prepare(
        "SELECT ea.canonical_entity_id, ea.alias_text, ea.alias_source, ea.match_evidence,
                ea.confidence, ea.merge_decision, ea.scope_namespace, ea.scope_domain,
                ea.scope_workspace_id, ea.scope_repo_id, ea.review_state,
                ea.is_human_confirmed, ea.is_human_confirmed_final,
                ea.superseded_by_entity_id, ea.split_from_entity_id,
                ea.source_envelope_id, ea.recorded_at,
                pil.source_exported_at, pil.transformed_at
         FROM entity_aliases ea
         LEFT JOIN projection_import_log pil
           ON pil.source_envelope_id = ea.source_envelope_id
          AND pil.imported_at = ea.recorded_at
         WHERE ea.scope_namespace = ?1
           AND NOT EXISTS (
               SELECT 1 FROM forgetting_artifact_invalidations fai
               WHERE fai.surface_kind IN ('entity', 'entity_alias')
                 AND fai.artifact_id = ea.canonical_entity_id
           )
           AND ((?2 IS NULL AND ea.scope_domain IS NULL) OR ea.scope_domain = ?2)
           AND ((?3 IS NULL AND ea.scope_workspace_id IS NULL) OR ea.scope_workspace_id = ?3)
           AND ((?4 IS NULL AND ea.scope_repo_id IS NULL) OR ea.scope_repo_id = ?4)
           AND (?5 IS NULL OR ea.canonical_entity_id = ?5)",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        query.scope.namespace.as_str(),
        query.scope.domain.as_deref(),
        query.scope.workspace_id.as_deref(),
        query.scope.repo_id.as_deref(),
        query.canonical_entity_id.as_ref().map(|id| id.as_str()),
    ])?;

    let mut best = BestRows::new(query.limit);
    while let Some(row) = rows.next()? {
        let canonical_entity_id = row.get::<_, String>(0)?;
        let searchable = format!(
            "{} {} {}",
            row.get::<_, String>(1)?,
            canonical_entity_id,
            row.get::<_, String>(2)?
        );
        let recorded_at = row.get::<_, String>(16)?;
        let Some(score) = filter.score(&searchable, &recorded_at) else {
            continue;
        };
        let rank = (score, row.get::<_, i32>(12)? != 0, recorded_at.clone());
        let Some(place) = best.place(&rank) else {
            continue;
        };

        best.insert(
            place,
            rank,
            ProjectionEntityAlias {
                canonical_entity_id: EntityId::new(canonical_entity_id.clone()),
                alias_text: row.get(1)?,
                alias_source: row.get(2)?,
                match_evidence: decode_optional_json_value(
                    "entity_aliases",
                    &canonical_entity_id,
                    "match_evidence",
                    row.get(3)?,
                )?,
                confidence: row.get(4)?,
                merge_decision: row.get(5)?,
                scope_key: decode_scope_key(row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?),
                review_state: row.get(10)?,
                is_human_confirmed: row.get::<_, i32>(11)? != 0,
                is_human_confirmed_final: row.get::<_, i32>(12)? != 0,
                superseded_by_entity_id: row.get::<_, Option<String>>(13)?.map(EntityId::new),
                split_from_entity_id: row.get::<_, Option<String>>(14)?.map(EntityId::new),
                source_envelope_id: EnvelopeId::new(row.get::<_, String>(15)?),
                recorded_at,
                source_exported_at: row.get(17)?,
                transformed_at: row.get(18)?,
            },
        );
    }

    Ok(best.into_rows())
}

/// Query imported evidence-reference rows with full scope and recorded-time filters.
pub(crate) fn query_evidence_refs(
    conn: &rusqlite::Connection,
    query: &ProjectionQuery,
) -> Result<Vec<ProjectionEvidenceRef>, MemoryError> {
    if query.limit == 0 {
        return Ok(Vec::new());
    }

    let filter = RowFilter::new(query);
    let mut stmt = conn.prepare(
        "SELECT er.claim_id, er.claim_version_id, er.fetch_handle, er.source_authority,
                er.source_envelope_id, er.recorded_at, er.metadata,
                pil.scope_namespace, pil.scope_domain, pil.scope_workspace_id, pil.scope_repo_id,
                pil.source_exported_at, pil.transformed_at
         FROM evidence_refs er
         JOIN projection_import_log pil
           ON pil.source_envelope_id = er.source_envelope_id
          AND pil.imported_at = er.recorded_at
         WHERE pil.scope_namespace = ?1
           AND NOT EXISTS (
               SELECT 1 FROM forgetting_artifact_invalidations fai
               WHERE fai.surface_kind = 'evidence_ref'
                 AND fai.artifact_id = er.fetch_handle
           )
           AND ((?2 IS NULL AND pil.scope_domain IS NULL) OR pil.scope_domain = ?2)
           AND ((?3 IS NULL AND pil.scope_workspace_id IS NULL) OR pil.scope_workspace_id = ?3)
           AND ((?4 IS NULL AND pil.scope_repo_id IS NULL) OR pil.scope_repo_id = ?4)
           AND (?5 IS NULL OR er.claim_id = ?5)
           AND (?6 IS NULL OR er.claim_version_id = ?6)",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        query.scope.namespace.as_str(),
        query.scope.domain.as_deref(),
        query.scope.workspace_id.as_deref(),
        query.scope.repo_id.as_deref(),
        query.claim_id.as_ref().map(|id| id.as_str()),
        query.claim_version_id.as_ref().map(|id| id.as_str()),
    ])?;

    let mut best = BestRows::new(query.limit);
    while let Some(row) = rows.next()? {
        let claim_id = row.get::<_, String>(0)?;
        let claim_version_id = row.get::<_, Option<String>>(1)?;
        let fetch_handle = row.get::<_, String>(2)?;
        let searchable = format!(
            "{} {} {}",
            claim_id,
            optional_search_token(claim_version_id.as_deref()),
            fetch_handle
        );
        let recorded_at = row.get::<_, String>(5)?;
        let Some(score) = filter.score(&searchable, &recorded_at) else {
            continue;
        };
        let rank = (score, false, recorded_at.clone());
        let Some(place) = best.place(&rank) else {
            continue;
        };

        best.insert(
            place,
            rank,
            ProjectionEvidenceRef {
                claim_id: ClaimId::new(claim_id),
                claim_version_id: claim_version_id.map(ClaimVersionId::new),
                fetch_handle,
                source_authority: row.get(3)?,
                source_envelope_id: EnvelopeId::new(row.get::<_, String>(4)?),
                scope_key: decode_scope_key(row.get(7)?, row.get(8)?, row.get(9)?, row.get(10)?),
                recorded_at,
                metadata: decode_optional_json_value(
                    "evidence_refs",
                    &row.get::<_, String>(4)?,
                    "metadata",
                    row.get(6)?,
                )?,
                source_exported_at: row.get(11)?,
                transformed_at: row.get(12)?,
            },
        );
    }

    Ok(best.into_rows())
}

/// Query projection import log entries.
pub(crate) fn query_projection_import_log(
    conn: &rusqlite::Connection,
    scope_namespace: Option<&str>,
    limit: usize,
) -> Result<Vec<ProjectionImportLogRow>, MemoryError> {
    let sql = if let Some(ns) = scope_namespace {
        let mut stmt = conn.prepare(
            "SELECT batch_id, source_envelope_id, schema_version, export_schema_version,
                    content_digest, source_authority, scope_namespace, scope_domain,
                    scope_workspace_id, scope_repo_id, trace_id, record_count,
                    claim_count, relation_count, episode_count, alias_count, evidence_count,
                    status, source_exported_at, transformed_at, imported_at,
                    source_run_id, comparability_snapshot_version, direct_write, failure_reason,
                    evidence_bundle_id, evidence_bundle_json, episode_bundle_id, episode_bundle_json,
                    execution_context_json, kernel_payload_json
             FROM projection_import_log
             WHERE scope_namespace = ?1
             ORDER BY imported_at DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![ns, limit as i64], map_import_log_row)?
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(rows);
    } else {
        "SELECT batch_id, source_envelope_id, schema_version, export_schema_version,
                content_digest, source_authority, scope_namespace, scope_domain,
                scope_workspace_id, scope_repo_id, trace_id, record_count,
                claim_count, relation_count, episode_count, alias_count, evidence_count,
                status, source_exported_at, transformed_at, imported_at,
                source_run_id, comparability_snapshot_version, direct_write, failure_reason,
                evidence_bundle_id, evidence_bundle_json, episode_bundle_id, episode_bundle_json,
                execution_context_json, kernel_payload_json
         FROM projection_import_log
         ORDER BY imported_at DESC LIMIT ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(rusqlite::params![limit as i64], map_import_log_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn latest_rebuildable_kernel_projection_import(
    conn: &rusqlite::Connection,
    scope: &ScopeKey,
) -> Result<Option<ProjectionImportLogRow>, MemoryError> {
    let mut stmt = conn.prepare(
        "SELECT batch_id, source_envelope_id, schema_version, export_schema_version,
                content_digest, source_authority, scope_namespace, scope_domain,
                scope_workspace_id, scope_repo_id, trace_id, record_count,
                claim_count, relation_count, episode_count, alias_count, evidence_count,
                status, source_exported_at, transformed_at, imported_at,
                source_run_id, comparability_snapshot_version, direct_write, failure_reason,
                evidence_bundle_id, evidence_bundle_json, episode_bundle_id, episode_bundle_json,
                execution_context_json, kernel_payload_json
         FROM projection_import_log
         WHERE scope_namespace = ?1
           AND ((?2 IS NULL AND scope_domain IS NULL) OR scope_domain = ?2)
           AND ((?3 IS NULL AND scope_workspace_id IS NULL) OR scope_workspace_id = ?3)
           AND ((?4 IS NULL AND scope_repo_id IS NULL) OR scope_repo_id = ?4)
           AND status = 'complete'
           AND kernel_payload_json IS NOT NULL
         ORDER BY imported_at DESC
         LIMIT 1",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        scope.namespace.as_str(),
        scope.domain.as_deref(),
        scope.workspace_id.as_deref(),
        scope.repo_id.as_deref(),
    ])?;
    match rows.next()? {
        Some(row) => Ok(Some(map_import_log_row(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn query_projection_import_failures(
    conn: &rusqlite::Connection,
    scope_namespace: Option<&str>,
    limit: usize,
) -> Result<Vec<ProjectionImportFailureRow>, MemoryError> {
    let sql = if let Some(ns) = scope_namespace {
        let mut stmt = conn.prepare(
            "SELECT failure_id, source_envelope_id, schema_version, export_schema_version,
                    content_digest, source_authority, scope_namespace, scope_domain,
                    scope_workspace_id, scope_repo_id, trace_id, record_count,
                    error_kind, error_message, source_exported_at, transformed_at, failed_at,
                    source_run_id, comparability_snapshot_version, direct_write,
                    evidence_bundle_id, evidence_bundle_json, episode_bundle_id, episode_bundle_json,
                    execution_context_json, kernel_payload_json
             FROM projection_import_failures
             WHERE scope_namespace = ?1
             ORDER BY failed_at DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![ns, limit as i64], map_import_failure_row)?
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(rows);
    } else {
        "SELECT failure_id, source_envelope_id, schema_version, export_schema_version,
                content_digest, source_authority, scope_namespace, scope_domain,
                scope_workspace_id, scope_repo_id, trace_id, record_count,
                error_kind, error_message, source_exported_at, transformed_at, failed_at,
                source_run_id, comparability_snapshot_version, direct_write,
                evidence_bundle_id, evidence_bundle_json, episode_bundle_id, episode_bundle_json,
                execution_context_json, kernel_payload_json
         FROM projection_import_failures
         ORDER BY failed_at DESC LIMIT ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(rusqlite::params![limit as i64], map_import_failure_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn map_import_log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectionImportLogRow> {
    Ok(ProjectionImportLogRow {
        batch_id: row.get(0)?,
        source_envelope_id: row.get(1)?,
        schema_version: row.get(2)?,
        export_schema_version: row.get(3)?,
        content_digest: row.get(4)?,
        source_authority: row.get(5)?,
        scope_namespace: row.get(6)?,
        scope_domain: row.get(7)?,
        scope_workspace_id: row.get(8)?,
        scope_repo_id: row.get(9)?,
        trace_id: row.get(10)?,
        record_count: row.get::<_, i64>(11)? as usize,
        claim_count: row.get::<_, i64>(12)? as usize,
        relation_count: row.get::<_, i64>(13)? as usize,
        episode_count: row.get::<_, i64>(14)? as usize,
        alias_count: row.get::<_, i64>(15)? as usize,
        evidence_count: row.get::<_, i64>(16)? as usize,
        status: row.get(17)?,
        source_exported_at: row.get(18)?,
        transformed_at: row.get(19)?,
        imported_at: row.get(20)?,
        source_run_id: row.get(21)?,
        comparability_snapshot_version: row.get(22)?,
        direct_write: row.get::<_, i64>(23)? != 0,
        failure_reason: row.get(24)?,
        evidence_bundle_id: row.get(25)?,
        evidence_bundle_json: row.get(26)?,
        episode_bundle_id: row.get(27)?,
        episode_bundle_json: row.get(28)?,
        execution_context_json: row.get(29)?,
        kernel_payload_json: row.get(30)?,
    })
}

fn map_import_failure_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectionImportFailureRow> {
    Ok(ProjectionImportFailureRow {
        failure_id: row.get(0)?,
        source_envelope_id: row.get(1)?,
        schema_version: row.get(2)?,
        export_schema_version: row.get(3)?,
        content_digest: row.get(4)?,
        source_authority: row.get(5)?,
        scope_namespace: row.get(6)?,
        scope_domain: row.get(7)?,
        scope_workspace_id: row.get(8)?,
        scope_repo_id: row.get(9)?,
        trace_id: row.get(10)?,
        record_count: row.get::<_, i64>(11)? as usize,
        error_kind: row.get(12)?,
        error_message: row.get(13)?,
        source_exported_at: row.get(14)?,
        transformed_at: row.get(15)?,
        failed_at: row.get(16)?,
        source_run_id: row.get(17)?,
        comparability_snapshot_version: row.get(18)?,
        direct_write: row.get::<_, i64>(19)? != 0,
        evidence_bundle_id: row.get(20)?,
        evidence_bundle_json: row.get(21)?,
        episode_bundle_id: row.get(22)?,
        episode_bundle_json: row.get(23)?,
        execution_context_json: row.get(24)?,
        kernel_payload_json: row.get(25)?,
    })
}

/// Flat row struct for inserting claim versions.
pub(crate) struct ClaimVersionRow {
    pub claim_version_id: String,
    pub claim_id: String,
    pub claim_state: String,
    pub projection_family: String,
    pub subject_entity_id: String,
    pub predicate: String,
    pub object_anchor: String,
    pub scope_namespace: String,
    pub scope_domain: Option<String>,
    pub scope_workspace_id: Option<String>,
    pub scope_repo_id: Option<String>,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub recorded_at: String,
    pub preferred_open: bool,
    pub source_envelope_id: String,
    pub source_authority: String,
    pub trace_id: Option<String>,
    pub freshness: String,
    pub contradiction_status: String,
    pub supersedes_claim_version_id: Option<String>,
    pub content: String,
    pub confidence: f32,
    pub content_digest: Option<String>,
    pub metadata: Option<String>,
}

/// Flat row struct for inserting relation versions.
pub(crate) struct RelationVersionRow {
    pub relation_version_id: String,
    pub subject_entity_id: String,
    pub predicate: String,
    pub object_anchor: String,
    pub scope_namespace: String,
    pub scope_domain: Option<String>,
    pub scope_workspace_id: Option<String>,
    pub scope_repo_id: Option<String>,
    pub claim_id: Option<String>,
    pub source_episode_id: Option<String>,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub recorded_at: String,
    pub preferred_open: bool,
    pub supersedes_relation_version_id: Option<String>,
    pub contradiction_status: String,
    pub source_confidence: f32,
    pub projection_family: String,
    pub source_envelope_id: String,
    pub source_authority: String,
    pub trace_id: Option<String>,
    pub freshness: String,
    pub metadata: Option<String>,
}

/// Flat row struct for inserting entity aliases.
pub(crate) struct EntityAliasRow {
    pub canonical_entity_id: String,
    pub alias_text: String,
    pub alias_source: String,
    pub match_evidence: Option<String>,
    pub confidence: f32,
    pub merge_decision: String,
    pub scope_namespace: String,
    pub scope_domain: Option<String>,
    pub scope_workspace_id: Option<String>,
    pub scope_repo_id: Option<String>,
    pub review_state: String,
    pub is_human_confirmed: bool,
    pub is_human_confirmed_final: bool,
    pub superseded_by_entity_id: Option<String>,
    pub split_from_entity_id: Option<String>,
    pub source_envelope_id: String,
    pub recorded_at: String,
}

/// Flat row struct for inserting evidence refs.
pub(crate) struct EvidenceRefRow {
    pub claim_id: String,
    pub claim_version_id: Option<String>,
    pub fetch_handle: String,
    pub source_authority: String,
    pub source_envelope_id: String,
    pub recorded_at: String,
    pub metadata: Option<String>,
}

/// Flat row struct for episode links.
pub(crate) struct EpisodeLinkRow {
    pub episode_id: String,
    pub document_id: String,
    pub cause_ids: String,
    pub effect_type: String,
    pub outcome: String,
    pub confidence: f32,
    pub experiment_id: Option<String>,
    pub source_envelope_id: String,
    pub source_authority: String,
    pub trace_id: Option<String>,
    pub recorded_at: String,
    pub metadata: Option<String>,
}

/// Flat row struct for projection import log.
#[derive(Clone)]
pub(crate) struct ProjectionImportLogRow {
    pub batch_id: String,
    pub source_envelope_id: String,
    pub schema_version: String,
    pub export_schema_version: Option<String>,
    pub content_digest: String,
    pub source_authority: String,
    pub scope_namespace: String,
    pub scope_domain: Option<String>,
    pub scope_workspace_id: Option<String>,
    pub scope_repo_id: Option<String>,
    pub trace_id: Option<String>,
    pub record_count: usize,
    pub claim_count: usize,
    pub relation_count: usize,
    pub episode_count: usize,
    pub alias_count: usize,
    pub evidence_count: usize,
    pub status: String,
    pub source_exported_at: Option<String>,
    pub transformed_at: Option<String>,
    pub imported_at: String,
    pub source_run_id: Option<String>,
    pub comparability_snapshot_version: Option<String>,
    pub direct_write: bool,
    pub failure_reason: Option<String>,
    pub evidence_bundle_id: Option<String>,
    pub evidence_bundle_json: Option<String>,
    pub episode_bundle_id: Option<String>,
    pub episode_bundle_json: Option<String>,
    pub execution_context_json: Option<String>,
    pub kernel_payload_json: Option<String>,
}

/// Durable failed projection import receipt.
pub(crate) struct ProjectionImportFailureRow {
    pub failure_id: String,
    pub source_envelope_id: String,
    pub schema_version: String,
    pub export_schema_version: Option<String>,
    pub content_digest: String,
    pub source_authority: String,
    pub scope_namespace: String,
    pub scope_domain: Option<String>,
    pub scope_workspace_id: Option<String>,
    pub scope_repo_id: Option<String>,
    pub trace_id: Option<String>,
    pub record_count: usize,
    pub error_kind: String,
    pub error_message: String,
    pub source_exported_at: Option<String>,
    pub transformed_at: Option<String>,
    pub failed_at: String,
    pub source_run_id: Option<String>,
    pub comparability_snapshot_version: Option<String>,
    pub direct_write: bool,
    pub evidence_bundle_id: Option<String>,
    pub evidence_bundle_json: Option<String>,
    pub episode_bundle_id: Option<String>,
    pub episode_bundle_json: Option<String>,
    pub execution_context_json: Option<String>,
    pub kernel_payload_json: Option<String>,
}
