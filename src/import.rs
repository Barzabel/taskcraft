//! Markdown checklist import (§8, §8.1): strict UTF-8 decode + line-oriented parser.
//!
//! Format (§8):
//! ```text
//! # Заголовки игнорируются
//! - [ ] Короткая формулировка задачи
//!     Описание: строки с отступом переносятся в description как есть.
//! - Вторая задача
//! ```
//!
//! Rules implemented here (§8 + §8.1 п.1/3/4/7):
//! * a task starts with a NON-indented `- ` line; `- [ ]` / `- [x]` prefixes are dropped
//!   (status is decided by `--status`, never by the checkbox);
//! * the description is the block of indented lines right after the task line; the common
//!   indent is stripped, deeper (nested) indentation is preserved as is;
//! * a description block is closed ONLY by a non-empty non-indented line; empty lines inside
//!   the block are preserved, trailing empty lines are cut;
//! * `#` headings and empty lines outside a block are ignored;
//! * any other non-indented line, or an indented line outside a block, is an error carrying
//!   the 1-based line number (`import failed: line N: <reason>` on the CLI);
//! * CRLF and LF both accepted, a leading UTF-8 BOM is skipped, invalid UTF-8 is rejected
//!   with the byte position.
//!
//! Export metadata (§8.2 as-built, #57): a single-line HTML comment
//! `<!-- taskcraft: {"status":"pending","work_type":"development","priority":"high","owner":"dev","id":12} -->`
//! right above a task line overrides `--status` / `--work-type` / `--owner` for THAT task, so
//! `task export --markdown` → `task import` keeps subject/status/work_type/priority/owner/description. Other HTML
//! comments are Markdown no-ops and are ignored; unknown JSON keys (e.g. `id`) are ignored.
//!
//! Storage side (project lookup, duplicate skipping, ids, atomic write, journal) lives in
//! `Store::task_import` — parsing/validation always happens BEFORE the lock is taken (§8.1 п.2).

use std::fmt;

use crate::store::{Priority, Status, WorkType};

/// Per-task metadata from an export comment (§8.2 as-built, #57).
///
/// `None` means «no metadata comment, the CLI flags apply»; `owner: Some(None)` is an
/// explicit `"owner": null` (unassigned even when `--owner` was passed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportMeta {
    pub status: Option<Status>,
    pub work_type: Option<WorkType>,
    pub priority: Option<Priority>,
    pub owner: Option<Option<String>>,
}

/// One parsed task. `line` is the 1-based line number of the task line, used for
/// `skipped: line N → …` messages (§8.1 п.3/4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    pub line: usize,
    pub subject: String,
    pub description: String,
    /// Metadata from the export comment above the task (#57); empty = CLI flags win.
    pub meta: ImportMeta,
}

/// Parse error: 1-based line number + human reason. Display matches the CLI contract
/// `import failed: line N: <reason>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    pub line: usize,
    pub reason: String,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

impl std::error::Error for ImportError {}

/// UTF-8 decode error with the byte offset of the first invalid byte (§8: «ошибка с позицией байта»).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeError {
    pub byte: usize,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid UTF-8 at byte {}", self.byte)
    }
}

impl std::error::Error for DecodeError {}

/// Strict UTF-8 decode of a file/stdin payload (no lossy fallback).
pub fn decode_input(bytes: &[u8]) -> Result<String, DecodeError> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.to_string()),
        Err(e) => Err(DecodeError {
            byte: e.valid_up_to(),
        }),
    }
}

/// Width of the leading whitespace run (spaces and tabs counted as one char each).
fn indent_width(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').count()
}

/// Drop at most `n` leading whitespace chars.
fn strip_indent(line: &str, n: usize) -> &str {
    let mut it = line.char_indices();
    let mut cut = 0;
    for _ in 0..n {
        match it.next() {
            Some((i, c)) if c == ' ' || c == '\t' => cut = i + c.len_utf8(),
            _ => break,
        }
    }
    &line[cut..]
}

/// `- [ ] subject` / `- [x] subject` / `- subject` → `subject` (checkbox prefix dropped).
/// An unrecognised bracket (`- [WIP] x`) is kept as part of the subject.
fn after_dash(rest: &str) -> &str {
    let rest = rest.trim_start_matches([' ', '\t']);
    if let Some(close) = rest.strip_prefix('[').and_then(|s| s.find(']')) {
        let inner = &rest[1..1 + close];
        if matches!(inner, "" | " " | "x" | "X") {
            return rest[close + 2..].trim_start_matches([' ', '\t']);
        }
    }
    rest
}

/// Join a raw description block: trailing empty lines are cut, the common indent of the
/// non-empty lines is stripped, nested indentation and inner empty lines are preserved.
fn join_description(raw: &[String]) -> String {
    let mut lines: Vec<&str> = raw.iter().map(String::as_str).collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }
    let common = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| indent_width(l))
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                ""
            } else {
                strip_indent(l, common)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

type Pending = (usize, String, Vec<String>, ImportMeta);

fn flush(cur: &mut Option<Pending>, out: &mut Vec<ImportItem>) {
    if let Some((line, subject, raw, meta)) = cur.take() {
        out.push(ImportItem {
            line,
            subject,
            description: join_description(&raw),
            meta,
        });
    }
}

/// `<!-- taskcraft: {json} -->` → metadata for the next task (#57). `id` and any other
/// unknown key are ignored on purpose: task ids are never preserved by an import.
fn parse_meta_json(json: &str) -> Result<ImportMeta, String> {
    let value: serde_json::Value = serde_json::from_str(json.trim())
        .map_err(|e| format!("taskcraft metadata is not valid JSON: {e}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "taskcraft metadata must be a JSON object".to_string())?;
    let mut meta = ImportMeta::default();
    if let Some(v) = obj.get("status") {
        let s = v
            .as_str()
            .ok_or_else(|| "taskcraft metadata: 'status' must be a string".to_string())?;
        meta.status = Some(Status::parse(s).map_err(|e| format!("taskcraft metadata: {e}"))?);
    }
    if let Some(v) = obj.get("work_type") {
        let s = v
            .as_str()
            .ok_or_else(|| "taskcraft metadata: 'work_type' must be a string".to_string())?;
        meta.work_type = Some(WorkType::parse(s).map_err(|e| format!("taskcraft metadata: {e}"))?);
    }
    if let Some(v) = obj.get("priority") {
        let s = v
            .as_str()
            .ok_or_else(|| "taskcraft metadata: 'priority' must be a string".to_string())?;
        meta.priority = Some(Priority::parse(s).map_err(|e| format!("taskcraft metadata: {e}"))?);
    }
    if let Some(v) = obj.get("owner") {
        meta.owner = Some(match v {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(s.clone()),
            _ => return Err("taskcraft metadata: 'owner' must be a string or null".to_string()),
        });
    }
    Ok(meta)
}

/// Parse a markdown checklist into import items. Never touches the storage.
pub fn parse_checklist(text: &str) -> Result<Vec<ImportItem>, ImportError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out: Vec<ImportItem> = Vec::new();
    let mut cur: Option<Pending> = None;
    // Metadata comment seen but not yet applied: (line of the comment, metadata).
    let mut pending_meta: Option<(usize, ImportMeta)> = None;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.trim().is_empty() {
            // Empty lines never close a block (§8.1 п.1); inside a block they are kept.
            if let Some((_, _, raw, _)) = &mut cur {
                raw.push(String::new());
            }
            continue;
        }

        if indent_width(line) > 0 {
            match &mut cur {
                Some((_, _, raw, _)) => raw.push(line.to_string()),
                None => {
                    return Err(ImportError {
                        line: line_no,
                        reason: "indented line outside a task (a description block must follow a '- ' task line)".to_string(),
                    })
                }
            }
            continue;
        }

        // Non-empty and not indented: closes the current description block.
        flush(&mut cur, &mut out);
        let content = line.trim_end();
        // HTML comments are Markdown no-ops (§8.2 as-built, #57): `<!-- taskcraft: {json} -->`
        // carries metadata for the NEXT task line, any other comment is ignored.
        if let Some(rest) = content.strip_prefix("<!--") {
            let Some(body) = rest.strip_suffix("-->") else {
                return Err(ImportError {
                    line: line_no,
                    reason: "unterminated HTML comment (multi-line comments are not supported)"
                        .to_string(),
                });
            };
            if let Some(json) = body.trim().strip_prefix("taskcraft:") {
                if pending_meta.is_some() {
                    return Err(ImportError {
                        line: line_no,
                        reason: "taskcraft metadata comment is not followed by a task".to_string(),
                    });
                }
                let meta = parse_meta_json(json).map_err(|reason| ImportError {
                    line: line_no,
                    reason,
                })?;
                pending_meta = Some((line_no, meta));
            }
            continue;
        }
        let meta_without_task = |line_no: usize| ImportError {
            line: line_no,
            reason: "taskcraft metadata comment must be followed by a '- ' task line".to_string(),
        };
        if content.starts_with('#') {
            if let Some((meta_line, _)) = pending_meta {
                return Err(meta_without_task(meta_line));
            }
            continue; // heading — ignored (§8)
        }
        if let Some(rest) = content.strip_prefix('-') {
            let subject = after_dash(rest);
            if subject.trim().is_empty() {
                return Err(ImportError {
                    line: line_no,
                    reason: "empty task subject".to_string(),
                });
            }
            let meta = pending_meta.take().map(|(_, m)| m).unwrap_or_default();
            cur = Some((line_no, subject.trim_end().to_string(), Vec::new(), meta));
            continue;
        }
        if let Some((meta_line, _)) = pending_meta {
            return Err(meta_without_task(meta_line));
        }
        return Err(ImportError {
            line: line_no,
            reason: "unexpected line outside a task (expected '- <subject>', a '#' heading or an empty line)".to_string(),
        });
    }

    flush(&mut cur, &mut out);
    if let Some((meta_line, _)) = pending_meta {
        return Err(ImportError {
            line: meta_line,
            reason: "taskcraft metadata comment must be followed by a '- ' task line".to_string(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(text: &str) -> Vec<ImportItem> {
        parse_checklist(text).expect("parse ok")
    }

    #[test]
    fn headings_blanks_and_checkbox_prefixes() {
        let got = items(
            "# Заголовок\n\
             \n\
             - [ ] Первая задача\n\
             - [x] Вторая задача\n\
             - Третья задача\n",
        );
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].subject, "Первая задача");
        assert_eq!(got[1].subject, "Вторая задача");
        assert_eq!(got[2].subject, "Третья задача");
        assert_eq!(got[0].line, 3);
        assert_eq!(got[1].line, 4);
        assert_eq!(got[0].description, "");
    }

    #[test]
    fn crlf_and_bom_are_accepted() {
        let text = "\u{feff}- [ ] Задача\r\n    Описание\r\n- Вторая\r\n";
        let got = items(text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].subject, "Задача");
        assert_eq!(got[0].description, "Описание");
        assert_eq!(got[1].subject, "Вторая");
    }

    #[test]
    fn cyrillic_subject_and_description_are_preserved() {
        let got = items("- Съесть слона\n    Описание: «ёлочки» — 100% покрытие\n");
        assert_eq!(got[0].subject, "Съесть слона");
        assert_eq!(got[0].description, "Описание: «ёлочки» — 100% покрытие");
    }

    #[test]
    fn common_indent_stripped_nested_indent_preserved() {
        let text = "- Задача\n\
                    \tПервая строка\n\
                    \t  вложенный отступ (2 пробела глубже)\n\
                    \t- вложенный пункт\n";
        let got = items(text);
        assert_eq!(
            got[0].description,
            "Первая строка\n  вложенный отступ (2 пробела глубже)\n- вложенный пункт"
        );
    }

    #[test]
    fn inner_empty_lines_kept_trailing_empty_lines_cut() {
        let text = "- Задача\n    a\n\n    b\n\n\n- Следующая\n";
        let got = items(text);
        assert_eq!(got[0].description, "a\n\nb");
        assert_eq!(got[1].subject, "Следующая");
        assert_eq!(got[1].description, "");
    }

    #[test]
    fn stray_non_indented_line_reports_its_number() {
        let text = "# ok\n- Первая\n    desc\nзабытое описание без отступа\n";
        let err = parse_checklist(text).expect_err("must fail");
        assert_eq!(err.line, 4);
        assert_eq!(
            err.to_string(),
            "line 4: unexpected line outside a task \
             (expected '- <subject>', a '#' heading or an empty line)"
        );
    }

    #[test]
    fn indented_line_outside_a_task_reports_its_number() {
        let text = "# ok\n    отступ до всякой задачи\n- Первая\n";
        let err = parse_checklist(text).expect_err("must fail");
        assert_eq!(err.line, 2);
        assert!(
            err.reason.contains("indented line outside a task"),
            "{}",
            err.reason
        );
    }

    #[test]
    fn empty_subject_is_an_error() {
        let err = parse_checklist("- Первая\n-   \n").expect_err("must fail");
        assert_eq!(err.line, 2);
        assert_eq!(err.reason, "empty task subject");
    }

    #[test]
    fn empty_and_heading_only_input_yield_no_items() {
        assert!(items("").is_empty());
        assert!(items("\n\n").is_empty());
        assert!(items("# только заголовок\n").is_empty());
    }

    #[test]
    fn unknown_bracket_stays_part_of_the_subject() {
        let got = items("- [WIP] Не чекбокс\n");
        assert_eq!(got[0].subject, "[WIP] Не чекбокс");
    }

    #[test]
    fn decode_input_is_strict_and_reports_byte_position() {
        assert_eq!(decode_input("привет".as_bytes()).unwrap(), "привет");
        // 0xFF is never valid UTF-8: the first two bytes are valid ASCII, so the
        // reported position is 2.
        let err = decode_input(b"ab\xff").expect_err("must fail");
        assert_eq!(err.byte, 2);
        assert_eq!(err.to_string(), "invalid UTF-8 at byte 2");
    }

    #[test]
    fn twenty_five_items_keep_their_order_and_lines() {
        let text: String = (1..=25).map(|i| format!("- [ ] Задача {i}\n")).collect();
        let got = items(&text);
        assert_eq!(got.len(), 25);
        assert_eq!(got[0].subject, "Задача 1");
        assert_eq!(got[24].subject, "Задача 25");
        assert_eq!(got[24].line, 25);
    }

    // --- export metadata (#57, §8.2 as-built) -------------------------------------------

    #[test]
    fn metadata_comment_applies_to_the_next_task_only() {
        let text = "# t\n\n\
             <!-- taskcraft: {\"id\":7,\"status\":\"pending\",\"priority\":\"high\",\"owner\":\"dev\"} -->\n\
             - [ ] Первая\n\
             <!-- обычный комментарий игнорируется -->\n\
             - [ ] Вторая\n";
        let got = items(text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].meta.status, Some(Status::Pending));
        assert_eq!(got[0].meta.priority, Some(Priority::High));
        assert_eq!(got[0].meta.owner, Some(Some("dev".into())));
        // the comment is not a task and its metadata is not reused
        assert_eq!(got[1].meta, ImportMeta::default());
        assert_eq!(got[1].line, 6);
    }

    #[test]
    fn metadata_owner_null_is_explicit_and_unknown_keys_are_ignored() {
        let got = items("<!-- taskcraft: {\"owner\":null,\"id\":1,\"extra\":true} -->\n- [x] t\n");
        assert_eq!(got[0].meta.owner, Some(None));
        assert_eq!(got[0].meta.status, None);
        assert_eq!(got[0].meta.priority, None);
    }

    #[test]
    fn metadata_does_not_break_the_description_block() {
        let text = "<!-- taskcraft: {\"status\":\"testing\"} -->\n- [ ] t\n    desc\n";
        let got = items(text);
        assert_eq!(got[0].description, "desc");
        assert_eq!(got[0].meta.status, Some(Status::Testing));
    }

    #[test]
    fn metadata_errors_carry_the_line_number() {
        let err = parse_checklist("<!-- taskcraft: nope -->\n- [ ] t\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert!(
            err.reason
                .starts_with("taskcraft metadata is not valid JSON:"),
            "{err}"
        );
        let err =
            parse_checklist("<!-- taskcraft: {\"status\":\"nope\"} -->\n- [ ] t\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert_eq!(
            err.reason,
            "taskcraft metadata: invalid status: 'nope' (allowed: backlog, refinement, pending, in_progress, review, testing, blocked, completed, deleted)"
        );
        let err = parse_checklist("<!-- не закрыт\n- [ ] t\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert_eq!(
            err.reason,
            "unterminated HTML comment (multi-line comments are not supported)"
        );
        let err = parse_checklist("<!-- taskcraft: {} -->\n# heading\n- [ ] t\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert_eq!(
            err.reason,
            "taskcraft metadata comment must be followed by a '- ' task line"
        );
        let err = parse_checklist("<!-- taskcraft: {} -->\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert_eq!(
            err.reason,
            "taskcraft metadata comment must be followed by a '- ' task line"
        );
        let err = parse_checklist("<!-- taskcraft: {} -->\n<!-- taskcraft: {} -->\n- [ ] t\n")
            .unwrap_err();
        assert_eq!(err.line, 2);
        assert_eq!(
            err.reason,
            "taskcraft metadata comment is not followed by a task"
        );
    }

    #[test]
    fn metadata_survives_crlf_and_bom() {
        let text = "\u{feff}<!-- taskcraft: {\"priority\":\"low\"} -->\r\n- [ ] t\r\n    d\r\n";
        let got = items(text);
        assert_eq!(got[0].meta.priority, Some(Priority::Low));
        assert_eq!(got[0].description, "d");
    }

    #[test]
    fn metadata_work_type_roundtrip_and_validation() {
        let got = items("<!-- taskcraft: {\"work_type\":\"development\"} -->\n- t\n");
        assert_eq!(got[0].meta.work_type, Some(WorkType::Development));
        let err =
            parse_checklist("<!-- taskcraft: {\"work_type\":\"research\"} -->\n- t\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert_eq!(
            err.reason,
            "taskcraft metadata: invalid work_type: 'research' (allowed: general, analysis, design, development, testing, coordination, acceptance)"
        );
        let err = parse_checklist("<!-- taskcraft: {\"work_type\":null} -->\n- t\n").unwrap_err();
        assert_eq!(
            err.reason,
            "taskcraft metadata: 'work_type' must be a string"
        );
    }
}
