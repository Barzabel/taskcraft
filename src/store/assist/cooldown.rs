//! Free inference only. All projects in this operator's local directory share
//! one clock. No queue of prompts, credentials, or automatic retries.
use super::*;
use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::BTreeMap;

const SHARED: &str = "*";
const FILE: &str = "limits.json";
const MAX_TIME: i64 = 253_402_300_799_999; // Last millisecond in RFC 3339 year 9999.
const MAX_WINDOWS: usize = 256;
const MEMORY_MS: i64 = 15 * 60_000;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    RetryAfter,
    Reset,
    Backoff,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Window {
    until_ms: i64,
    source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff_secs: Option<u32>,
}

type Windows = BTreeMap<String, Window>;

fn error() -> StoreError {
    StoreError::Workflow("Проверьте локальный файл ограничений free-limits/limits.json.".into())
}

fn read(dir: &Path) -> Result<Windows> {
    let path = dir.join(FILE);
    let rows: Windows = match local_entry(&path)? {
        LocalEntry::Missing => return Ok(Windows::new()),
        LocalEntry::File if fs::metadata(&path)?.len() <= 128 * 1024 => {
            serde_json::from_slice(&fs::read(path)?).map_err(|_| error())?
        }
        _ => return Err(error()),
    };
    if rows.len() > MAX_WINDOWS
        || rows.iter().any(|(key, w)| {
            (key != SHARED && !valid_free(key))
                || !(0..=MAX_TIME).contains(&w.until_ms)
                || !matches!(
                    (&w.source, w.backoff_secs),
                    (Source::Backoff, Some(60 | 120 | 240 | 480 | 900))
                        | (Source::RetryAfter | Source::Reset, None)
                )
        })
    {
        return Err(error());
    }
    Ok(rows)
}

fn active(rows: &Windows, model: &str, now: i64) -> Option<Value> {
    let (key, w) = [model, SHARED]
        .into_iter()
        .filter_map(|k| rows.get(k).map(|w| (k, w)))
        .filter(|(_, w)| w.until_ms > now)
        .max_by_key(|(_, w)| w.until_ms)?;
    let deadline = |time| {
        DateTime::from_timestamp_millis(time)
            .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true))
    };
    let mut wait = json!({
        "scope": if key == SHARED {"free"} else {"model"},
        "source": w.source,
        "retry_at": deadline(w.until_ms)?,
        "retry_after_secs": (w.until_ms - now + 999) / 1000
    });
    if key != SHARED
        && let Some(common) = rows.get(SHARED).filter(|v| v.until_ms > now)
    {
        wait["free_retry_at"] = json!(deadline(common.until_ms)?);
    }
    Some(wait)
}

pub(super) fn current(store: &Store, packet: &Value) -> Result<Option<Value>> {
    if packet["route"] != "free" {
        return Ok(None);
    }
    let dir = store.local_root()?.join("free-limits");
    match local_entry(&dir)? {
        LocalEntry::Missing => return Ok(None),
        LocalEntry::Directory => (),
        _ => return Err(error()),
    }
    let _guard = station::guard(&dir).map_err(|_| error())?;
    let rows = read(&dir)?;
    Ok(active(
        &rows,
        packet["model"].as_str().ok_or_else(error)?,
        Utc::now().timestamp_millis(),
    ))
}

fn note(rows: &mut Windows, model: &str, retry: &Value, now: i64) {
    // Keep a short memory only for repeated, manually confirmed attempts
    // without a server deadline. Expired records never suppress a request.
    rows.retain(|_, w| {
        w.until_ms > now || (w.backoff_secs.is_some() && w.until_ms + MEMORY_MS > now)
    });
    let source = match retry["source"].as_str() {
        Some("retry_after") => Some(Source::RetryAfter),
        Some("reset") => Some(Source::Reset),
        _ => None,
    };
    let (key, w) = match (source, retry["until_ms"].as_i64()) {
        (Some(source), Some(until_ms @ 0..=MAX_TIME)) => {
            if until_ms <= now {
                return;
            }
            let key = if retry["shared"] == true {
                SHARED
            } else {
                model
            };
            (
                key,
                Window {
                    until_ms,
                    source,
                    backoff_secs: None,
                },
            )
        }
        _ => {
            let secs = rows
                .get(model)
                .and_then(|w| w.backoff_secs)
                .map_or(60, |s| (2 * s).min(900));
            (
                model,
                Window {
                    until_ms: now + i64::from(secs) * 1000,
                    source: Source::Backoff,
                    backoff_secs: Some(secs),
                },
            )
        }
    };
    if rows.get(key).is_none_or(|old| w.until_ms > old.until_ms) {
        rows.insert(key.into(), w);
    }
}

pub(super) fn record(store: &Store, packet: &Value, retry: &Value) -> Result<Option<Value>> {
    let model = packet["model"].as_str().ok_or_else(error)?;
    let dir = store.local_root()?.join("free-limits");
    let _guard = station::guard(&dir).map_err(|_| error())?;
    let mut rows = read(&dir)?;
    let now = Utc::now().timestamp_millis();
    note(&mut rows, model, retry, now);
    if rows.len() > MAX_WINDOWS {
        return Err(error());
    }
    write_json_atomic(&dir, FILE, &rows)?;
    Ok(active(&rows, model, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_expiry_is_exact_and_old_hints_cannot_shorten_a_pause() {
        let mut rows = Windows::new();
        let hint = |until| json!({"source":"retry_after", "until_ms":until});
        note(&mut rows, DEFAULT_FREE, &hint(2501), 1000);
        note(&mut rows, DEFAULT_FREE, &hint(2200), 1100);
        let wait = active(&rows, DEFAULT_FREE, 1500).unwrap();
        assert_eq!(wait["retry_after_secs"], 2);
        assert_eq!(wait["retry_at"], "1970-01-01T00:00:02.501Z");
        assert!(active(&rows, FREE_REVIEW, 1500).is_none());
        assert_eq!(
            active(&rows, DEFAULT_FREE, 2500).unwrap()["retry_after_secs"],
            1
        );
        assert!(active(&rows, DEFAULT_FREE, 2501).is_none());
        note(&mut rows, DEFAULT_FREE, &hint(2600), 2600);
        assert!(rows.is_empty());
    }

    #[test]
    fn cooldown_overlap_reports_the_shared_deadline_while_the_model_waits_longer() {
        let mut rows = Windows::new();
        note(
            &mut rows,
            DEFAULT_FREE,
            &json!({"source":"retry_after","until_ms":5400}),
            1000,
        );
        note(
            &mut rows,
            FREE_REVIEW,
            &json!({"source":"reset","shared":true,"until_ms":3100}),
            1100,
        );
        let wait = active(&rows, DEFAULT_FREE, 1200).unwrap();
        assert_eq!(wait["retry_at"], "1970-01-01T00:00:05.400Z");
        assert_eq!(wait["free_retry_at"], "1970-01-01T00:00:03.100Z");
        assert_eq!(active(&rows, FREE_REVIEW, 1200).unwrap()["scope"], "free");
        assert!(active(&rows, FREE_REVIEW, 3100).is_none());
        assert!(
            active(&rows, DEFAULT_FREE, 3100)
                .unwrap()
                .get("free_retry_at")
                .is_none()
        );
    }

    #[test]
    fn cooldown_file_is_typed_bounded_and_excludes_prompt_data() {
        let temp = tempfile::tempdir().unwrap();
        let db = Store::new(temp.path());
        let packet = json!({"model":DEFAULT_FREE,"route":"free","text":"private question"});
        let hint = json!({"source":"reset","until_ms":Utc::now().timestamp_millis()+90000,
            "message":"provider error body"});
        record(&db, &packet, &hint).unwrap();
        let dir = db.local_root().unwrap().join("free-limits");
        let path = dir.join(FILE);
        let data = fs::read_to_string(&path).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&data).unwrap(),
            json!({(DEFAULT_FREE):{"source":"reset","until_ms":hint["until_ms"]}})
        );
        for bad in [
            String::from("broken"),
            " ".repeat(128 * 1024 + 1),
            json!({"*":{"until_ms":-1,"source":"reset"}}).to_string(),
            json!({"unexpected":{"until_ms":5000,"source":"reset"}}).to_string(),
        ] {
            fs::write(&path, bad).unwrap();
            assert!(current(&db, &packet).is_err());
            assert!(current(&db, &json!({"route":"paid"})).unwrap().is_none());
        }
    }

    #[test]
    fn cooldown_backoff_is_bounded_and_forgotten() {
        let mut rows = Windows::new();
        let mut now = 1000;
        for secs in [60, 120, 240, 480, 900, 900] {
            note(&mut rows, DEFAULT_FREE, &Value::Null, now);
            assert_eq!(
                active(&rows, DEFAULT_FREE, now).unwrap()["retry_after_secs"],
                secs
            );
            now += secs * 1000;
            assert!(active(&rows, DEFAULT_FREE, now).is_none());
        }
        note(&mut rows, DEFAULT_FREE, &Value::Null, now + MEMORY_MS);
        assert_eq!(rows[DEFAULT_FREE].backoff_secs, Some(60));
    }
}
