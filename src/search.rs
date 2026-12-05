use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use chrono::{NaiveDate, SecondsFormat};
use regex::Regex;
use rusqlite::types::Value;
use rusqlite::{Connection, Row, params, params_from_iter};
use serde_json::{Value as JsonValue, json};
use thiserror::Error;

use crate::config::Settings;
use crate::db;
use crate::utils::{now_iso, parse_iso};

const MARK_START: char = '\u{0001}';
const MARK_END: char = '\u{0002}';
const SNIPPET_TOKENS: i64 = 36;

#[derive(Debug, Error)]
pub enum SearchError {
    #[error("{0}")]
    Query(String),
    #[error("{0}")]
    BadRequest(String),
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

#[derive(Debug, Clone)]
pub struct SearchParams {
    pub query: Option<String>,
    pub literal: bool,
    pub sender: Option<String>,
    pub folder: Option<String>,
    pub archive_id: Option<i64>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub has_attachments: Option<bool>,
    pub page: i64,
    pub per_page: i64,
}

#[derive(Debug, Clone)]
struct Filters {
    sender: Option<String>,
    folder: Option<String>,
    archive_id: Option<i64>,
    date_from: Option<String>,
    date_to_exclusive: Option<String>,
    has_attachments: Option<i64>,
}

impl Filters {
    fn from_params(params: &SearchParams) -> Result<Self, SearchError> {
        let parse_date = |input: Option<&str>, field: &str| {
            input.filter(|value| !value.is_empty()).map(|value| {
                NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| {
                    SearchError::BadRequest(format!("{field} must be an ISO date (YYYY-MM-DD)."))
                })
            }).transpose()
        };
        let date_from = parse_date(params.date_from.as_deref(), "date_from")?;
        let date_to = parse_date(params.date_to.as_deref(), "date_to")?;
        if date_from.zip(date_to).is_some_and(|(from, to)| from > to) {
            return Err(SearchError::BadRequest(
                "Start date must be on or before the end date.".to_string(),
            ));
        }
        let date_to_exclusive = date_to.map(|date| {
            date.succ_opt()
                .map(|next| next.format("%Y-%m-%dT00:00:00Z").to_string())
                .ok_or_else(|| SearchError::BadRequest("date_to is out of range.".to_string()))
        }).transpose()?;
        Ok(Self {
            sender: params.sender.as_ref().filter(|value| !value.is_empty()).cloned(),
            folder: params.folder.as_ref().filter(|value| !value.is_empty()).cloned(),
            archive_id: params.archive_id.filter(|value| *value > 0),
            date_from: date_from.map(|date| date.format("%Y-%m-%d").to_string()),
            date_to_exclusive,
            has_attachments: params.has_attachments.map(|value| if value { 1 } else { 0 }),
        })
    }

    fn clause(&self) -> String {
        let mut clauses = vec!["1 = 1".to_string()];
        if self.sender.is_some() {
            clauses.push(
                "(e.sender_address = ? COLLATE NOCASE OR e.sender_name = ? COLLATE NOCASE)"
                    .to_string(),
            );
        }
        if self.folder.is_some() {
            clauses.push("e.folder = ?".to_string());
        }
        if self.archive_id.is_some() {
            clauses.push("e.id IN (SELECT email_id FROM email_archives WHERE import_id = ?)".to_string());
        }
        if self.date_from.is_some() {
            clauses.push("e.date_utc >= ?".to_string());
        }
        if self.date_to_exclusive.is_some() {
            clauses.push("e.date_utc < ?".to_string());
        }
        if self.has_attachments.is_some() {
            clauses.push("e.has_attachments = ?".to_string());
        }
        clauses.join(" AND ")
    }

    fn values(&self) -> Vec<Value> {
        let mut values = Vec::new();
        if let Some(sender) = &self.sender {
            values.push(Value::Text(sender.clone()));
            values.push(Value::Text(sender.clone()));
        }
        if let Some(folder) = &self.folder {
            values.push(Value::Text(folder.clone()));
        }
        if let Some(archive_id) = self.archive_id {
            values.push(Value::Integer(archive_id));
        }
        if let Some(date_from) = &self.date_from {
            values.push(Value::Text(date_from.clone()));
        }
        if let Some(date_to) = &self.date_to_exclusive {
            values.push(Value::Text(date_to.clone()));
        }
        if let Some(has_attachments) = self.has_attachments {
            values.push(Value::Integer(has_attachments));
        }
        values
    }

    fn json(&self) -> JsonValue {
        json!({
            "sender": self.sender,
            "folder": self.folder,
            "archive_id": self.archive_id,
            "date_from": self.date_from,
            "date_to": self.date_to_exclusive.as_ref().map(|value| {
                // The API reports the original inclusive date.
                value.get(0..10).unwrap_or(value).to_string()
            }),
            "has_attachments": self.has_attachments.map(|value| value != 0),
        })
    }
}

#[derive(Debug, Clone)]
struct EmailRecord {
    id: i64,
    message_id: String,
    synthetic_message_id: i64,
    subject: String,
    sender_name: String,
    sender_address: String,
    recipients_to: String,
    recipients_cc: String,
    recipients_bcc: String,
    date_utc: Option<String>,
    folder: String,
    body_markdown: String,
    markdown_path: Option<String>,
    has_attachments: i64,
    attachment_count: i64,
    raw_size: i64,
    import_id: i64,
    source_name: String,
}

impl EmailRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            message_id: row.get("message_id")?,
            synthetic_message_id: row.get("synthetic_message_id")?,
            subject: row.get("subject")?,
            sender_name: row.get("sender_name")?,
            sender_address: row.get("sender_address")?,
            recipients_to: row.get("recipients_to")?,
            recipients_cc: row.get("recipients_cc")?,
            recipients_bcc: row.get("recipients_bcc")?,
            date_utc: row.get("date_utc")?,
            folder: row.get("folder")?,
            body_markdown: row.get("body_markdown")?,
            markdown_path: row.get("markdown_path")?,
            has_attachments: row.get("has_attachments")?,
            attachment_count: row.get("attachment_count")?,
            raw_size: row.get("raw_size")?,
            import_id: row.get("import_id")?,
            source_name: row
                .get::<_, Option<String>>("source_name")
                .ok()
                .flatten()
                .unwrap_or_default(),
        })
    }

    fn public_json(&self, include_body: bool) -> JsonValue {
        let subject = if self.subject.trim().is_empty() {
            "(no subject)".to_string()
        } else {
            self.subject.clone()
        };
        let date_display = self.date_utc.as_deref().and_then(|value| {
            parse_iso(Some(value)).map(|date| date.to_rfc3339_opts(SecondsFormat::Secs, true))
        });
        let mut result = json!({
            "id": self.id,
            "message_id": self.message_id,
            "synthetic_message_id": self.synthetic_message_id != 0,
            "subject": subject,
            "sender_name": self.sender_name,
            "sender_address": self.sender_address,
            "sender_initials": initials(&self.sender_name, &self.sender_address),
            "recipients_to": json_list(&self.recipients_to),
            "recipients_cc": json_list(&self.recipients_cc),
            "recipients_bcc": json_list(&self.recipients_bcc),
            "date_utc": self.date_utc,
            "date_display": date_display,
            "folder": self.folder,
            "has_attachments": self.has_attachments != 0,
            "attachment_count": self.attachment_count,
            "raw_size": self.raw_size,
            "import_id": self.import_id,
            "source_name": self.source_name,
            "markdown_path": self.markdown_path,
        });
        if include_body {
            result["body_markdown"] = JsonValue::String(self.body_markdown.clone());
        }
        result
    }
}

fn json_list(value: &str) -> Vec<String> {
    if value.trim().is_empty() {
        return Vec::new();
    }
    if let Ok(JsonValue::Array(items)) = serde_json::from_str::<JsonValue>(value) {
        return items
            .into_iter()
            .map(|item| match item {
                JsonValue::String(value) => value,
                other => other.to_string(),
            })
            .collect();
    }
    vec![value.to_string()]
}

fn initials(name: &str, address: &str) -> String {
    let source = if !name.trim().is_empty() { name } else { address };
    let parts: Vec<&str> = source
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '@' | '.' | '_' | '-'))
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return "?".to_string();
    }
    if parts.len() == 1 {
        return parts[0].chars().take(2).collect::<String>().to_uppercase();
    }
    let first = parts[0].chars().next().unwrap_or('?');
    let last = parts[parts.len() - 1].chars().next().unwrap_or('?');
    format!("{first}{last}").to_uppercase()
}

fn clean_snippet(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_space = false;
    for ch in value.chars() {
        if ch == MARK_START || ch == MARK_END {
            out.push(ch);
            last_space = false;
            continue;
        }
        if ch.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        out.push(ch);
        last_space = false;
    }
    out.trim().to_string()
}

fn contains_mark(value: &str) -> bool {
    value.contains(MARK_START) && value.contains(MARK_END)
}

fn markdown_regexes() -> &'static (Regex, Regex, Regex, Regex, Regex) {
    static REGEXES: OnceLock<(Regex, Regex, Regex, Regex, Regex)> = OnceLock::new();
    REGEXES.get_or_init(|| {
        (
            Regex::new(r"(?s)```.*?```").expect("code fence regex"),
            Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("image regex"),
            Regex::new(r"\[([^\]]+)\]\([^)]*\)").expect("link regex"),
            Regex::new(r"<[^>]+>").expect("tag regex"),
            Regex::new(r"(?m)^[#>\-\*\s]+").expect("heading regex"),
        )
    })
}

fn markdown_excerpt(markdown: &str, limit: usize) -> String {
    if markdown.trim().is_empty() {
        return String::new();
    }
    let (code, image, link, tag, heading) = markdown_regexes();
    let mut text = code.replace_all(markdown, " ").into_owned();
    text = image.replace_all(&text, " ").into_owned();
    text = link.replace_all(&text, "$1").into_owned();
    text = tag.replace_all(&text, " ").into_owned();
    text = heading.replace_all(&text, "").into_owned();
    for ch in ['*', '_', '`', '~'] {
        text = text.replace(ch, "");
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > limit {
        let mut truncated: String = text.chars().take(limit).collect();
        truncated = truncated.trim_end().to_string();
        truncated.push('…');
        truncated
    } else {
        text
    }
}

struct MatchInfo {
    kind: &'static str,
    location: &'static str,
    snippet: String,
    score: f64,
    attachment_id: Option<i64>,
    attachment_filename: Option<String>,
}

impl MatchInfo {
    fn json(&self) -> JsonValue {
        json!({
            "kind": self.kind,
            "location": self.location,
            "snippet": self.snippet,
            "score": self.score,
            "attachment_id": self.attachment_id,
            "attachment_filename": self.attachment_filename,
        })
    }
}

fn email_snippets(
    conn: &Connection,
    query: &str,
    ids: &[i64],
) -> Result<HashMap<i64, MatchInfo>, SearchError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT email_id,
            snippet(emails_fts, 1, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS subject_snip,
            snippet(emails_fts, 2, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS sender_snip,
            snippet(emails_fts, 3, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS recipients_snip,
            snippet(emails_fts, 4, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS folder_snip,
            snippet(emails_fts, 5, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS body_snip,
            bm25(emails_fts) AS score
         FROM emails_fts
         WHERE emails_fts MATCH ? AND email_id IN ({placeholders})"
    );
    let mut values: Vec<Value> = Vec::with_capacity(ids.len() + 1);
    values.push(Value::Text(query.to_string()));
    values.extend(ids.iter().map(|id| Value::Integer(*id)));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values.iter()))?;
    let mut result = HashMap::new();
    while let Some(row) = rows.next()? {
        let email_id: i64 = row.get("email_id")?;
        let options = [
            (
                "Body",
                clean_snippet(row.get::<_, String>("body_snip").unwrap_or_default().as_str()),
            ),
            (
                "Subject",
                clean_snippet(row.get::<_, String>("subject_snip").unwrap_or_default().as_str()),
            ),
            (
                "Sender",
                clean_snippet(row.get::<_, String>("sender_snip").unwrap_or_default().as_str()),
            ),
            (
                "Recipients",
                clean_snippet(row.get::<_, String>("recipients_snip").unwrap_or_default().as_str()),
            ),
            (
                "Folder",
                clean_snippet(row.get::<_, String>("folder_snip").unwrap_or_default().as_str()),
            ),
        ];
        let chosen = options
            .iter()
            .find(|(_, snippet)| contains_mark(snippet))
            .unwrap_or(&options[0]);
        result.insert(
            email_id,
            MatchInfo {
                kind: "email",
                location: chosen.0,
                snippet: chosen.1.clone(),
                score: row.get("score")?,
                attachment_id: None,
                attachment_filename: None,
            },
        );
    }
    Ok(result)
}

fn attachment_snippets(
    conn: &Connection,
    query: &str,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<MatchInfo>>, SearchError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT a.id AS attachment_id, a.email_id AS email_id, a.filename AS filename,
            snippet(attachments_fts, 2, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS filename_snip,
            snippet(attachments_fts, 3, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS content_snip,
            bm25(attachments_fts) AS score
         FROM attachments_fts af
         JOIN attachments a ON a.id = af.attachment_id
         WHERE attachments_fts MATCH ? AND a.email_id IN ({placeholders})
         ORDER BY score ASC LIMIT 1000"
    );
    let mut values: Vec<Value> = Vec::with_capacity(ids.len() + 1);
    values.push(Value::Text(query.to_string()));
    values.extend(ids.iter().map(|id| Value::Integer(*id)));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values.iter()))?;
    let mut result: HashMap<i64, Vec<MatchInfo>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let email_id: i64 = row.get("email_id")?;
        if result.get(&email_id).is_some_and(|items| items.len() >= 3) {
            continue;
        }
        let filename_snip =
            clean_snippet(row.get::<_, String>("filename_snip").unwrap_or_default().as_str());
        let content_snip =
            clean_snippet(row.get::<_, String>("content_snip").unwrap_or_default().as_str());
        let (snippet, location) = if contains_mark(&content_snip) {
            (content_snip, "Attachment text")
        } else if contains_mark(&filename_snip) {
            (filename_snip, "Attachment name")
        } else {
            (
                if content_snip.is_empty() {
                    filename_snip
                } else {
                    content_snip
                },
                "Attachment text",
            )
        };
        result.entry(email_id).or_default().push(MatchInfo {
            kind: "attachment",
            location,
            snippet,
            score: row.get("score")?,
            attachment_id: Some(row.get("attachment_id")?),
            attachment_filename: Some(row.get("filename")?),
        });
    }
    for items in result.values_mut() {
        items.sort_by(|left, right| left.score.total_cmp(&right.score));
    }
    Ok(result)
}

fn is_query_error(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    [
        "no such column",
        "fts5",
        "syntax",
        "unterminated",
        "unrecognized token",
        "unknown special query",
        "malformed match",
    ]
    .iter()
    .any(|marker| lowered.contains(marker))
}

fn literal_fts_query(query: &str) -> String {
    static TERMS: OnceLock<Regex> = OnceLock::new();
    let terms = TERMS.get_or_init(|| Regex::new(r#""([^"]*)"|[^\s"]+"#).unwrap());
    terms.captures_iter(query)
        .map(|term| term.get(1).unwrap_or_else(|| term.get(0).unwrap()).as_str())
        .filter(|term| !term.trim().is_empty())
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn search_emails(conn: &Connection, params: SearchParams) -> Result<JsonValue, SearchError> {
    let started = Instant::now();
    let page = params.page.max(1);
    let per_page = params.per_page.clamp(1, 100);
    let offset = (page - 1) * per_page;
    let query = params.query.as_deref().unwrap_or("").trim();
    if query.chars().count() > 4096 {
        return Err(SearchError::BadRequest("Search query is too long.".to_string()));
    }
    let filters = Filters::from_params(&params)?;
    let filter_sql = filters.clause();
    let filter_values = filters.values();
    let mut filters_json = filters.json();
    // Return the dates exactly as requested while using an exclusive bound
    // for date_to internally.
    filters_json["date_from"] = json!(params.date_from.clone().filter(|value| !value.is_empty()));
    filters_json["date_to"] = json!(params.date_to.clone().filter(|value| !value.is_empty()));

    let q = if params.literal {
        let expression = literal_fts_query(query);
        if expression.is_empty() && !query.is_empty() {
            // Input contained only punctuation/quotes with no searchable terms.
            return Ok(json!({
                "query": query,
                "mode": "search",
                "page": page,
                "per_page": per_page,
                "total": 0,
                "total_pages": 1,
                "took_ms": started.elapsed().as_millis() as i64,
                "results": [],
                "filters": filters_json,
            }));
        }
        expression
    } else {
        query.to_string()
    };

    let (total, rows, search_scores): (i64, Vec<EmailRecord>, Vec<Option<f64>>) = if q.is_empty() {
        let count_sql = format!("SELECT COUNT(*) AS n FROM emails e WHERE {filter_sql}");
        let total: i64 =
            conn.query_row(&count_sql, params_from_iter(filter_values.iter()), |row| row.get(0))?;
        let rows_sql = format!(
            "SELECT e.*, i.source_name AS source_name
             FROM emails e LEFT JOIN imports i ON i.id = e.import_id
             WHERE {filter_sql}
             ORDER BY e.date_utc IS NULL, e.date_utc DESC, e.id DESC
             LIMIT ? OFFSET ?"
        );
        let mut values = filter_values.clone();
        values.push(Value::Integer(per_page));
        values.push(Value::Integer(offset));
        let mut stmt = conn.prepare(&rows_sql)?;
        let rows = stmt
            .query_map(params_from_iter(values.iter()), EmailRecord::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let count = rows.len();
        (total, rows, vec![None; count])
    } else {
        let hits_cte = format!(
            "WITH hits AS (
                SELECT f.email_id AS email_id, bm25(emails_fts) AS score
                FROM emails_fts f
                JOIN emails e ON e.id = f.email_id
                WHERE emails_fts MATCH ? AND {filter_sql}
                UNION ALL
                SELECT a.email_id AS email_id, bm25(attachments_fts) + 0.25 AS score
                FROM attachments_fts af
                JOIN attachments a ON a.id = af.attachment_id
                JOIN emails e ON e.id = a.email_id
                WHERE attachments_fts MATCH ? AND {filter_sql}
             )"
        );
        let mut base_values = Vec::with_capacity(2 + filter_values.len() * 2);
        base_values.push(Value::Text(q.clone()));
        base_values.extend(filter_values.iter().cloned());
        base_values.push(Value::Text(q.clone()));
        base_values.extend(filter_values.iter().cloned());
        let rows_sql = format!(
            "{hits_cte},
             grouped AS (
                SELECT h.email_id, MIN(h.score) AS search_score
                FROM hits h
                GROUP BY h.email_id
             )
             SELECT e.*, i.source_name AS source_name, g.search_score AS search_score,
                    COUNT(*) OVER() AS total_hits
             FROM grouped g
             JOIN emails e ON e.id = g.email_id
             LEFT JOIN imports i ON i.id = e.import_id
             ORDER BY g.search_score ASC, e.date_utc IS NULL, e.date_utc DESC, e.id DESC
             LIMIT ? OFFSET ?"
        );
        let mut row_values = base_values.clone();
        row_values.push(Value::Integer(per_page));
        row_values.push(Value::Integer(offset));
        let mut stmt = conn.prepare(&rows_sql)?;
        let mut rows = stmt.query(params_from_iter(row_values.iter())).map_err(map_search_db_error)?;
        let mut records = Vec::new();
        let mut scores = Vec::new();
        let mut total: Option<i64> = None;
        while let Some(row) = rows.next().map_err(map_search_db_error)? {
            if total.is_none() {
                total = Some(row.get::<_, i64>("total_hits")?);
            }
            records.push(EmailRecord::from_row(row)?);
            scores.push(row.get::<_, Option<f64>>("search_score")?);
        }
        drop(rows);
        drop(stmt);
        let total = match total {
            Some(n) => n,
            None if offset > 0 => {
                let count_sql = format!(
                    "{hits_cte} SELECT COUNT(*) AS n FROM (SELECT email_id FROM hits GROUP BY email_id)"
                );
                conn.query_row(&count_sql, params_from_iter(base_values.iter()), |row| row.get(0))
                    .map_err(map_search_db_error)?
            }
            None => 0,
        };
        (total, records, scores)
    };

    let (email_matches, attachment_matches) = if q.is_empty() {
        (HashMap::new(), HashMap::new())
    } else {
        let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
        (
            email_snippets(conn, &q, &ids).unwrap_or_else(|_| HashMap::new()),
            attachment_snippets(conn, &q, &ids).unwrap_or_else(|_| HashMap::new()),
        )
    };
    let mut results = Vec::with_capacity(rows.len());
    for (index, email) in rows.iter().enumerate() {
        let mut item = email.public_json(false);
        let email_match = email_matches.get(&email.id);
        let mut matches: Vec<MatchInfo> = Vec::new();
        if let Some(email_match) = email_match {
            matches.push(MatchInfo {
                kind: "email",
                location: email_match.location,
                snippet: email_match.snippet.clone(),
                score: email_match.score,
                attachment_id: None,
                attachment_filename: None,
            });
        }
        if let Some(attachments) = attachment_matches.get(&email.id) {
            matches.extend(attachments.iter().map(|item| MatchInfo {
                kind: "attachment",
                location: item.location,
                snippet: item.snippet.clone(),
                score: item.score,
                attachment_id: item.attachment_id,
                attachment_filename: item.attachment_filename.clone(),
            }));
        }
        matches.sort_by(|left, right| left.score.total_cmp(&right.score));
        let snippet = matches
            .first()
            .map(|item| item.snippet.clone())
            .unwrap_or_default();
        item["snippet"] = JsonValue::String(snippet);
        item["matches"] = JsonValue::Array(matches.iter().map(MatchInfo::json).collect());
        item["mode"] = JsonValue::String(if q.is_empty() {
            "browse".to_string()
        } else {
            "search".to_string()
        });
        if q.is_empty() {
            item["snippet"] = JsonValue::String(markdown_excerpt(&email.body_markdown, 360));
        } else {
            item["search_score"] = search_scores[index]
                .map(JsonValue::from)
                .unwrap_or(JsonValue::Null);
        }
        results.push(item);
    }

    Ok(json!({
        "query": query,
        "mode": if query.is_empty() { "browse" } else { "search" },
        "page": page,
        "per_page": per_page,
        "total": total,
        "total_pages": std::cmp::max(1, (total + per_page - 1) / per_page),
        "took_ms": started.elapsed().as_millis() as i64,
        "results": results,
        "filters": filters_json,
    }))
}

fn map_search_db_error(error: rusqlite::Error) -> SearchError {
    let message = error.to_string();
    if is_query_error(&message) {
        SearchError::Query(format!(
            "Full-text query syntax error: {message}. Use keywords, AND/OR/NOT, \"exact phrases\" or prefix*."
        ))
    } else {
        SearchError::Database(error)
    }
}

pub fn get_facets(conn: &Connection) -> Result<JsonValue, SearchError> {
    let folders = {
        let mut stmt = conn.prepare(
            "SELECT folder, COUNT(*) AS count FROM emails
             WHERE folder != '' GROUP BY folder ORDER BY folder COLLATE NOCASE LIMIT 2000",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "value": row.get::<_, String>(0)?,
                "count": row.get::<_, i64>(1)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let senders = {
        let mut stmt = conn.prepare(
            "SELECT COALESCE(NULLIF(sender_address, ''), sender_name) AS value,
                    MAX(sender_name) AS display_name, COUNT(*) AS count
             FROM emails
             WHERE COALESCE(NULLIF(sender_address, ''), sender_name) != ''
             GROUP BY lower(COALESCE(NULLIF(sender_address, ''), sender_name))
             ORDER BY count DESC, value COLLATE NOCASE LIMIT 2000",
        )?;
        let rows = stmt.query_map([], |row| {
            let value: String = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            Ok(json!({
                "value": value,
                "name": name.unwrap_or_else(|| "Unknown sender".to_string()),
                "count": row.get::<_, i64>(2)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let stats: (i64, i64, i64, Option<String>, Option<String>) = conn.query_row(
        "SELECT COUNT(*) AS email_count,
                COALESCE(SUM(attachment_count), 0) AS attachment_count,
                COALESCE(SUM(has_attachments), 0) AS emails_with_attachments,
                MIN(date_utc) AS earliest, MAX(date_utc) AS latest
         FROM emails",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )?;
    let converted: i64 = conn.query_row(
        "SELECT COUNT(*) FROM attachments WHERE conversion_status='converted'",
        [],
        |row| row.get(0),
    )?;
    Ok(json!({
        "folders": folders,
        "senders": senders,
        "stats": {
            "emails": stats.0,
            "attachments": stats.1,
            "emails_with_attachments": stats.2,
            "attachments_converted": converted,
            "earliest_date": stats.3,
            "latest_date": stats.4,
        }
    }))
}

fn import_status_counts(conn: &Connection) -> Result<serde_json::Map<String, JsonValue>, SearchError> {
    let mut import_counts = serde_json::Map::new();
    let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM imports GROUP BY status")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (status, count) = row?;
        import_counts.insert(status, JsonValue::from(count));
    }
    Ok(import_counts)
}

pub fn basic_stats(conn: &Connection, settings: &Settings) -> Result<JsonValue, SearchError> {
    let (emails, attachments, emails_with_attachments): (i64, i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(attachment_count), 0), COALESCE(SUM(has_attachments), 0) FROM emails",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let converted: i64 = conn.query_row(
        "SELECT COUNT(*) FROM attachments WHERE conversion_status='converted'",
        [],
        |row| row.get(0),
    )?;
    let import_counts = import_status_counts(conn)?;
    let database_size = std::fs::metadata(&settings.db_path).ok().map(|meta| meta.len() as i64);
    Ok(json!({
        "emails": emails,
        "attachments": attachments,
        "emails_with_attachments": emails_with_attachments,
        "attachments_converted": converted,
        "imports": import_counts,
        "database_size": database_size,
    }))
}

pub fn capabilities(_settings: &Settings) -> JsonValue {
    json!({
        "engine": "embedded-rust",
        "selected": "embedded",
        "pst_ingest_available": true,
        "reason": null
    })
}

pub fn archive_summaries(
    conn: &Connection,
    limit: i64,
) -> Result<Vec<JsonValue>, SearchError> {
    let mut stmt = conn.prepare(
        "SELECT i.*, COUNT(e.id) AS email_count,
                COALESCE(SUM(e.attachment_count), 0) AS email_attachment_count,
                MIN(e.date_utc) AS earliest_date,
                MAX(e.date_utc) AS latest_date
         FROM imports i
         LEFT JOIN email_archives members ON members.import_id = i.id
         LEFT JOIN emails e ON e.id = members.email_id
         GROUP BY i.id
         ORDER BY i.id DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit], |row| {
        let import = db::ImportRow::from_row(row)?;
        let email_count: i64 = row.get("email_count")?;
        let attachment_count: i64 = row.get("email_attachment_count")?;
        let earliest_date: Option<String> = row.get("earliest_date")?;
        let latest_date: Option<String> = row.get("latest_date")?;
        let mut payload = import.public_json();
        payload["email_count"] = JsonValue::from(email_count);
        payload["attachment_count"] = JsonValue::from(attachment_count);
        payload["earliest_date"] = earliest_date.map(JsonValue::String).unwrap_or(JsonValue::Null);
        payload["latest_date"] = latest_date.map(JsonValue::String).unwrap_or(JsonValue::Null);
        Ok(payload)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn overview(conn: &Connection, settings: &Settings) -> Result<JsonValue, SearchError> {
    let facets = get_facets(conn)?;
    let imports = db::list_imports(conn, 60)?;
    let archives = archive_summaries(conn, 500)?;
    let errors: i64 = conn.query_row("SELECT COUNT(*) FROM errors", [], |row| row.get(0))?;
    let mut stats = facets["stats"].clone();
    stats["imports"] = JsonValue::Object(import_status_counts(conn)?);
    stats["database_size"] = std::fs::metadata(&settings.db_path)
        .ok()
        .map(|meta| JsonValue::from(meta.len() as i64))
        .unwrap_or(JsonValue::Null);
    stats["errors"] = JsonValue::from(errors);
    Ok(json!({
        "facets": facets,
        "imports": imports.iter().map(db::ImportRow::public_json).collect::<Vec<_>>(),
        "archives": archives,
        "stats": stats,
        "capabilities": capabilities(settings),
        "limits": {
            "max_pst_bytes": settings.max_pst_bytes,
            "chunk_size": settings.chunk_size,
            "max_attachment_bytes": settings.max_attachment_bytes,
        },
        "server_time": now_iso(),
    }))
}

pub fn sse_snapshot(conn: &Connection, settings: &Settings) -> Result<JsonValue, SearchError> {
    let imports = db::list_imports(conn, 60)?;
    Ok(json!({
        "imports": imports.iter().map(db::ImportRow::public_json).collect::<Vec<_>>(),
        "stats": basic_stats(conn, settings)?,
    }))
}

pub fn email_detail(conn: &Connection, email_id: i64) -> Result<Option<JsonValue>, SearchError> {
    let mut stmt = conn.prepare(
        "SELECT e.*, i.source_name AS source_name
         FROM emails e LEFT JOIN imports i ON i.id = e.import_id
         WHERE e.id=?",
    )?;
    let email = stmt
        .query_row(params![email_id], EmailRecord::from_row)
        .ok();
    let Some(email) = email else {
        return Ok(None);
    };
    let mut payload = email.public_json(true);
    let mut attachments = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT id, email_id, filename, content_type, size_bytes, conversion_status,
                conversion_error, is_inline, created_at, markdown_text, markdown_path
         FROM attachments WHERE email_id=? ORDER BY id",
    )?;
    let rows = stmt.query_map(params![email_id], |row| {
        let id: i64 = row.get(0)?;
        let conversion_status: String = row.get(5)?;
        let markdown_text: Option<String> = row.get(9)?;
        let markdown_path: Option<String> = row.get(10)?;
        Ok(json!({
            "id": id,
            "email_id": row.get::<_, i64>(1)?,
            "filename": row.get::<_, String>(2)?,
            "content_type": row.get::<_, Option<String>>(3)?,
            "size_bytes": row.get::<_, i64>(4)?,
            "conversion_status": conversion_status,
            "conversion_error": row.get::<_, Option<String>>(6)?,
            "is_inline": row.get::<_, i64>(7)?,
            "created_at": row.get::<_, String>(8)?,
            "has_markdown": conversion_status == "converted" && (markdown_text.is_some() || markdown_path.is_some()),
            "download_url": format!("/api/attachments/{id}/download"),
            "markdown_url": format!("/api/attachments/{id}/markdown"),
        }))
    })?;
    for row in rows {
        attachments.push(row?);
    }
    let archives = {
        let mut stmt = conn.prepare(
            "SELECT i.id, i.source_name
             FROM email_archives ea
             JOIN imports i ON i.id = ea.import_id
             WHERE ea.email_id = ?1
             ORDER BY i.id ASC",
        )?;
        let rows = stmt.query_map(params![email_id], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "source_name": row.get::<_, String>(1)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    payload["archives"] = JsonValue::Array(archives);
    payload["attachments"] = JsonValue::Array(attachments);
    payload["markdown_download_url"] =
        JsonValue::String(format!("/api/emails/{email_id}/markdown"));
    Ok(Some(payload))
}

pub fn attachment_markdown(
    conn: &Connection,
    attachment_id: i64,
) -> Result<Option<JsonValue>, SearchError> {
    let row = conn
        .query_row(
            "SELECT id, email_id, filename, conversion_status, conversion_error, markdown_text
             FROM attachments WHERE id=?",
            params![attachment_id],
            |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "email_id": row.get::<_, i64>(1)?,
                    "filename": row.get::<_, String>(2)?,
                    "conversion_status": row.get::<_, String>(3)?,
                    "conversion_error": row.get::<_, Option<String>>(4)?,
                    "markdown": row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                }))
            },
        )
        .ok();
    Ok(row)
}

pub fn import_detail(conn: &Connection, import_id: i64) -> Result<Option<JsonValue>, SearchError> {
    let Some(row) = db::get_import(conn, import_id)? else {
        return Ok(None);
    };
    let mut stmt = conn.prepare(
        "SELECT id, import_id, message_id, folder, scope, filename, error, created_at
         FROM errors WHERE import_id=? ORDER BY id DESC LIMIT 100",
    )?;
    let errors = stmt
        .query_map(params![import_id], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "import_id": row.get::<_, i64>(1)?,
                "message_id": row.get::<_, Option<String>>(2)?,
                "folder": row.get::<_, Option<String>>(3)?,
                "scope": row.get::<_, String>(4)?,
                "filename": row.get::<_, Option<String>>(5)?,
                "error": row.get::<_, String>(6)?,
                "created_at": row.get::<_, String>(7)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(json!({
        "import": row.public_json(),
        "errors": errors,
    })))
}

pub fn resolve_safe_data_path(settings: &Settings, stored: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(stored);
    let canonical = path.canonicalize().ok()?;
    let in_attachments = settings
        .attachments_dir()
        .canonicalize()
        .ok()
        .is_some_and(|root| canonical.starts_with(root));
    let in_exports = settings
        .exports_dir()
        .canonicalize()
        .ok()
        .is_some_and(|root| canonical.starts_with(root));
    if in_attachments || in_exports {
        Some(canonical)
    } else {
        None
    }
}
