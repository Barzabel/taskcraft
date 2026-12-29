//! Network dispatch is a separate CLI action. No board endpoint calls this.
use super::*;
use crate::runner::process::{Limit, Process};
use std::io::{Read, Write};
use std::process::Command;
use std::time::{Duration, Instant};

const ENDPOINT: &str = "https://openrouter.ai/api/v1";
// A conservative reservation for one text request, with the input and
// output limits and provider price caps enforced again by the adapter.
pub(super) const MAX_PAID: u64 = 50000;

fn unsent(status: &str) -> Value {
    json!({"status":status,"ok":false,"unsent":true,"cost_microusd":0})
}

pub(super) fn transport(body: Value) -> Result<Value> {
    let Some(key) = std::env::var_os("OPENROUTER_API_KEY").filter(|s| !s.is_empty()) else {
        return Ok(unsent("missing_key"));
    };
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let exe = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    let Some(python) = std::env::split_paths(&paths)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(exe))
        .find(|p| p.is_file())
    else {
        return Ok(unsent("no_python"));
    };
    let Ok(scratch) = tempfile::Builder::new()
        .prefix("taskcraft-transport-")
        .tempdir()
    else {
        return Ok(unsent("no_temp_directory"));
    };
    let mut command = Command::new(python);
    command.env_clear().current_dir(scratch.path()).args([
        "-I",
        "-B",
        "-X",
        "utf8",
        "-c",
        include_str!("../../../scripts/assist_transport.py"),
    ]);
    for name in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "PATHEXT",
        "COMSPEC",
        "OS",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "PROCESSOR_ARCHITECTURE",
        "LANG",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in [
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        command.env(name, scratch.path());
    }
    command.env("OPENROUTER_API_KEY", key);
    let Ok(mut process) = Process::spawn(&mut command) else {
        return Ok(unsent("no_python"));
    };
    let mut stdin = process.child.stdin.take().ok_or_else(unavailable)?;
    let stdout = process.child.stdout.take().ok_or_else(unavailable)?;
    let mut stderr = process.child.stderr.take().ok_or_else(unavailable)?;
    let write = std::thread::spawn(move || stdin.write_all(body.to_string().as_bytes()));
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(160001).read_to_end(&mut bytes).map(|_| bytes)
    });
    let errors = std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let mut limit = Limit::new(Some(Duration::from_secs(220)), &|| false);
    let status = process.wait(&mut limit);
    if status.is_err() {
        process.terminate()
    }
    let wrote = write.join();
    let bytes = output.join();
    let _ = errors.join();
    if matches!(status,Ok(Ok(s)) if s.success())
        && matches!(wrote, Ok(Ok(())))
        && let Ok(Ok(bytes)) = bytes
        && bytes.len() <= 160000
        && let Ok(v) = serde_json::from_slice::<Value>(&bytes)
        && v.is_object()
    {
        return Ok(v);
    }
    Ok(json!({"ok":false,"status":"no_receipt"}))
}

fn checked(store: &Store, prompt: &Value, confirm: &str, client: &str) -> Result<Option<Value>> {
    if prompt["route"] == "subscription" {
        return Err(invalid("Подписка требует ручной работы в Qwen Code."));
    }
    if prompt["packet"] != confirm {
        return Err(focus::changed());
    }
    Ok(cooldown::current(store, prompt)?.map(|wait| {
        json!({"status":"cooldown","ok":false,"unsent":true,"saved":false,"advisory":true,
            "route":"free","requested":prompt["model"],"purpose":prompt["purpose"],
            "packet":confirm,"client":client,"cost_microusd":0,"cooldown":wait})
    }))
}

impl Store {
    pub(crate) fn send_advice(
        &self,
        project: &str,
        id: u64,
        req: Request,
        confirm: &str,
        client: &str,
    ) -> Result<Value> {
        self.send_with(project, id, req, confirm, client, transport)
    }

    pub(super) fn send_with(
        &self,
        project: &str,
        id: u64,
        req: Request,
        confirm: &str,
        client: &str,
        submit: impl FnOnce(Value) -> Result<Value>,
    ) -> Result<Value> {
        let mut out = self.send_once(project, id, req, confirm, client, submit)?;
        routing::note_unusable(self, project, id, &mut out);
        Ok(out)
    }

    fn send_once(
        &self,
        project: &str,
        id: u64,
        mut req: Request,
        confirm: &str,
        client: &str,
        submit: impl FnOnce(Value) -> Result<Value>,
    ) -> Result<Value> {
        if req.action != "prepare"
            || req.reply.is_some()
            || req.packet.is_some()
            || !matches!(client, "http" | "qwen")
        {
            return Err(invalid(
                "Для отправки нужен исходный запрос prepare и клиент http или qwen.",
            ));
        }
        let initial = prepare(self, project, id, &req)?;
        if let Some(blocked) = checked(self, &initial, confirm, client)? {
            return Ok(blocked);
        }
        let dir = self.project_dir(project)?;
        let workdir = self.binding(project)?.map_or(dir, |b| b.root);
        let _permit = self
            .wait_station(project, Some(id), "advice", &workdir, || Ok(()))
            .map_err(|e| StoreError::Workflow(e.to_string()))?;
        let p = prepare(self, project, id, &req)?;
        // A different project can receive a 429 while we wait for this slot.
        if let Some(blocked) = checked(self, &p, confirm, client)? {
            return Ok(blocked);
        }
        let request_id = p["selection"]["request_id"].as_str().unwrap_or(confirm);
        let folder = self
            .local_dir(project)?
            .join("opinions")
            .join(id.to_string());
        {
            let _guard = station::guard(&folder).map_err(|_| unavailable())?;
            let rows = load(&folder)?;
            if p.get("selection").is_some()
                && rows
                    .iter()
                    .any(|op| routing::pending(op, p["stamp"].as_str().unwrap_or_default()))
            {
                return Err(invalid(
                    "Сначала проверьте предыдущий ответ автовыбора на текущей версии задачи.",
                ));
            }
            if rows.len() >= 512
                || rows
                    .iter()
                    .any(|op| op.packet == confirm || op.packet == request_id)
            {
                return Err(invalid(
                    "Пакет уже получил ответ или журнал заполнен. Проверьте историю.",
                ));
            }
        }
        let paid = p["route"] == "paid";
        let charge = if paid {
            let h = self
                .reserve_account(project, id, None, request_id, ENDPOINT, Some(MAX_PAID))?
                .ok_or_else(unavailable)?;
            if let Err(e) = self.reserve_advice(project, id, &h.id, MAX_PAID) {
                self.cancel_account(&h)?;
                return Err(e);
            }
            Some(h)
        } else {
            None
        };
        let started = Instant::now();
        let mut data =
            json!({"model":p["model"],"route":p["route"],"text":p["text"],"client":client});
        if req.oss {
            data["oss"] = json!(true);
        }
        if p.get("reasoning_effort").is_some() {
            data["reasoning_effort"] = p["reasoning_effort"].clone();
            data["max_tokens"] = p["max_tokens"].clone();
        }
        let receipt = submit(data)?;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let cost = receipt["cost_microusd"].as_u64();
        if let Some(h) = &charge {
            if receipt["unsent"] == true && cost == Some(0) && receipt["ok"] != true {
                self.cancel_advice(project, &h.id)?;
                self.cancel_account(h)?;
            } else if let Some(price) = cost {
                self.advice_price(project, &h.id, price)?;
                self.finish_account(h, Some(price))?;
            }
        }
        let mut out = json!({"ok":false,"status":receipt["status"],"packet":confirm,"saved":false,
            "purpose":p["purpose"],"client":client,"route":p["route"],"requested":p["model"],
            "actual":receipt["actual"],"cost_microusd":cost,"input_tokens":receipt["input_tokens"],
            "output_tokens":receipt["output_tokens"],"qwen_exit":receipt["qwen_exit"],"qwen_echo":receipt["qwen_echo"],
            "elapsed_ms":elapsed_ms,"advisory":true});
        if p.get("reasoning_effort").is_some() {
            out["reasoning_effort"] = p["reasoning_effort"].clone();
            out["max_tokens"] = p["max_tokens"].clone();
        }
        if cost.is_none()
            && let Some(h) = charge
        {
            out["unresolved"] = json!(h.id)
        }
        if receipt["ok"] != true {
            if !paid && receipt["status"] == "http_429" {
                if receipt["retryable"] == false {
                    out["retryable"] = json!(false);
                } else if let Some(wait) = cooldown::record(self, &p, &receipt["retry"])? {
                    out["cooldown"] = wait;
                }
            }
            return Ok(out);
        }
        let model = receipt["actual"].as_str().unwrap_or_default();
        let requested = p["model"].as_str().unwrap_or_default();
        let valid = if paid {
            cost.is_some() && model == requested && matches!(model, DEFAULT_PAID | PAID_NANO)
        } else {
            cost == Some(0)
                && valid_free(model)
                && model != "openrouter/free"
                && (requested == "openrouter/free"
                    || requested.starts_with('~')
                    || model == requested)
        };
        if !valid
            || (client == "qwen" && (receipt["qwen_echo"] != true || receipt["qwen_exit"] != 0))
        {
            out["status"] = json!("invalid_receipt");
            return Ok(out);
        }
        let Ok(reply) = serde_json::from_str::<Reply>(receipt["text"].as_str().unwrap_or_default())
        else {
            out["status"] = json!("invalid_reply");
            return Ok(out);
        };
        req.action = "save".into();
        req.packet = Some(confirm.into());
        req.reply = Some(reply.clone());
        let automatic = p.get("selection").is_some();
        let measurement = (paid && p["reasoning_effort"] == "low").then(|| routing::Measurement {
            priority: p["selection"]["priority"].as_str().map(str::to_owned),
            cost_microusd: cost.expect("validated receipt"),
            elapsed_ms,
        });
        if automatic {
            // The chosen worker can change while a request is in flight. Validate the
            // reply against the confirmed model and snapshot, never a new winner.
            req.model = Some(requested.to_owned());
            req.priority = None;
            req.reasoning_effort = Some("low".into());
            req.max_tokens = p["max_tokens"].as_u64().map(|cap| cap as u16);
            out["selection"] = p["selection"].clone();
        }
        match self.save_advice(project, id, req, Some((model, measurement))) {
            Ok(_) => {
                out["reply"] = json!(reply);
                out["ok"] = json!(!automatic);
                out["saved"] = json!(true);
                if paid && p["reasoning_effort"] == "low" {
                    out["usable"] = json!(false);
                }
                if automatic {
                    out["status"] = json!("verification_required");
                }
            }
            Err(StoreError::InvalidQuery(_)) => out["status"] = json!("invalid_reply"),
            Err(StoreError::WorkspaceConflict(_)) => out["status"] = json!("stale"),
            Err(_) => out["status"] = json!("save_failed"),
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};

    mod auto_tests;
    fn setup() -> (TempDir, Store) {
        let root = tempdir().unwrap();
        let db = Store::new(root.path());
        db.project_create("p").unwrap();
        db.task_create(
            "p",
            "Internal goal",
            "Previous answer",
            Some("pending"),
            None,
            None,
            None,
        )
        .unwrap();
        db.set_team_budget("p", Some(100000)).unwrap();
        let local = db.local_root().unwrap();
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("accounts.json"),br#"{"accounts":{"shared":{"limit_microusd":200000,"endpoints":["https://openrouter.ai/api/v1"]}}}"#).unwrap();
        (root, db)
    }

    fn task(route: &str, question: &str) -> Request {
        serde_json::from_value(json!({"action":"prepare","route":route,"purpose":"tests",
            "public":route=="free","question":question,"excerpt":"allow(n) = n > 0"}))
        .unwrap()
    }

    fn answer(cost: Option<u64>) -> Value {
        json!({"status":"ok","ok":true,"actual":DEFAULT_PAID,"input_tokens":34,"output_tokens":29,
            "cost_microusd":cost,"text":r#"{"verdict":"proposal","evidence":"zero fails","check":"assert allow(0)"}"#})
    }

    fn simulate(db: &Store, route: &str, question: &str, reply: Value) -> Result<Value> {
        let req = task(route, question);
        let prepared = prepare(db, "p", 1, &req)?;
        db.send_with(
            "p",
            1,
            req,
            prepared["packet"].as_str().unwrap(),
            "http",
            |body| {
                assert_eq!(body["text"], prepared["text"]);
                assert!(!body.to_string().contains("Previous answer"));
                if route == "free" {
                    assert!(!body.to_string().contains("Internal goal"))
                }
                Ok(reply)
            },
        )
    }

    fn low_request(model: &str, cap: u16) -> Request {
        serde_json::from_value(json!({"action":"prepare","route":"paid","purpose":"tests",
            "model":model,"reasoning_effort":"low","max_tokens":cap,
            "question":"bounds","excerpt":"allow(n) = n > 0"}))
        .unwrap()
    }

    #[test]
    fn paid_low_binds_effort_limit_and_model_before_spending() {
        let (_temp, db) = setup();
        let other = "mistralai/mistral-5-nano";
        let legacy = prepare(&db, "p", 1, &task("paid", "bounds")).unwrap();
        assert!(legacy.get("reasoning_effort").is_none());
        let view = prepare(&db, "p", 1, &low_request(DEFAULT_PAID, 1536)).unwrap();
        assert_eq!(view["text"], legacy["text"]);
        assert_ne!(view["packet"], legacy["packet"]);
        for request in [
            task("paid", "bounds"),
            low_request(DEFAULT_PAID, 3072),
            low_request(other, 1536),
        ] {
            let result = db.send_with(
                "p",
                1,
                request,
                view["packet"].as_str().unwrap(),
                "http",
                |_| panic!("mismatched confirmation reached the provider"),
            );
            assert!(result.is_err());
        }
        let status = &db.account_status().unwrap()["accounts"]["shared"];
        assert_eq!(status["known_microusd"], 0);
        assert_eq!(status["reserved_microusd"], 0);
        for (model, limit) in [
            ("unlisted/model", 1536),
            (DEFAULT_PAID, 9999),
            ("vendor/free:free", 1536),
        ] {
            assert!(prepare(&db, "p", 1, &low_request(model, limit)).is_err());
        }
        for route in ["free", "subscription"] {
            let mut r = low_request(DEFAULT_PAID, 1536);
            r.model = None;
            r.route = Some(route.into());
            r.public = route == "free";
            assert!(prepare(&db, "p", 1, &r).is_err());
        }
    }

    #[test]
    fn paid_low_preview_defaults_are_explicit_and_oss_stays_separate() {
        let (_temp, db) = setup();
        let mut r = task("paid", "bounds");
        r.model = Some(PAID_NANO.into());
        let shown = prepare(&db, "p", 1, &r).unwrap();
        assert_eq!(shown["reasoning_effort"], "low");
        assert_eq!(shown["max_tokens"], 1536);
        let same = prepare(&db, "p", 1, &low_request(PAID_NANO, 1536)).unwrap();
        assert_eq!(shown["packet"], same["packet"]);
        r.reasoning_effort = Some("high".into());
        assert!(prepare(&db, "p", 1, &r).is_err());
        let mut r = task("paid", "bounds");
        r.max_tokens = Some(3072);
        assert!(prepare(&db, "p", 1, &r).is_err());
        r.reasoning_effort = Some("low".into());
        r.public = true;
        r.oss = true;
        assert!(prepare(&db, "p", 1, &r).is_err());
    }

    #[test]
    fn paid_low_checks_exact_receipt_and_saves_options() {
        let (_temp, db) = setup();
        let model = "mistralai/mistral-5-nano";
        let req = low_request(model, 1536);
        let view = prepare(&db, "p", 1, &req).unwrap();
        assert_eq!(view["model"], model);
        assert_eq!(view["reasoning_effort"], "low");
        assert_eq!(view["max_tokens"], 1536);
        let packet = view["packet"].as_str().unwrap();
        let mismatch = db
            .send_with("p", 1, req, packet, "http", |_| Ok(answer(Some(11))))
            .unwrap();
        assert_eq!(mismatch["status"], "invalid_receipt");
        assert_eq!(mismatch["saved"], false);
        let replay = db.send_with("p", 1, low_request(model, 1536), packet, "http", |_| {
            panic!("a billed response cannot be replayed")
        });
        assert!(replay.is_err());
        let next = low_request(model, 3072);
        let preview = prepare(&db, "p", 1, &next).unwrap();
        let confirmed = preview["packet"].as_str().unwrap();
        assert_ne!(confirmed, packet);
        let ok = db
            .send_with("p", 1, next, confirmed, "http", |body| {
                assert_eq!(body["model"], model);
                assert_eq!(body["reasoning_effort"], "low");
                assert_eq!(body["max_tokens"], 3072);
                let mut reply = answer(Some(19));
                reply["actual"] = json!(model);
                Ok(reply)
            })
            .unwrap();
        assert_eq!(ok["saved"], true);
        let history = serde_json::from_value(json!({"action":"history"})).unwrap();
        let saved = db.assist("p", 1, history).unwrap();
        let op = &saved["items"][0];
        assert_eq!(op["actual"], model);
        assert_eq!(op["max_tokens"], 3072);
        assert_eq!(op["reasoning_effort"], "low");
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 30);
        assert_eq!(
            db.account_status().unwrap()["accounts"]["shared"]["known_microusd"],
            30
        );
    }

    #[test]
    fn send_discards_a_stale_reply_but_keeps_both_charges() {
        let (_temp, db) = setup();
        let req = task("paid", "a task may change");
        let p = prepare(&db, "p", 1, &req).unwrap();
        let out = db
            .send_with("p", 1, req, p["packet"].as_str().unwrap(), "http", |_| {
                db.task_update(
                    "p",
                    1,
                    Some("Changed while waiting"),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )?;
                Ok(answer(Some(161)))
            })
            .unwrap();
        assert_eq!(out["status"], "stale");
        assert_eq!(out["saved"], false);
        assert!(out.get("reply").is_none());
        let req = serde_json::from_value(json!({"action":"history"})).unwrap();
        assert_eq!(db.assist("p", 1, req).unwrap()["items"], json!([]));
        assert_eq!(
            db.account_status().unwrap()["accounts"]["shared"]["known_microusd"],
            161
        );
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 161);
    }

    #[test]
    fn send_public_never_receives_project_metadata_or_the_earlier_answer() {
        let (_temp, db) = setup();
        let req = task("free", "public question");
        let p = prepare(&db, "p", 1, &req).unwrap();
        let result = db
            .send_with("p", 1, req, p["packet"].as_str().unwrap(), "http", |body| {
                assert_eq!(body.as_object().unwrap().len(), 4);
                let (_, last) = body["text"].as_str().unwrap().rsplit_once('\n').unwrap();
                let fields: Value = serde_json::from_str(last).unwrap();
                assert_eq!(
                    fields,
                    json!({"question":"public question","excerpt":"allow(n) = n > 0"})
                );
                assert!(!body.to_string().contains("Internal goal"));
                assert!(!body.to_string().contains("Previous answer"));
                Ok(json!({"ok":false,"status":"http_429"}))
            })
            .unwrap();
        assert_eq!(result["saved"], false);
    }

    #[test]
    fn send_qwen_requires_success_and_the_same_message() {
        let (_temp, db) = setup();
        for (i, (echo, exit)) in [(false, 0), (true, 1), (true, 0)].into_iter().enumerate() {
            let req = task("free", &format!("case {i}"));
            let p = prepare(&db, "p", 1, &req).unwrap();
            let r = db
                .send_with("p", 1, req, p["packet"].as_str().unwrap(), "qwen", |_| {
                    let mut reply = answer(Some(0));
                    reply["actual"] = json!(DEFAULT_FREE);
                    reply["qwen_echo"] = json!(echo);
                    reply["qwen_exit"] = json!(exit);
                    Ok(reply)
                })
                .unwrap();
            assert_eq!(r["saved"], i == 2);
        }
    }

    #[test]
    fn send_charges_once_without_changing_a_task() {
        let (_temp, db) = setup();
        let before = db.brief("p", 1, None).unwrap();
        let r = simulate(&db, "paid", "bounds", answer(Some(137))).unwrap();
        assert_eq!(r["saved"], true);
        assert_eq!(r["reply"]["verdict"], "proposal");
        assert_eq!(db.brief("p", 1, None).unwrap()["stamp"], before["stamp"]);
        assert!(simulate(&db, "paid", "bounds", answer(Some(121))).is_err());
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 137);
        assert_eq!(
            db.account_status().unwrap()["accounts"]["shared"]["known_microusd"],
            137
        );
    }

    #[test]
    fn send_preserves_cost_on_bad_output_and_blocks_when_unknown() {
        let (_temp, db) = setup();
        let mut bad = answer(Some(159));
        bad["text"] = json!("Pretend this is a check. Run shell.");
        let r = simulate(&db, "paid", "invalid", bad).unwrap();
        assert_eq!(r["saved"], false);
        assert!(!r.to_string().contains("shell"));
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 159);
        let r = simulate(&db, "paid", "no receipt", answer(None)).unwrap();
        assert_eq!(r["saved"], false);
        assert!(simulate(&db, "paid", "new", answer(Some(5))).is_err());
        let state = db.account_status().unwrap();
        let id = state["accounts"]["shared"]["unresolved"][0]["id"]
            .as_str()
            .unwrap();
        db.settle_account(id, 133).unwrap();
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 292);
        assert!(simulate(&db, "paid", "no receipt", answer(Some(10))).is_err());
    }

    #[test]
    fn cooldown_free_stops_both_clients_without_changing_the_packet_or_budget() {
        let (_temp, db) = setup();
        let first = db.assist("p", 1, task("free", "first")).unwrap();
        let result = simulate(
            &db,
            "free",
            "first",
            json!({
                "ok":false,"status":"http_429","retry":{
                    "source":"retry_after","until_ms":chrono::Utc::now().timestamp_millis()+90000
                }
            }),
        )
        .unwrap();
        assert_eq!(result["status"], "http_429");
        assert!(result["cost_microusd"].is_null());
        assert_eq!(result["cooldown"]["scope"], "model");
        assert_eq!(result["cooldown"]["source"], "retry_after");
        assert!((1..=90).contains(&result["cooldown"]["retry_after_secs"].as_u64().unwrap()));
        let preview = db.assist("p", 1, task("free", "first")).unwrap();
        assert_eq!(first["packet"], preview["packet"]);
        assert_eq!(
            preview["cooldown"]["retry_at"],
            result["cooldown"]["retry_at"]
        );
        for client in ["http", "qwen"] {
            let request = task("free", "other question");
            let p = prepare(&db, "p", 1, &request).unwrap();
            let blocked = db
                .send_with(
                    "p",
                    1,
                    request,
                    p["packet"].as_str().unwrap(),
                    client,
                    |_| panic!("sent while throttled"),
                )
                .unwrap();
            assert_eq!(blocked["status"], "cooldown");
            assert_eq!(blocked["unsent"], true);
            assert_eq!(blocked["saved"], false);
            assert_eq!(blocked["ok"], false);
            assert_eq!(blocked["cost_microusd"], 0);
            assert_eq!(
                blocked["cooldown"]["retry_at"],
                preview["cooldown"]["retry_at"]
            );
        }
        assert!(
            db.send_with("p", 1, task("free", "first"), "stale", "http", |_| panic!(
                "submitted a stale packet"
            ))
            .is_err()
        );
        let mut other = task("free", "other");
        other.model = Some(FREE_REVIEW.into());
        let alt = db.assist("p", 1, other).unwrap();
        assert!(alt.get("cooldown").is_none());
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 0);
        assert_eq!(
            db.account_status().unwrap()["accounts"]["shared"]["remaining_microusd"],
            200000
        );
    }

    #[test]
    fn cooldown_shared_reset_only_affects_free_routes() {
        let (_temp, db) = setup();
        let result = simulate(&db, "free", "a", json!({
            "ok":false,"status":"http_429","retry":{
                "source":"reset","shared":true,"until_ms":chrono::Utc::now().timestamp_millis()+120000
            }
        })).unwrap();
        assert_eq!(result["cooldown"]["scope"], "free");
        for model in [FREE_REVIEW, "openrouter/free"] {
            let mut r = task("free", "b");
            r.model = Some(model.into());
            let packet = prepare(&db, "p", 1, &r).unwrap();
            let out = db
                .send_with(
                    "p",
                    1,
                    r,
                    packet["packet"].as_str().unwrap(),
                    "qwen",
                    |_| panic!("bypassed shared pause"),
                )
                .unwrap();
            assert_eq!(out["cooldown"]["scope"], "free");
        }
        for route in ["subscription", "paid"] {
            assert!(
                db.assist("p", 1, task(route, "next"))
                    .unwrap()
                    .get("cooldown")
                    .is_none()
            );
        }
        assert_eq!(
            simulate(&db, "paid", "separate", answer(Some(7))).unwrap()["saved"],
            true
        );
    }

    #[test]
    fn cooldown_paid_429_preserves_unresolved_cost_and_does_not_pause_free() {
        let (_temp, db) = setup();
        let response = simulate(
            &db,
            "paid",
            "unpriced",
            json!({"status":"http_429","ok":false}),
        )
        .unwrap();
        assert!(response["unresolved"].is_string());
        assert!(response.get("cooldown").is_none());
        assert!(simulate(&db, "paid", "again", answer(Some(5))).is_err());
        assert_eq!(
            simulate(&db, "free", "still open", unsent("missing_key")).unwrap()["status"],
            "missing_key"
        );
    }

    #[test]
    fn cooldown_does_not_turn_a_request_rejection_into_a_timer() {
        let (_temp, db) = setup();
        let r = simulate(
            &db,
            "free",
            "too big",
            json!({
                "status":"http_429","ok":false,"retryable":false
            }),
        )
        .unwrap();
        assert_eq!(r["retryable"], false);
        assert!(r.get("cooldown").is_none());
        let r = simulate(
            &db,
            "free",
            "smaller",
            json!({"ok":false,"status":"http_429"}),
        )
        .unwrap();
        assert_eq!(r["cooldown"]["source"], "backoff");
        assert_eq!(r["cooldown"]["scope"], "model");
    }

    #[test]
    fn send_free_does_not_accept_a_billable_response_or_switch_to_paid() {
        let (_temp, db) = setup();
        for (i, cost) in [None, Some(15), Some(0)].into_iter().enumerate() {
            let mut r = answer(cost);
            r["actual"] = json!(DEFAULT_FREE);
            let result = simulate(&db, "free", &format!("case {i}"), r).unwrap();
            assert_eq!(result["saved"], i == 2);
        }
        let r = simulate(
            &db,
            "free",
            "provider",
            json!({"ok":false,"status":"http_429"}),
        )
        .unwrap();
        assert_eq!(r["status"], "http_429");
        assert_eq!(r["saved"], false);
        assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 0);
        assert_eq!(
            db.account_status().unwrap()["accounts"]["shared"]["remaining_microusd"],
            200000
        );
    }
}
