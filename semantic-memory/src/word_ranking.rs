//! Puts the word-search hits of several tables into one order.
//!
//! Facts, document parts, messages and episodes each have their own full-text
//! table. A BM25 score depends on the statistics of its table, so scores of two
//! tables can't be compared. What can be compared is which words of the
//! question a hit contains, and how rare those words are in the whole store.

use crate::error::MemoryError;
use crate::search::Bm25Hit;
use rusqlite::Connection;
use std::collections::HashSet;

/// The hits of one full-text table, best first, each with its FTS row id.
pub(crate) struct TableHits {
    pub fts_table: &'static str,
    pub rowid_map: &'static str,
    pub hits: Vec<(i64, Bm25Hit)>,
}

/// Merge the lists. Each keeps its own BM25 order; where two lists meet, the hit
/// that contains more of the question goes first, with rare words counting for
/// more than common ones.
pub(crate) fn merge_by_matched_words(
    conn: &Connection,
    sanitized_query: &str,
    mut tables: Vec<TableHits>,
) -> Result<Vec<Bm25Hit>, MemoryError> {
    tables.retain(|table| !table.hits.is_empty());
    if tables.len() < 2 {
        return Ok(tables
            .into_iter()
            .flat_map(|table| table.hits)
            .map(|(_, hit)| hit)
            .collect());
    }

    let coverage = matched_word_weight(conn, sanitized_query, &tables)?;
    let total = tables.iter().map(|table| table.hits.len()).sum();
    let mut queues: Vec<_> = tables
        .into_iter()
        .zip(coverage)
        .map(|(table, weights)| {
            table
                .hits
                .into_iter()
                .zip(weights)
                .enumerate()
                .map(|(place, ((_, hit), weight))| (weight, place, hit))
                .collect::<std::collections::VecDeque<_>>()
        })
        .collect();

    let mut merged = Vec::with_capacity(total);
    loop {
        // On a tie the better place in its own table wins, then the table order.
        let next = queues
            .iter()
            .enumerate()
            .filter_map(|(index, queue)| {
                queue
                    .front()
                    .map(|(weight, place, _)| (index, *weight, *place))
            })
            .min_by(|a, b| b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)));
        let Some((index, _, _)) = next else {
            return Ok(merged);
        };
        merged.extend(queues[index].pop_front().map(|(_, _, hit)| hit));
    }
}

/// For every hit, the summed weight of the question's words that it contains.
fn matched_word_weight(
    conn: &Connection,
    sanitized_query: &str,
    tables: &[TableHits],
) -> Result<Vec<Vec<f64>>, MemoryError> {
    let mut rows_in_store = 0i64;
    for table in tables {
        rows_in_store += conn.query_row(
            &format!("SELECT COUNT(*) FROM {}", table.rowid_map),
            [],
            |row| row.get::<_, i64>(0),
        )?;
    }
    let mut weights: Vec<Vec<f64>> = tables.iter().map(|t| vec![0.0; t.hits.len()]).collect();

    // `sanitize_fts_query` joins quoted words with OR.
    let mut seen = HashSet::new();
    for word in sanitized_query.split(" OR ") {
        if !seen.insert(word.to_lowercase()) {
            continue;
        }
        let mut rows_with_word = 0i64;
        let mut matched = Vec::with_capacity(tables.len());
        for table in tables {
            // One pass over the rows that contain the word gives both how common
            // it is and which of the hits contain it.
            let hit_rows: Vec<String> = table.hits.iter().map(|(id, _)| id.to_string()).collect();
            let sql = format!(
                "SELECT COUNT(*), GROUP_CONCAT(rowid) FILTER (WHERE rowid IN ({}))
                 FROM {table} WHERE {table} MATCH ?1",
                hit_rows.join(","),
                table = table.fts_table,
            );
            let (count, rows) = conn.query_row(&sql, [word], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            rows_with_word += count;
            matched.push(
                rows.unwrap_or_default()
                    .split(',')
                    .filter_map(|id| id.parse::<i64>().ok())
                    .collect::<HashSet<_>>(),
            );
        }
        let without = (rows_in_store - rows_with_word).max(0) as f64;
        let word_weight = (1.0 + (without + 0.5) / (rows_with_word as f64 + 0.5)).ln();
        for ((table, matched), weights) in tables.iter().zip(&matched).zip(&mut weights) {
            for ((row_id, _), weight) in table.hits.iter().zip(weights) {
                if matched.contains(row_id) {
                    *weight += word_weight;
                }
            }
        }
    }
    Ok(weights)
}
