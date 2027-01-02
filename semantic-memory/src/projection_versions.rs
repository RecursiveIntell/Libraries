//! Closes the version of an imported claim or relation that a newer one replaces.
//!
//! A version without an end date holds until something replaces it. When the
//! replacement arrives and names it, the old one ends where the new one starts.
//! Any other overlap stays an import error.

use crate::error::MemoryError;
use crate::projection_storage::{ClaimVersionRow, RelationVersionRow};
use chrono::{DateTime, Utc};
use rusqlite::{types::ToSql, OptionalExtension, Transaction};
use std::collections::{HashMap, HashSet};

/// Freshness of a version that a newer one has closed.
pub(crate) const REPLACED: &str = "superseded";

pub(crate) trait VersionRow {
    const TABLE: &'static str;
    const ID_COLUMN: &'static str;

    fn id(&self) -> &str;
    fn replaces(&self) -> Option<&str>;
    fn valid_from(&self) -> Option<&str>;
    fn is_preferred(&self) -> bool;
    /// Preferred and without an end.
    fn is_open(&self) -> bool;
    fn close(&mut self, at: &str);
    /// What the row is about: two versions of one thing agree on all of it.
    fn subject(&self) -> Vec<(&'static str, Option<String>)>;
}

impl VersionRow for ClaimVersionRow {
    const TABLE: &'static str = "claim_versions";
    const ID_COLUMN: &'static str = "claim_version_id";

    fn id(&self) -> &str {
        &self.claim_version_id
    }
    fn replaces(&self) -> Option<&str> {
        self.supersedes_claim_version_id.as_deref()
    }
    fn valid_from(&self) -> Option<&str> {
        self.valid_from.as_deref()
    }
    fn is_preferred(&self) -> bool {
        self.preferred_open
    }
    fn is_open(&self) -> bool {
        self.preferred_open && self.valid_to.is_none()
    }
    fn close(&mut self, at: &str) {
        self.valid_to = Some(at.to_string());
        self.preferred_open = false;
        self.freshness = REPLACED.to_string();
    }
    fn subject(&self) -> Vec<(&'static str, Option<String>)> {
        vec![("claim_id", Some(self.claim_id.clone()))]
    }
}

impl VersionRow for RelationVersionRow {
    const TABLE: &'static str = "relation_versions";
    const ID_COLUMN: &'static str = "relation_version_id";

    fn id(&self) -> &str {
        &self.relation_version_id
    }
    fn replaces(&self) -> Option<&str> {
        self.supersedes_relation_version_id.as_deref()
    }
    fn valid_from(&self) -> Option<&str> {
        self.valid_from.as_deref()
    }
    fn is_preferred(&self) -> bool {
        self.preferred_open
    }
    fn is_open(&self) -> bool {
        self.preferred_open && self.valid_to.is_none()
    }
    fn close(&mut self, at: &str) {
        self.valid_to = Some(at.to_string());
        self.preferred_open = false;
        self.freshness = REPLACED.to_string();
    }
    /// Without the object, because a new version may well change it.
    fn subject(&self) -> Vec<(&'static str, Option<String>)> {
        vec![
            ("subject_entity_id", Some(self.subject_entity_id.clone())),
            ("predicate", Some(self.predicate.clone())),
            ("scope_namespace", Some(self.scope_namespace.clone())),
            ("scope_domain", self.scope_domain.clone()),
            ("scope_workspace_id", self.scope_workspace_id.clone()),
            ("scope_repo_id", self.scope_repo_id.clone()),
            ("projection_family", Some(self.projection_family.clone())),
        ]
    }
}

/// An incoming version that names the one it replaces.
pub(crate) struct Replacement {
    replaced_id: String,
    subject: Vec<(&'static str, Option<String>)>,
    /// As the exporter wrote it, which becomes the end of the old version.
    starts_at: String,
}

impl Replacement {
    fn starts_after(&self, old_valid_from: Option<&str>) -> bool {
        match (
            parse(&self.starts_at),
            old_valid_from.map(|from| (from, parse(from))),
        ) {
            (Some(_), None) => true,
            (Some(new), Some((_, Some(old)))) => new > old,
            _ => false,
        }
    }
}

fn parse(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Close the replaced versions that came in the same batch, and return every
/// replacement so that the stored ones can be closed when the batch is written.
pub(crate) fn close_replaced_in_batch<R: VersionRow>(rows: &mut [R]) -> Vec<Replacement> {
    let replacements: Vec<Replacement> = rows
        .iter()
        .filter(|row| row.is_open())
        .filter_map(|row| {
            Some(Replacement {
                replaced_id: row.replaces()?.to_string(),
                subject: row.subject(),
                starts_at: row.valid_from()?.to_string(),
            })
        })
        .collect();
    let places: HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .map(|(place, row)| (row.id().to_string(), place))
        .collect();
    for replacement in &replacements {
        let Some(&place) = places.get(&replacement.replaced_id) else {
            continue;
        };
        let row = &mut rows[place];
        if row.is_open()
            && row.subject() == replacement.subject
            && replacement.starts_after(row.valid_from())
        {
            row.close(&replacement.starts_at);
        }
    }
    replacements
}

/// The ids of the versions that claim to be the one that holds.
pub(crate) fn open_version_ids<R: VersionRow>(rows: &[R]) -> HashSet<&str> {
    rows.iter()
        .filter(|row| row.is_preferred())
        .map(VersionRow::id)
        .collect()
}

/// Close the replaced versions that were stored by an earlier import.
pub(crate) fn close_replaced_in_store<R: VersionRow>(
    tx: &Transaction<'_>,
    replacements: &[Replacement],
) -> Result<(), MemoryError> {
    for replacement in replacements {
        let mut params: Vec<&dyn ToSql> = vec![&replacement.replaced_id];
        let mut same_subject = String::new();
        for (column, value) in &replacement.subject {
            params.push(value);
            same_subject.push_str(&format!(" AND {column} IS ?{}", params.len()));
        }
        let old_valid_from: Option<Option<String>> = tx
            .query_row(
                &format!(
                    "SELECT valid_from FROM {} WHERE {} = ?1
                       AND preferred_open = 1 AND valid_to IS NULL{same_subject}",
                    R::TABLE,
                    R::ID_COLUMN
                ),
                &*params,
                |row| row.get(0),
            )
            .optional()?;
        if old_valid_from.is_some_and(|from| replacement.starts_after(from.as_deref())) {
            tx.execute(
                &format!(
                    "UPDATE {} SET valid_to = ?2, preferred_open = 0, freshness = '{REPLACED}'
                     WHERE {} = ?1",
                    R::TABLE,
                    R::ID_COLUMN
                ),
                [&replacement.replaced_id, &replacement.starts_at],
            )?;
        }
    }
    Ok(())
}
