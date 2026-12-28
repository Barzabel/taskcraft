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

fn transport(body: Value) -> Result<Value> {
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

fn checked(prompt: &Value, confirm: &str) -> Result<()> {
    if prompt["route"] == "subscription" {
        return Err(invalid("Подписка требует ручной работы в Qwen Code."));
    }
    if prompt["packet"] != confirm {
        return Err(focus::changed());
    }
    Ok(())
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

    fn send_with(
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
        checked(&prepare(self, project, id, &req)?, confirm)?;
        let dir = self.project_dir(project)?;
        let workdir = self.binding(project)?.map_or(dir, |b| b.root);
        let _permit = self
            .wait_station(project, Some(id), "advice", &workdir, || Ok(()))
            .map_err(|e| StoreError::Workflow(e.to_string()))?;
        let p = prepare(self, project, id, &req)?;
        checked(&p, confirm)?;
        let folder = self
            .local_dir(project)?
            .join("opinions")
            .join(id.to_string());
        {
            let _guard = station::guard(&folder).map_err(|_| unavailable())?;
            let rows = load(&folder)?;
            if rows.len() >= 512 || rows.iter().any(|op| op.packet == confirm) {
                return Err(invalid(
                    "Пакет уже получил ответ или журнал заполнен. Проверьте историю.",
                ));
            }
        }
        let paid = p["route"] == "paid";
        let charge = if paid {
            let h = self
                .reserve_account(project, id, None, confirm, ENDPOINT, Some(MAX_PAID))?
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
        let data = json!({"model":p["model"],"route":p["route"],"text":p["text"],"client":client});
        let receipt = submit(data)?;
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
            "elapsed_ms":started.elapsed().as_millis(),"advisory":true});
        if cost.is_none()
            && let Some(h) = charge
        {
            out["unresolved"] = json!(h.id)
        }
        if receipt["ok"] != true {
            return Ok(out);
        }
        let model = receipt["actual"].as_str().unwrap_or_default();
        let requested = p["model"].as_str().unwrap_or_default();
        let valid = if paid {
            cost.is_some() && model == DEFAULT_PAID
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
        match self.save_advice(project, id, req, Some(model)) {
            Ok(_) => {
                out["reply"] = json!(reply);
                out["ok"] = json!(true);
                out["saved"] = json!(true);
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
