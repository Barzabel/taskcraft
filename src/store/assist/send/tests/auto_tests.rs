//! Paid selection is advisory until an independent check.
use super::*;

fn automatic(purpose: &str, question: &str) -> Value {
    json!({"action":"prepare","route":"paid","purpose":purpose,"model":"auto",
        "question":question,"excerpt":"allow(n) = n > 0"})
}

fn preview(db: &Store, project: &str, q: &Value) -> Result<Value> {
    db.assist(project, 1, serde_json::from_value(q.clone()).unwrap())
}

fn send(db: &Store, q: &Value, reply: Value) -> Result<Value> {
    let p = preview(db, "p", q)?;
    db.send_with("p",1,serde_json::from_value(q.clone()).unwrap(),p["packet"].as_str().unwrap(),"http",|body|{
        assert_eq!(body["model"],p["model"]);
        assert_eq!(body["reasoning_effort"],"low");
        assert_eq!(body["max_tokens"],p["max_tokens"]);
        assert_eq!(body["text"],p["text"]);
        assert!(body.get("selection").is_none());
        assert!(!body.to_string().contains("PRIVATE_TEST"));
        let mut r=reply;
        r["actual"]=body["model"].clone();
        if p["purpose"]=="review" && r["ok"]==true {
            r["text"]=json!(r#"{"verdict":"counterexample","evidence":"zero fails","check":"assert allow(0)"}"#);
        }
        Ok(r)
    })
}

fn grade(result: &Value, passed: bool) -> Value {
    json!({"action":"verify","packet":result["packet"],
       "verification":{"method":"test","passed":passed,"evidence":"PRIVATE_TEST boundary(0) executed"}})
}

fn candidate<'a>(p: &'a Value, model: &str) -> &'a Value {
    p["selection"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["model"] == model)
        .unwrap()
}

#[test]
fn auto_choice_is_explicit_scoped_and_explained() {
    let (_t, db) = setup();
    let mut review = automatic("review", "boundary");
    let r = preview(&db, "p", &review).unwrap();
    assert_eq!(r["model"], PAID_NANO);
    assert_eq!(r["reasoning_effort"], "low");
    assert_eq!(r["max_tokens"], 1536);
    assert_eq!(r["max_microusd"], 50000);
    assert_eq!(r["selection"]["priority"], "balanced");
    assert_eq!(r["selection"]["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(candidate(&r, DEFAULT_PAID)["verified"], 0);
    assert_eq!(candidate(&r, PAID_NANO)["verified"], 0);
    let code = preview(&db, "p", &automatic("proposal", "boundary")).unwrap();
    assert_eq!(code["model"], DEFAULT_PAID);
    review["priority"] = json!("cost");
    let cheap = preview(&db, "p", &review).unwrap();
    assert_eq!(cheap["model"], DEFAULT_PAID);
    assert_eq!(cheap["text"], r["text"]);
    assert_ne!(cheap["packet"], r["packet"]);
    assert!(
        db.send_with(
            "p",
            1,
            serde_json::from_value(review.clone()).unwrap(),
            r["packet"].as_str().unwrap(),
            "http",
            |_| panic!("wrong selection charged")
        )
        .is_err()
    );
    review["priority"] = json!("speed");
    assert_eq!(preview(&db, "p", &review).unwrap()["model"], PAID_NANO);
    let mut plain = automatic("review", "boundary");
    plain.as_object_mut().unwrap().remove("model");
    let manual = preview(&db, "p", &plain).unwrap();
    assert_eq!(manual["model"], DEFAULT_PAID);
    assert!(manual.get("selection").is_none());
    for (field, val) in [
        ("route", json!("free")),
        ("route", json!("subscription")),
        ("public", json!(true)),
        ("reasoning_effort", json!("high")),
        ("max_tokens", json!(4096)),
        ("model", json!(DEFAULT_PAID)),
        ("priority", json!("random")),
        ("purpose", json!("patch")),
    ] {
        let mut bad = review.clone();
        bad[field] = val;
        assert!(preview(&db, "p", &bad).is_err(), "{field}");
    }
    assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 0);
}

#[test]
fn auto_verification_is_required_current_and_idempotent() {
    let (_t, db) = setup();
    let q = automatic("proposal", "boundary");
    let before = db.brief("p", 1, None).unwrap();
    let out = send(&db, &q, answer(Some(137))).unwrap();
    assert_eq!(out["status"], "verification_required");
    assert_eq!(out["saved"], true);
    assert_eq!(out["ok"], false);
    assert_eq!(out["usable"], false);
    assert_eq!(out["requested"], DEFAULT_PAID);
    let history = json!({"action":"history"});
    let pending = preview(&db, "p", &history).unwrap();
    assert_eq!(pending["items"][0]["usable"], false);
    assert_eq!(pending["items"][0]["measurement"]["cost_microusd"], 137);
    let next = automatic("proposal", "boundary again");
    let ready = preview(&db, "p", &next).unwrap();
    assert_eq!(candidate(&ready, DEFAULT_PAID)["verified"], 0);
    assert!(send(&db, &next, answer(Some(111))).is_err());
    assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 137);
    let mark = grade(&out, true);
    for proof in ["", "  ", "sk-or-bad", "zero fails", "assert allow(0)"] {
        let mut wrong = mark.clone();
        wrong["verification"]["evidence"] = json!(proof);
        assert!(preview(&db, "p", &wrong).is_err());
    }
    assert!(preview(&db, "p", &json!({"action":"verify","packet":out["packet"]})).is_err());
    let ok = preview(&db, "p", &mark).unwrap();
    assert_eq!(ok["usable"], true);
    assert_eq!(ok["replay"], false);
    assert_eq!(preview(&db, "p", &mark).unwrap()["replay"], true);
    assert!(preview(&db, "p", &grade(&out, false)).is_err());
    let after = preview(&db, "p", &next).unwrap();
    assert_eq!(candidate(&after, DEFAULT_PAID)["verified"], 1);
    assert_eq!(candidate(&after, DEFAULT_PAID)["passed"], 1);
    assert_eq!(candidate(&after, DEFAULT_PAID)["spent_microusd"], 137);
    assert_eq!(
        preview(&db, "p", &history).unwrap()["items"][0]["usable"],
        true
    );
    assert_eq!(db.brief("p", 1, None).unwrap()["stamp"], before["stamp"]);
    assert_eq!(
        db.account_status().unwrap()["accounts"]["shared"]["known_microusd"],
        137
    );
    assert!(!after.to_string().contains("PRIVATE_TEST"));
}

#[test]
fn auto_feedback_follows_the_purpose_across_projects_and_invalidates_changed_routing() {
    let (_t, db) = setup();
    db.project_create("other").unwrap();
    db.task_create(
        "other",
        "New subject",
        "",
        Some("pending"),
        None,
        None,
        None,
    )
    .unwrap();
    let q = automatic("review", "check it");
    let old = preview(&db, "other", &q).unwrap();
    let out = send(&db, &q, answer(Some(401))).unwrap();
    let mark = grade(&out, false);
    assert!(preview(&db, "other", &mark).is_err());
    assert_eq!(preview(&db, "p", &mark).unwrap()["usable"], false);
    let fresh = preview(&db, "other", &q).unwrap();
    assert_eq!(fresh["model"], DEFAULT_PAID);
    assert_ne!(fresh["packet"], old["packet"]);
    assert_eq!(candidate(&fresh, PAID_NANO)["verified"], 1);
    assert_eq!(candidate(&fresh, PAID_NANO)["passed"], 0);
    assert!(
        db.send_with(
            "other",
            1,
            serde_json::from_value(q.clone()).unwrap(),
            old["packet"].as_str().unwrap(),
            "http",
            |_| panic!("stale choice sent")
        )
        .is_err()
    );
    assert!(!fresh.to_string().contains("PRIVATE_TEST"));
    let mut cap = q.clone();
    cap["max_tokens"] = json!(3072);
    assert_eq!(
        candidate(&preview(&db, "p", &cap).unwrap(), PAID_NANO)["verified"],
        0
    );
    for role in ["proposal", "tests", "triage"] {
        let p = preview(&db, "p", &automatic(role, "check it")).unwrap();
        assert_eq!(candidate(&p, PAID_NANO)["verified"], 0);
    }
    assert_eq!(
        db.account_status().unwrap()["accounts"]["shared"]["known_microusd"],
        401
    );
}

#[test]
fn auto_exact_validation_cannot_promote_a_bad_answer_or_an_abstention() {
    let (_t, db) = setup();
    let out = send(&db, &automatic("triage", "extract"), answer(Some(32))).unwrap();
    let mut v = grade(&out, true);
    v["verification"]["method"] = json!("exact");
    assert!(preview(&db, "p", &v).is_err());
    v["verification"]["evidence"] = json!("zero fails");
    assert_eq!(preview(&db, "p", &v).unwrap()["usable"], true);
    let mut abstain = answer(Some(10));
    abstain["text"] =
        json!(r#"{"verdict":"unknown","evidence":"conflicting data","check":"inspect inputs"}"#);
    let other = send(&db, &automatic("tests", "inputs"), abstain).unwrap();
    assert!(preview(&db, "p", &grade(&other, true)).is_err());
    assert_eq!(
        preview(&db, "p", &grade(&other, false)).unwrap()["usable"],
        false
    );
}

#[test]
fn auto_never_scores_copied_or_stale_replies() {
    let (_t, db) = setup();
    let mut q = automatic("tests", "manual");
    let mut typed = q.clone();
    typed["action"] = json!("save");
    typed["packet"] = preview(&db, "p", &q).unwrap()["packet"].clone();
    typed["reply"] = json!({"verdict":"proposal","evidence":"guess","check":"looks fine"});
    assert!(preview(&db, "p", &typed).is_err());
    q["model"] = json!(DEFAULT_PAID);
    q["reasoning_effort"] = json!("low");
    typed["model"] = json!(DEFAULT_PAID);
    typed["reasoning_effort"] = json!("low");
    typed["packet"] = preview(&db, "p", &q).unwrap()["packet"].clone();
    preview(&db, "p", &typed).unwrap();
    assert!(preview(&db, "p", &grade(&typed, true)).is_err());
    let ask = automatic("tests", "real");
    let out = send(&db, &ask, answer(Some(131))).unwrap();
    db.task_update(
        "p",
        1,
        Some("new version"),
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(preview(&db, "p", &grade(&out, true)).is_err());
    let item = preview(&db, "p", &json!({"action":"history"})).unwrap();
    assert_eq!(item["items"][0]["current"], false);
    assert_eq!(item["items"][0]["usable"], false);
    let new_reply = send(&db, &ask, answer(Some(110))).unwrap();
    assert_ne!(out["packet"], new_reply["packet"]);
    assert_eq!(
        candidate(&preview(&db, "p", &ask).unwrap(), PAID_NANO)["verified"],
        0
    );
}

#[test]
fn auto_pins_the_paid_worker_in_flight_and_recovers_the_shared_index() {
    let (_t, db) = setup();
    db.project_create("other").unwrap();
    db.task_create(
        "other",
        "New subject",
        "",
        Some("pending"),
        None,
        None,
        None,
    )
    .unwrap();
    let ask = automatic("tests", "a second project");
    // At exactly the quality margin the winner still depends on price/time.
    // Use a costly rejection so the other model becomes the new winner.
    let hold = send(&db, &automatic("tests", "feedback"), answer(Some(1000))).unwrap();
    let p = preview(&db, "other", &ask).unwrap();
    let r = db
        .send_with(
            "other",
            1,
            serde_json::from_value(ask.clone()).unwrap(),
            p["packet"].as_str().unwrap(),
            "http",
            |body| {
                preview(&db, "p", &grade(&hold, false))?;
                assert_ne!(body["model"], preview(&db, "other", &ask)?["model"]);
                let mut r = answer(Some(85));
                r["actual"] = body["model"].clone();
                Ok(r)
            },
        )
        .unwrap();
    assert_eq!(r["saved"], true);
    assert_eq!(r["actual"], p["model"]);
    assert_eq!(r["packet"], p["packet"]);
    let path = db
        .local_root()
        .unwrap()
        .join("paid-routing/observations.json");
    let first = fs::read(&path).unwrap();
    let mark = grade(&r, true);
    preview(&db, "other", &mark).unwrap();
    let rows = fs::read_to_string(&path).unwrap();
    for secret in [
        "PRIVATE_TEST",
        "New subject",
        "feedback",
        "other",
        "zero fails",
    ] {
        assert!(!rows.contains(secret), "{secret}");
    }
    fs::write(&path, first).unwrap();
    assert_eq!(preview(&db, "other", &mark).unwrap()["replay"], true);
    assert_eq!(fs::read_to_string(&path).unwrap(), rows);
    fs::write(&path, "{").unwrap();
    assert!(preview(&db, "p", &ask).is_err());
    assert!(prepare(&db, "p", 1, &low_request(DEFAULT_PAID, 1536)).is_ok());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{");
}

#[test]
fn auto_keeps_manual_low_available_and_spends_nothing_on_invalid_requests() {
    let (_t, db) = setup();
    let mut req = automatic("proposal", "fixed worker");
    req["model"] = json!(PAID_NANO);
    let manual = send(&db, &req, answer(Some(210))).unwrap();
    assert_eq!(manual["ok"], true);
    assert_eq!(manual["usable"], false);
    let checked = preview(&db, "p", &grade(&manual, true)).unwrap();
    assert_eq!(checked["usable"], true);
    let mut ask = automatic("proposal", "another");
    let view = preview(&db, "p", &ask).unwrap();
    assert_eq!(candidate(&view, PAID_NANO)["verified"], 1);
    ask["verification"] = grade(&manual, true)["verification"].clone();
    assert!(preview(&db, "p", &ask).is_err());
    assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 210);
}

#[test]
fn auto_confirmation_cannot_be_downgraded_or_billed_again_as_manual() {
    let (_t, db) = setup();
    let auto = automatic("review", "boundary");
    let shown = preview(&db, "p", &auto).unwrap();
    let mut manual = auto.clone();
    manual["model"] = shown["model"].clone();
    let direct = preview(&db, "p", &manual).unwrap();
    assert_eq!(direct["text"], shown["text"]);
    assert_ne!(direct["packet"], shown["packet"]);
    let mut speed = auto.clone();
    speed["priority"] = json!("speed");
    for q in [&manual, &speed] {
        assert!(
            db.send_with(
                "p",
                1,
                serde_json::from_value(q.clone()).unwrap(),
                shown["packet"].as_str().unwrap(),
                "http",
                |_| panic!("changed confirmation")
            )
            .is_err()
        );
    }
    let out = send(&db, &auto, answer(Some(55))).unwrap();
    let pending = preview(&db, "p", &auto).unwrap();
    assert_eq!(pending["selection"]["pending_packet"], out["packet"]);
    preview(&db, "p", &grade(&out, true)).unwrap();
    assert!(
        preview(&db, "p", &auto).unwrap()["selection"]
            .get("pending_packet")
            .is_none()
    );
    for q in [&manual, &speed] {
        assert!(send(&db, q, answer(Some(99))).is_err());
    }
    assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 55);
}

#[test]
fn auto_metered_unusable_answers_affect_cost_without_counting_as_an_inspection() {
    let (_t, db) = setup();
    let mut ask = automatic("tests", "truncated");
    ask["model"] = json!(PAID_NANO);
    let mut truncated = answer(Some(203));
    truncated["ok"] = json!(false);
    truncated["status"] = json!("length");
    let r = send(&db, &ask, truncated).unwrap();
    assert_eq!(r["saved"], false);
    assert_eq!(r["score_recorded"], true);
    assert!(preview(&db, "p", &grade(&r, true)).is_err());
    let mut bad = answer(Some(118));
    bad["text"] = json!("bad JSON");
    ask["question"] = json!("wrong shape");
    let r = send(&db, &ask, bad).unwrap();
    assert_eq!(r["status"], "invalid_reply");
    assert_eq!(r["score_recorded"], true);
    let mut unsent = answer(Some(0));
    unsent["ok"] = json!(false);
    unsent["unsent"] = json!(true);
    unsent["status"] = json!("missing_key");
    ask["question"] = json!("unsent");
    let r = send(&db, &ask, unsent).unwrap();
    assert!(r.get("score_recorded").is_none());
    let view = preview(&db, "p", &automatic("tests", "more")).unwrap();
    let c = candidate(&view, PAID_NANO);
    assert_eq!(c["unusable"], 2);
    assert_eq!(c["verified"], 0);
    assert_eq!(c["passed"], 0);
    assert_eq!(c["spent_microusd"], 321);
    assert_eq!(view["model"], DEFAULT_PAID);
    assert_eq!(db.team_budget("p").unwrap()["known_microusd"], 321);
}

#[test]
fn auto_pending_review_stays_visible_when_history_is_full() {
    let (_t, db) = setup();
    let out = send(&db, &automatic("review", "boundary"), answer(Some(49))).unwrap();
    let path = db.local_dir("p").unwrap().join("opinions/1/opinions.json");
    let mut records: Vec<Value> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for n in 0..21 {
        let mut item = records[0].clone();
        item["packet"] = json!(format!("test-{n}"));
        item["measurement"] = Value::Null;
        records.push(item);
    }
    fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();
    let history = preview(&db, "p", &json!({"action":"history"})).unwrap();
    assert_eq!(history["items"].as_array().unwrap().len(), 20);
    assert_eq!(history["items"][0]["packet"], out["packet"]);
}
