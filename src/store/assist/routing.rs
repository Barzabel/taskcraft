//! Select a paid worker locally. Only compact, checked observations cross project boundaries.
use super::*;

const FILE: &str = "observations.json";
const MAX_ROWS: usize = 16384;
const WINDOW: usize = 32;
const PRIOR_WEIGHT: f64 = 4.0;
const QUALITY_GAP: u64 = 1000; // 10 percentage points, in basis points

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Measurement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    pub cost_microusd: u64,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Verification {
    method: String,
    passed: bool,
    evidence: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Passed,
    Rejected,
    Unusable,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Observation {
    key: String,
    purpose: String,
    model: String,
    max_tokens: u16,
    cost_microusd: u64,
    elapsed_ms: u64,
    outcome: Outcome,
}

fn broken() -> StoreError {
    StoreError::Workflow("Проверьте локальный журнал проверок платных моделей.".into())
}

fn read(dir: &Path) -> Result<Vec<Observation>> {
    let path = dir.join(FILE);
    match local_entry(&path)? {
        LocalEntry::Missing => Ok(Vec::new()),
        LocalEntry::File if fs::metadata(&path).map_err(|_| broken())?.len() <= 8 * 1024 * 1024 => {
            let rows: Vec<Observation> =
                serde_json::from_slice(&fs::read(path).map_err(|_| broken())?)
                    .map_err(|_| broken())?;
            let mut keys = std::collections::BTreeSet::new();
            if rows.len() > MAX_ROWS
                || rows.iter().any(|r| {
                    r.key.len() != 64
                        || !r.key.bytes().all(|b| b.is_ascii_hexdigit())
                        || !keys.insert(&r.key)
                        || !matches!(r.model.as_str(), DEFAULT_PAID | PAID_NANO)
                        || !matches!(
                            r.purpose.as_str(),
                            "review" | "proposal" | "tests" | "triage"
                        )
                        || !matches!(r.max_tokens, 1536 | 3072)
                        || r.cost_microusd > send::MAX_PAID
                        || r.elapsed_ms > 86_400_000
                })
            {
                return Err(broken());
            }
            Ok(rows)
        }
        _ => Err(broken()),
    }
}

// Numbers from docs/paid-results.md. Never count them as the user's own verifications.
// review combines the fixed-choice and open tasks. tests/triage have no measured
// quality prior, so both start at 50% and borrow only cost and time from the two roles.
struct Seed {
    passed: u64,
    attempts: u64,
    cost: u64,
    ms: u64,
}

fn seed(purpose: &str, model: &str) -> Seed {
    let (passed, attempts, cost, ms) = match (purpose, model) {
        ("proposal", DEFAULT_PAID) => (6, 9, 765, 52400),
        ("proposal", _) => (5, 9, 1105, 22824),
        ("review", DEFAULT_PAID) => (34, 36, 1641, 126440),
        ("review", _) => (36, 36, 2172, 47520),
        (_, DEFAULT_PAID) => (0, 0, 2406, 178840),
        _ => (0, 0, 3277, 70344),
    };
    Seed {
        passed,
        attempts,
        cost,
        ms,
    }
}

#[derive(Serialize)]
struct Candidate {
    model: &'static str,
    verified: u64,
    unusable: u64,
    passed: u64,
    spent_microusd: u64,
    prior_successes: u64,
    prior_attempts: u64,
    quality_bps: u64,
    estimated_microusd: u64,
    estimated_ms: u64,
    eligible: bool,
}

fn estimate(rows: &[Observation], purpose: &str, cap: u16, model: &'static str) -> Candidate {
    let base = seed(purpose, model);
    let mut verified = 0;
    let mut unusable = 0;
    let mut passed = 0;
    let mut spent = 0;
    let mut elapsed = 0;
    for r in rows
        .iter()
        .rev()
        .filter(|r| r.purpose == purpose && r.max_tokens == cap && r.model == model)
        .take(WINDOW)
    {
        match r.outcome {
            Outcome::Passed => {
                verified += 1;
                passed += 1;
            }
            Outcome::Rejected => verified += 1,
            Outcome::Unusable => unusable += 1,
        }
        spent += r.cost_microusd;
        elapsed += r.elapsed_ms;
    }
    let prior = if base.attempts == 0 {
        0.5
    } else {
        base.passed as f64 / base.attempts as f64
    };
    let n = if base.attempts == 0 {
        45
    } else {
        base.attempts
    };
    let smooth = |total: u64, initial: f64| {
        (total as f64 + PRIOR_WEIGHT * initial) / ((verified + unusable) as f64 + PRIOR_WEIGHT)
    };
    let avg =
        |total, initial: u64| smooth(total, initial as f64 / n as f64).round().max(1.0) as u64;
    Candidate {
        model,
        verified,
        unusable,
        passed,
        spent_microusd: spent,
        prior_successes: base.passed,
        prior_attempts: base.attempts,
        quality_bps: (10000.0 * smooth(passed, prior)).round() as u64,
        estimated_microusd: avg(spent, base.cost),
        estimated_ms: avg(elapsed, base.ms),
        eligible: true,
    }
}

pub(super) struct Choice {
    pub model: &'static str,
    pub view: Value,
}

pub(super) fn choose(store: &Store, req: &Request, purpose: &str) -> Result<Option<Choice>> {
    if req.model.as_deref() != Some("auto") {
        if req.priority.is_some() {
            return Err(invalid("Приоритет задаётся только для автовыбора."));
        }
        return Ok(None);
    }
    let priority = req.priority.as_deref().unwrap_or("balanced");
    let cap = req.max_tokens.unwrap_or(1536);
    if req.route.as_deref() != Some("paid")
        || req.public
        || req.oss
        || !matches!(purpose, "review" | "proposal" | "tests" | "triage")
        || !matches!(priority, "balanced" | "cost" | "speed")
        || req.reasoning_effort.as_deref().is_some_and(|s| s != "low")
        || !matches!(cap, 1536 | 3072)
    {
        return Err(invalid(
            "Автовыбор доступен для платных поручений в режиме low. Укажите balanced, cost или speed.",
        ));
    }
    let dir = store.local_root()?.join("paid-routing");
    let rows = match local_entry(&dir)? {
        LocalEntry::Missing => Vec::new(),
        LocalEntry::Directory => {
            let _guard = station::guard(&dir).map_err(|_| broken())?;
            read(&dir)?
        }
        _ => return Err(broken()),
    };
    let mut candidates = [DEFAULT_PAID, PAID_NANO].map(|m| estimate(&rows, purpose, cap, m));
    let best = candidates[0].quality_bps.max(candidates[1].quality_bps);
    for c in &mut candidates {
        c.eligible = c.quality_bps + QUALITY_GAP >= best;
    }
    // Within the quality band minimize cost, time, or their geometric mean per success.
    let score = |c: &Candidate| {
        let p = c.quality_bps.max(1) as f64;
        let cost = c.estimated_microusd as f64 / p;
        let time = c.estimated_ms as f64 / p;
        match priority {
            "speed" => time,
            "cost" => cost,
            _ => cost * time,
        }
    };
    let chosen = if !candidates[0].eligible
        || (candidates[1].eligible && score(&candidates[1]) < score(&candidates[0]))
    {
        1
    } else {
        0
    };
    Ok(Some(Choice {
        model: candidates[chosen].model,
        view: json!({"priority":priority,"candidates":candidates,"window":WINDOW,
          "quality_gap_bps":QUALITY_GAP,"prior_weight":PRIOR_WEIGHT,"verification_required":true}),
    }))
}

// Approval binds the selection policy. Billing always uses the canonical
// request ID so choosing the same worker manually cannot charge it twice.
pub(super) fn confirmation(request_id: &str, priority: &str) -> String {
    hex(&serde_json::to_vec(&("auto-v1", request_id, priority)).expect("serializable choice"))
}

pub(super) fn pending(op: &Opinion, stamp: &str) -> bool {
    op.stamp == stamp
        && op
            .measurement
            .as_ref()
            .is_some_and(|m| m.priority.is_some())
        && op.verification.is_none()
}

fn validate(op: &Opinion, check: &Verification) -> Result<()> {
    let note = check.evidence.trim();
    if !bounded(note, 1200)
        || sensitive(note, false)
        || (check.passed && op.reply.verdict == "unknown")
    {
        return Err(invalid(
            "Нужен собственный результат проверки без секретов. Ответ unknown нельзя подтвердить.",
        ));
    }
    match check.method.as_str() {
        "test" | "inspection"
            if note != op.reply.evidence.trim() && note != op.reply.check.trim() =>
        {
            Ok(())
        }
        // The reference is supplied locally, never by the selected worker or in its prompt.
        "exact"
            if op.purpose == "triage"
                && check.passed
                    == (op.reply.verdict == "proposal" && op.reply.evidence.trim() == note) =>
        {
            Ok(())
        }
        _ => Err(invalid(
            "Проверьте результат независимо. Для exact укажите эталон разбора и верный итог сравнения.",
        )),
    }
}

pub(super) fn verify(store: &Store, project: &str, id: u64, req: Request) -> Result<Value> {
    if req.route.is_some()
        || req.model.is_some()
        || req.question.is_some()
        || req.excerpt.is_some()
        || req.purpose.is_some()
        || req.priority.is_some()
        || req.public
        || req.reply.is_some()
        || req.reasoning_effort.is_some()
        || req.max_tokens.is_some()
        || req.oss
    {
        return Err(invalid(
            "Для проверки укажите только packet и verification.",
        ));
    }
    let packet = req
        .packet
        .ok_or_else(|| invalid("Укажите пакет проверенного ответа."))?;
    let proof = req
        .verification
        .ok_or_else(|| invalid("Укажите способ и результат независимой проверки."))?;
    let snapshot = store.brief(project, id, None)?;
    let folder = store
        .local_dir(project)?
        .join("opinions")
        .join(id.to_string());
    if local_entry(&folder)? != LocalEntry::Directory {
        return Err(invalid("Проверяемый ответ не найден."));
    }
    let _guard = station::guard(&folder).map_err(|_| unavailable())?;
    let mut replies = load(&folder)?;
    let op = replies
        .iter_mut()
        .find(|r| r.packet == packet)
        .ok_or_else(|| invalid("Проверяемый ответ не найден."))?;
    if snapshot["stamp"] != op.stamp {
        return Err(focus::changed());
    }
    let Some(m) = &op.measurement else {
        return Err(invalid(
            "Проверить можно только оплаченный ответ low с квитанцией.",
        ));
    };
    if op.route != "paid"
        || op.actual.as_deref() != Some(&op.model)
        || !matches!(op.model.as_str(), DEFAULT_PAID | PAID_NANO)
        || op.reasoning_effort.as_deref() != Some("low")
        || !matches!(op.max_tokens, Some(1536 | 3072))
        || m.cost_microusd > send::MAX_PAID
        || m.elapsed_ms > 86_400_000
    {
        return Err(unavailable());
    }
    validate(op, &proof)?;
    if op.verification.as_ref().is_some_and(|old| old != &proof) {
        return Err(StoreError::WorkspaceConflict(
            "Проверка уже записана с другим результатом.".into(),
        ));
    }
    let replay = op.verification.is_some();
    let key = event_key(store, project, id, &packet);
    let metric = Observation {
        key,
        purpose: op.purpose.clone(),
        model: op.model.clone(),
        max_tokens: op.max_tokens.unwrap(),
        cost_microusd: m.cost_microusd,
        elapsed_ms: m.elapsed_ms,
        outcome: if proof.passed {
            Outcome::Passed
        } else {
            Outcome::Rejected
        },
    };

    // Always lock the task before the shared, text-free index. Local evidence is
    // authoritative. A retry of the same check repairs an interrupted index write.
    let stamp = op.stamp.clone();
    let passed = proof.passed;
    if !replay {
        op.verification = Some(proof);
        op.verified_at = Some(now());
    }
    record(store, metric, || {
        store.brief(project, id, Some(&stamp))?;
        if replay {
            Ok(())
        } else {
            save_opinions(&folder, &replies)
        }
    })?;
    Ok(
        json!({"packet":packet,"replay":replay,"advisory":true,"usable":passed,
        "status":if passed{"passed"}else{"failed"}}),
    )
}

fn event_key(store: &Store, project: &str, id: u64, packet: &str) -> String {
    hex(
        &serde_json::to_vec(&(store.station_scope(), project, id, packet))
            .expect("serializable scope"),
    )
}

// Charge only identifiable, metered model failures against its track record.
// A client error, unknown price, local write failure or stale task is not a grade.
pub(super) fn note_unusable(store: &Store, project: &str, id: u64, out: &mut Value) {
    if out["route"] != "paid"
        || out["reasoning_effort"] != "low"
        || out["requested"] != out["actual"]
        || !matches!(
            out["status"].as_str(),
            Some("length" | "invalid_reply" | "invalid_response")
        )
    {
        return;
    }
    let Some(cost) = out["cost_microusd"]
        .as_u64()
        .filter(|v| *v > 0 && *v <= send::MAX_PAID)
    else {
        return;
    };
    let row = Observation {
        key: event_key(
            store,
            project,
            id,
            out["packet"].as_str().expect("confirmed packet"),
        ),
        purpose: out["purpose"].as_str().expect("validated purpose").into(),
        model: out["requested"].as_str().expect("validated model").into(),
        max_tokens: out["max_tokens"].as_u64().expect("bounded cap") as u16,
        cost_microusd: cost,
        elapsed_ms: out["elapsed_ms"]
            .as_u64()
            .unwrap_or_default()
            .min(86_400_000),
        outcome: Outcome::Unusable,
    };
    // Never hide a receipt behind a scoring failure or trigger another paid call.
    out["score_recorded"] = json!(record(store, row, || Ok(())).is_ok());
}

fn record(store: &Store, metric: Observation, save: impl FnOnce() -> Result<()>) -> Result<()> {
    let dir = store.local_root()?.join("paid-routing");
    let _scores = station::guard(&dir).map_err(|_| broken())?;
    let mut rows = read(&dir)?;
    let indexed = rows.iter().find(|r| r.key == metric.key);
    if indexed.is_some_and(|r| r != &metric) {
        return Err(broken());
    }
    if indexed.is_none() && rows.len() >= MAX_ROWS {
        return Err(broken());
    }
    save()?;
    if indexed.is_none() {
        rows.push(metric);
        write_json_atomic(&dir, FILE, &rows).map_err(|_| {
            StoreError::Workflow(
                "Проверка записана. Повторите её с теми же данными, чтобы обновить статистику."
                    .into(),
            )
        })?;
    }
    Ok(())
}

pub(super) fn usable(op: &Opinion) -> bool {
    op.verification.as_ref().is_some_and(|v| v.passed)
}
