use super::*;

fn save(checks: &str, next: &str) -> WorkAction {
    serde_json::from_value(json!({
        "operation":"checkpoint", "id":1, "attempt":1, "note":"Тариф",
        "goal":"Цена", "done":"Выбрана формула", "checks":checks,
        "remaining":"НДС", "next":next, "risks":"Округление", "evidence":["#7", "docs/tax.md"]
    }))
    .unwrap()
}

#[test]
fn recovery_keeps_old_notes_and_fences_an_expired_writer() {
    let (root, store) = setup();
    let act = |action| store.agent_work("p", "a", "s", action);
    act(take()).unwrap();
    act(serde_json::from_value(json!({
        "operation":"checkpoint", "id":1, "attempt":1, "note":"Старый формат"
    }))
    .unwrap())
    .unwrap();
    let path = root.path().join("p/tasks.json");
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("\"checkpoints\"")
    );

    act(save("первый тест", "Устаревший шаг")).unwrap();
    let receipt = act(save("2 теста", " Сверить ставку ")).unwrap().unwrap();
    assert!(json!(receipt).get("checkpoints").is_none());
    let status = store.team_status("p", Some(1)).unwrap();
    let first = &status["attempts"][0];
    assert_eq!(first["notes"], json!(["Старый формат", "Тариф", "Тариф"]));
    let latest = &first["checkpoints"][1];
    assert_eq!(latest["note_number"], 3);
    assert_eq!(latest["next"], "Сверить ставку");
    assert_eq!(latest["evidence"], json!(["#7", "docs/tax.md"]));
    assert!(latest["at"].is_string());
    assert!(!status.to_string().contains("session"));
    assert!(
        store.team_status("p", None).unwrap()["queue"][0]
            .get("checkpoints")
            .is_none()
    );

    expire_first(&store, &root);
    assert!(act(save("late", "late")).is_err());
    let second = act(serde_json::from_value(json!({
        "operation":"take", "id":1, "context_chars":500
    }))
    .unwrap())
    .unwrap()
    .unwrap();
    assert_eq!(second.attempt, 2);
    let small = second.context.unwrap();
    assert!(
        small.chars <= 500 && small.text.contains("Сверить ставку"),
        "{}",
        small.text
    );
    assert!(small.text.contains("Прервана попытка №1"));
    let full = store.task_context("p", 1, None).unwrap().text;
    for text in ["Старый формат", "Сверить ставку", "2 теста", "docs/tax.md"]
    {
        assert!(full.contains(text), "{full}");
    }
    assert!(!full.contains("Устаревший шаг"));
    let before = fs::read(&path).unwrap();
    assert!(act(save("late", "late")).is_err());
    assert_eq!(before, fs::read(&path).unwrap());
}

#[test]
fn changed_details_count_as_progress_but_replays_do_not_reset_calls() {
    let (_root, store) = setup();
    let act = |action| store.agent_work("p", "a", "s", action).unwrap();
    let signal = || store.team_status("p", Some(1)).unwrap()["progress_alert"]["kind"].clone();
    act(take());
    act(save("1", "Шаг"));
    for n in 0..6 {
        act(serde_json::from_value(json!({
            "operation":"usage","id":1,"attempt":1,"event_id":format!("u-{n}")
        }))
        .unwrap());
    }
    act(save("1", " Шаг "));
    assert_eq!(signal(), "calls_without_checkpoint");
    act(save("1", "Шаг"));
    assert_eq!(signal(), "repeated_checkpoint");
    for n in 2..=5 {
        act(save(&n.to_string(), "Шаг"));
        assert!(signal().is_null());
    }
}

#[test]
fn retry_id_is_scoped_to_the_live_attempt_and_is_not_progress() {
    let (root, store) = setup();
    let path = root.path().join("p/tasks.json");
    let act = |action| store.agent_work("p", "a", "s", action);
    let keyed = |key: &str, attempt: u64, note: &str, next: &str| {
        serde_json::from_value(json!({
            "operation":"checkpoint", "id":1, "attempt":attempt, "note":note,
            "client_checkpoint_id":key, "next":next
        }))
        .unwrap()
    };
    let first = || keyed("op1", 1, "note", "step");
    act(take()).unwrap();
    act(first()).unwrap();
    let before = fs::read(&path).unwrap();
    act(first()).unwrap();
    act(first()).unwrap();
    assert!(act(keyed("op1", 1, "other", "step")).is_err());
    assert!(act(keyed("op1", 1, "note", "other")).is_err());
    assert!(act(keyed("bad id", 1, "note", "step")).is_err());
    assert_eq!(before, fs::read(&path).unwrap());
    let history = || store.team_status("p", Some(1)).unwrap();
    assert_eq!(history()["attempts"][0]["note_count"], 1);
    assert!(history()["progress_alert"].is_null());
    for key in ["op2", "op3"] {
        act(keyed(key, 1, "note", "step")).unwrap();
    }
    assert_eq!(history()["progress_alert"]["kind"], "repeated_checkpoint");
    act(keyed("op4", 1, "note", "new step")).unwrap();
    act(first()).unwrap();
    assert!(history()["progress_alert"].is_null());
    assert_eq!(history()["attempts"][0]["note_count"], 4);
    expire_first(&store, &root);
    assert!(act(first()).is_err());
    act(take()).unwrap();
    assert!(act(first()).is_err());
    act(keyed("op1", 2, "note", "step")).unwrap();
    assert_eq!(history()["attempts"][0]["note_count"], 1);
}

#[test]
fn invalid_details_are_rejected_before_any_write() {
    let (root, store) = setup();
    let act = |action| store.agent_work("p", "a", "s", action);
    act(take()).unwrap();
    let path = root.path().join("p/tasks.json");
    let before = fs::read(&path).unwrap();
    for details in [
        json!({"next":" "}),
        json!({"done":"a\n### b"}),
        json!({"risks":"я".repeat(513)}),
        json!({"evidence":vec!["x";9]}),
        json!({"evidence":["x".repeat(241)]}),
        json!({"note":"x".repeat(3072), "next":"x"}),
    ] {
        let mut value = json!({"operation":"checkpoint","id":1,"attempt":1,"note":"note"});
        value
            .as_object_mut()
            .unwrap()
            .extend(details.as_object().unwrap().clone());
        assert!(act(serde_json::from_value(value).unwrap()).is_err());
        assert_eq!(before, fs::read(&path).unwrap());
    }
    assert!(
        serde_json::from_value::<WorkAction>(json!({
            "operation":"checkpoint","id":1,"attempt":1,"note":"a","unknown":"b"
        }))
        .is_err()
    );
    act(save(&"я".repeat(512), "valid")).unwrap();
}
