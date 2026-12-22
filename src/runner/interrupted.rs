//! Salvage a complete terminal report, never fragments of the report itself.
use super::{
    AttemptOutcome, ReportMode, ReportSource, RunOutcome, RunReport, parse_report, provider_usage,
};
use crate::store::team::journal::{Evidence, Journal};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufRead};

/// Only consult this channel on client failure, never instead of a model
/// verdict. Partial data stops fallback but cannot become a reviewable draft.
pub(super) fn from_adapter(file: Option<&File>, usage: Option<&Value>) -> Option<AttemptOutcome> {
    let file = file?;
    if file.metadata().is_ok_and(|meta| meta.len() == 0) {
        return None;
    }
    Some(match RunReport::read_saved(file) {
        Ok(report) => AttemptOutcome::Interrupted {
            source: ReportSource::Adapter,
            report,
            usage: usage.cloned(),
        },
        Err(_) => AttemptOutcome::ProtocolError {
            diagnostic: "invalid or incomplete adapter report",
            usage: usage.cloned(),
        },
    })
}

#[derive(Debug)]
pub(super) enum Decoded {
    Final(Value),
    Draft(RunReport, Option<Value>),
    Conflict(Option<Value>),
}

#[derive(Default)]
struct Messages {
    last: Value,
    results: usize,
    result_usage: Option<Value>,
    rejected: bool,
}

impl Messages {
    /// Child tools have a separate lifecycle and cannot conclude root work.
    fn observe(&mut self, msg: Value) -> Option<bool> {
        let kind = msg.get("type")?.as_str()?;
        if !msg["parent_tool_use_id"].is_null() {
            return Some(false);
        }
        if kind == "result" {
            self.results += 1;
            self.result_usage = provider_usage(&msg);
        }
        self.rejected |= matches!(kind, "error" | "failed" | "blocked")
            || msg.get("is_error").is_some_and(|v| v != false)
            || msg.get("error").is_some_and(|v| !v.is_null())
            || msg["subtype"]
                .as_str()
                .is_some_and(|s| s.starts_with("error"));
        self.last = msg;
        Some(true)
    }

    fn finish(self, open: bool) -> Option<Decoded> {
        let Self {
            last,
            results,
            result_usage,
            rejected,
        } = self;
        if results > 1 {
            return Some(Decoded::Conflict(None));
        }
        if results == 1 {
            if last["type"] != "result" {
                return Some(Decoded::Conflict(result_usage));
            }
            if !open {
                return Some(Decoded::Final(last));
            }
        }
        if let Some(report) = draft(&last) {
            if report.outcome != RunOutcome::Done {
                return Some(Decoded::Conflict(result_usage));
            }
            if !rejected {
                return Some(Decoded::Draft(report, result_usage));
            }
        }
        (results == 1).then_some(Decoded::Conflict(result_usage))
    }

    fn checkpoint(&self, journal: &mut Journal) -> io::Result<()> {
        if self.results > 1 || (self.results == 1 && self.last["type"] != "result") {
            return journal.snapshot(Evidence::Reject);
        }
        if let Some(report) = draft(&self.last) {
            if report.outcome != RunOutcome::Done || self.rejected {
                return journal.snapshot(Evidence::Reject);
            }
            return journal.snapshot(Evidence::Report(&report));
        }
        // A terminal verdict takes precedence over the adapter, including
        // a refusal or disagreement between result and structured_result.
        if self.results == 1 && contains_verdict(&self.last) {
            return journal.snapshot(Evidence::Reject);
        }
        journal.snapshot(Evidence::Adapter)
    }
}

/// Persist only normalized terminal answers as lines arrive. Waiting for
/// wait_with_output would lose even a flushed answer on a parent crash.
pub(super) fn read_stream(
    mut reader: impl BufRead,
    mut journal: Option<&mut Journal>,
    terminal: Option<&std::sync::OnceLock<std::time::Instant>>,
) -> io::Result<Option<Decoded>> {
    let mut messages = Messages::default();
    let mut line = Vec::new();
    let mut denied = false;
    // #94: cap a single line like the wire frame so one giant line cannot OOM
    // the runner; an oversized line rejects the attempt and drains the rest.
    const MAX_LINE: u64 = 4 * 1024 * 1024;
    loop {
        line.clear();
        let n = io::Read::take(&mut reader, MAX_LINE + 1).read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if n as u64 > MAX_LINE {
            if let Some(slot) = &mut journal {
                slot.snapshot(Evidence::Reject)?;
            }
            io::copy(&mut reader, &mut io::sink())?;
            return Ok(Some(Decoded::Conflict(None)));
        }
        let observed = serde_json::from_slice(&line)
            .ok()
            .and_then(|v| messages.observe(v));
        if let Some(end) = terminal
            && observed == Some(true)
        {
            if messages.last["type"] == "result" {
                let _ = end.set(std::time::Instant::now());
            }
            // In headless mode a refused tool request can be followed by a
            // perfectly formatted success report. It is not proof of delivery.
            denied |= messages.last["message"]["content"]
                .as_array()
                .is_some_and(|parts| {
                    parts.iter().any(|p| {
                        p["type"] == "tool_result"
                            && p["is_error"] == true
                            && p["content"]
                                .as_str()
                                .is_some_and(|s| s.contains("permission was declined"))
                    })
                });
        }
        if let Some(slot) = &mut journal {
            match observed {
                _ if denied => slot.snapshot(Evidence::Reject)?,
                Some(true) => messages.checkpoint(slot)?,
                Some(false) => {}
                None => slot.snapshot(Evidence::Reject)?,
            }
        }
        if observed.is_none() {
            io::copy(&mut reader, &mut io::sink())?;
            // A damaged envelope may hide a conflicting root verdict.
            // Do not pick the adapter or launch a fallback on this input.
            return Ok(Some(Decoded::Conflict(None)));
        }
    }
    if denied {
        return Ok(Some(Decoded::Conflict(messages.result_usage)));
    }
    Ok(messages.finish(false))
}

pub(super) fn decode(stdout: &str, stream: bool) -> Option<Decoded> {
    if stream {
        return read_stream(stdout.as_bytes(), None, None).ok()?;
    }
    // Only the closing bracket of the outer array may be missing.
    let open = stdout.trim_start().starts_with('[') && !stdout.trim_end().ends_with(']');
    let value: Value = if open {
        serde_json::from_str(&format!("{stdout}]")).ok()?
    } else {
        serde_json::from_str(stdout).ok()?
    };
    let mut messages = Messages::default();
    match value {
        Value::Array(items) => {
            for msg in items {
                messages.observe(msg)?;
            }
        }
        msg => {
            messages.observe(msg)?;
        }
    }
    messages.finish(open)
}

fn draft(last: &Value) -> Option<RunReport> {
    let report = match last["type"].as_str()? {
        "result" => {
            if last.get("subtype").is_some_and(|s| s != "success") {
                return None;
            }
            let report = parse_report(last, ReportMode::Strict).ok()?;
            if !last["structured_result"].is_null()
                && !last["result"].is_null()
                && text_report(last["result"].as_str()?)? != report
            {
                return None;
            }
            report
        }
        "assistant" => {
            let message = &last["message"];
            if message["role"] != "assistant"
                || message.get("type").is_some_and(|kind| kind != "message")
                || !message["tool_calls"].is_null()
                || (!message["stop_reason"].is_null() && message["stop_reason"] != "end_turn")
            {
                return None;
            }
            let [block] = message["content"].as_array()?.as_slice() else {
                return None;
            };
            if block["type"] != "text" {
                return None;
            }
            text_report(block["text"].as_str()?)?
        }
        _ => return None,
    };
    Some(report)
}

/// Even malformed combinations of structured and textual reports must not
/// fall through to a second, unrelated adapter answer.
pub(super) fn contains_verdict(result: &Value) -> bool {
    parse_report(result, ReportMode::Handoff).is_ok()
        || result["result"].as_str().and_then(text_report).is_some()
}

pub(super) fn text_report(text: &str) -> Option<RunReport> {
    parse_report(&json!({"result": text}), ReportMode::Strict).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DONE: &str = r#"{"outcome":"done","summary":"ok"}"#;

    fn candidate(stdout: &str, stream: bool) -> Option<(RunReport, Option<Value>)> {
        match decode(stdout, stream)? {
            Decoded::Draft(report, usage) => Some((report, usage)),
            _ => None,
        }
    }

    fn stream_result(stdout: &str) -> Option<Value> {
        match decode(stdout, true)? {
            Decoded::Final(result) => Some(result),
            _ => None,
        }
    }

    fn assistant(text: &str) -> Value {
        json!({"type":"assistant", "parent_tool_use_id":null, "message":{"role":"assistant","type":"message","stop_reason":null,
            "content":[{"type":"text", "text":text}], "usage":{"input_tokens":99}}})
    }

    #[test]
    fn child_tool_results_never_replace_the_root_answer() {
        let child = json!({"type":"result", "parent_tool_use_id":"nested", "result":DONE});
        let root = json!({"type":"result", "is_error":true, "result":"failed"});
        let answer = assistant(DONE);
        assert!(
            super::super::parse_qwen_output(&child.to_string(), ReportMode::Strict, false).is_err()
        );
        assert!(stream_result(&child.to_string()).is_none());
        assert!(candidate(&format!("[{child}"), false).is_none());
        assert!(candidate(&format!("[{child},{answer}]"), false).is_some());
        assert!(candidate(&format!("[{root},{answer}]"), false).is_none());
        let stream = format!("{child}\n{root}\n");
        assert_eq!(stream_result(&stream), Some(root.clone()));
        assert_eq!(
            stream_result(&format!("{root}\n{child}")),
            Some(root.clone())
        );
        assert!(candidate(&format!("[{answer},{child}]"), false).is_some());
        assert!(candidate(&format!("{answer}\n{child}"), true).is_some());
        assert!(matches!(
            super::super::parse_qwen_output(
                &format!("[{root},{child}]"),
                ReportMode::Strict,
                false
            ),
            Ok(super::super::ParsedOutput::Error { .. })
        ));
    }

    #[test]
    fn contradictory_root_results_cannot_finish_or_select_a_price() {
        let first = json!({"type":"result", "is_error":true, "total_cost_usd":0.000005});
        let last = json!({"type":"result", "result":DONE, "total_cost_usd":0.000007});
        let error = json!({"type":"error"});
        for (s, stream) in [
            (format!("[{first},{last}]"), false),
            (format!("{first}\n{last}\n"), true),
        ] {
            assert!(matches!(decode(&s, stream), Some(Decoded::Conflict(None))));
        }
        for (s, stream) in [
            (format!("[{last},{error}]"), false),
            (format!("{last}\n{error}\n"), true),
        ] {
            assert!(
                matches!(decode(&s,stream),Some(Decoded::Conflict(Some(usage)))
                if usage["total_cost_usd"] == json!(0.000007))
            );
        }
    }

    #[test]
    fn stream_keeps_separate_thinking_out_of_the_report_and_prefers_terminal_errors() {
        let init = json!({"type":"system","subtype":"init"});
        let event = json!({"type":"stream_event","event":{"type":"goal_state"}});
        let thinking = json!({"type":"thinking","thinking":"draft","signature":""});
        let mut draft = assistant("");
        draft["message"]["content"][0] = thinking.clone();
        let mut answer = assistant(DONE);
        let lines = format!("{init}\n{event}\n{draft}\n{answer}\n");
        assert!(candidate(&lines, true).is_some());
        assert_eq!(stream_result(&lines), None);
        let result = r#"{"type":"result","is_error":true}"#;
        let full = format!("{lines}{result}\r\n");
        assert_eq!(
            stream_result(&full),
            Some(serde_json::from_str(result).unwrap())
        );
        assert!(candidate(&full, true).is_none());
        for invalid in [
            format!("{full}{result}"),
            format!("{full}{{"),
            format!("bad\n{result}"),
            format!("null\n{result}"),
        ] {
            assert!(stream_result(&invalid).is_none());
        }
        answer["parent_tool_use_id"] = json!("tool");
        assert!(candidate(&answer.to_string(), true).is_none());
        answer["parent_tool_use_id"] = Value::Null;
        answer["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(thinking);
        assert!(candidate(&answer.to_string(), true).is_none());
    }

    #[test]
    fn only_a_terminal_result_in_an_open_array_supplies_usage() {
        let result = json!({"type":"result","is_error":false,"subtype":"success",
            "result":DONE,"total_cost_usd":0.001,"usage":{"input_tokens":7}});
        let prefix = format!("[{}, {result}", assistant(DONE));
        let (report, usage) = candidate(&prefix, false).unwrap();
        assert_eq!(report.summary, "ok");
        assert_eq!(
            usage,
            Some(json!({"total_cost_usd":0.001,"input_tokens":7}))
        );
        for tail in ["]", ",", ",{", ",null", ",garbage"] {
            assert!(candidate(&format!("{prefix}{tail}"), false).is_none());
        }
        assert!(candidate(&format!("{prefix},{result}"), false).is_none());
        assert!(candidate(&format!("{prefix},{}", assistant(DONE)), false).is_none());
        assert!(candidate(&result.to_string(), true).is_none());
        for extra in [
            json!({"is_error":true}),
            json!({"subtype":"error_during_execution"}),
            json!({"error":{"message":"failed"}}),
            json!({"structured_result":{"outcome":"blocked","summary":"stop"}}),
            json!({"structured_result":{"outcome":"done","summary":"ok"},"result":"invalid"}),
        ] {
            let mut bad = result.clone();
            bad.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(candidate(&format!("[{bad}"), false).is_none());
        }
    }

    #[test]
    fn empty_or_negative_replies_never_become_candidates() {
        for stream in [false, true] {
            assert!(candidate("", stream).is_none());
            assert!(candidate("   ", stream).is_none());
        }
        for reply in [
            assistant(""),
            json!({"type":"error","error":"interrupted"}),
            json!({"type":"result","is_error":true,"result":DONE}),
            json!({"type":"result","result":""}),
            json!({"type":"result","structured_result":{"outcome":"done","summary":" "}}),
            json!({"type":"result","structured_result":{"outcome":"failed","summary":"stop"}}),
            json!({"type":"result","structured_result":{"outcome":"blocked","summary":"stop"}}),
        ] {
            assert!(candidate(&reply.to_string(), true).is_none());
            assert!(candidate(&format!("[{reply}"), false).is_none());
        }
    }

    #[test]
    fn assistant_must_be_final_complete_and_text_only() {
        let answer = assistant(DONE);
        for (prefix, stream) in [(format!("[{answer}"), false), (answer.to_string(), true)] {
            let (report, usage) = candidate(&prefix, stream).unwrap();
            assert_eq!(report.summary, "ok");
            assert_eq!(usage, None);
            assert!(candidate(&prefix[..prefix.len() - 1], stream).is_none());
        }
        let error = json!({"type":"result","is_error":true});
        for invalid in [
            format!("{answer}\n{error}"),
            format!("{error}\n{answer}"),
            format!("{answer}\n{{"),
            format!("bad\n{answer}"),
        ] {
            assert!(candidate(&invalid, true).is_none());
        }
        for text in [
            "done",
            &format!("example: {DONE}"),
            &format!("{DONE}{DONE}"),
            r#"{"outcome":"failed","summary":"stop"}"#,
            r#"{"outcome":"blocked","summary":"stop"}"#,
            r#"{"checks":[{"outcome":"done","summary":"example"}"#,
        ] {
            assert!(candidate(&assistant(text).to_string(), true).is_none());
        }
        for kind in ["thinking", "reasoning", "tool_use"] {
            let mut bad = assistant(DONE);
            bad["message"]["content"][0]["type"] = json!(kind);
            assert!(candidate(&bad.to_string(), true).is_none());
        }
    }

    #[test]
    fn declined_tool_text_is_only_a_fallback_contract() {
        let terminal = std::sync::OnceLock::new();
        let declined = json!({"type":"assistant","parent_tool_use_id":null,
            "message":{"role":"assistant","content":[
                {"type":"tool_result","is_error":true,
                 "content":"The user denied permission. permission was declined"}]}});
        let answer = assistant(DONE);
        let stream = format!("{declined}\n{answer}\n");
        // The legacy wording still rejects a following success report.
        assert!(matches!(
            read_stream(stream.as_bytes(), None, Some(&terminal)).unwrap(),
            Some(Decoded::Conflict(_))
        ));
        // A reworded denial is NOT caught by the text fallback; the structural
        // scope_denied guard in the runner covers that case independently.
        let reworded = json!({"type":"assistant","parent_tool_use_id":null,
            "message":{"role":"assistant","content":[
                {"type":"tool_result","is_error":true,
                 "content":"The operation was not approved"}]}});
        let stream = format!("{reworded}\n{answer}\n");
        assert!(matches!(
            read_stream(stream.as_bytes(), None, Some(&terminal)).unwrap(),
            Some(Decoded::Draft(..))
        ));
    }
}
