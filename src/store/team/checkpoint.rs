//! Structured recovery data is a worker's statement, never a verification or command.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, clap::Args)]
#[group(skip)]
pub struct Details {
    /// Goal of the current work (each optional field is one line, 1..512 characters).
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    /// Completed work.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    done: Option<String>,
    /// Checks actually performed and their observed results.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<String>,
    /// Work still outstanding.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining: Option<String>,
    /// Suggested first step when resuming.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// Risks or assumptions to revisit.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    risks: Option<String>,
    /// Unverified evidence reference. Repeat for up to 8 references of 1..240 characters.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    evidence: Vec<String>,
}

impl Details {
    fn normalize(mut self, note: &str) -> Result<Option<Self>> {
        if self == Self::default() {
            // Preserve the original checkpoint contract, including long model drafts.
            return Ok(None);
        }
        if self.evidence.len() > 8 {
            return Err(conflict(
                "checkpoint supports at most 8 evidence references",
            ));
        }
        let mut total = note.chars().count();
        let mut validate = |text: &mut String, max: usize| {
            *text = text.trim().to_owned();
            let chars = text.chars().count();
            if chars == 0 || chars > max || text.chars().any(char::is_control) {
                return Err(conflict(&format!(
                    "checkpoint details must be single lines of 1..{max} characters"
                )));
            }
            total += chars;
            Ok(())
        };
        for field in [
            &mut self.goal,
            &mut self.done,
            &mut self.checks,
            &mut self.remaining,
            &mut self.next,
            &mut self.risks,
        ]
        .into_iter()
        .flatten()
        {
            validate(field, 512)?;
        }
        for reference in &mut self.evidence {
            validate(reference, 240)?;
        }
        if total > 3072 {
            return Err(conflict(
                "structured checkpoint exceeds 3072 characters including note",
            ));
        }
        Ok(Some(self))
    }

    fn summary(&self) -> String {
        let mut parts = Vec::new();
        for (label, field) in [
            ("Далее", &self.next),
            ("Сделано", &self.done),
            ("Проверки", &self.checks),
            ("Осталось", &self.remaining),
            ("Риски", &self.risks),
            ("Цель", &self.goal),
        ] {
            if let Some(text) = field {
                parts.push(format!("{label} {text:?}"));
            }
        }
        for item in &self.evidence {
            parts.push(format!("Источник {item:?}"));
        }
        parts.join(" · ")
    }
}

// Notes remain append-only, including releases, handoffs and runner reports.
// Store the one-based position to avoid duplicating text or parsing old notes.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Entry {
    note_number: usize,
    at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_checkpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<Checkout>,
    #[serde(flatten)]
    details: Details,
}

// A later note or handoff may replace Assignment.evidence. Keep the
// checkpoint's own content identity, without copying the artifact list.
#[derive(Debug, Serialize, Deserialize)]
struct Checkout {
    revision: String,
    clean_digest: Option<String>,
}

impl Checkout {
    fn digest(snapshot: &workspace::Snapshot) -> Option<String> {
        if snapshot.dirty {
            return None;
        }
        // Same fields as Snapshot::matches on a clean checkout. Capture and
        // build timestamps alone do not identify a different work product.
        let bytes =
            serde_json::to_vec(&(&snapshot.revision, &snapshot.artifacts, &snapshot.missing))
                .ok()?;
        Some(crate::sha256::hex(&bytes))
    }

    fn capture(snapshot: &workspace::Snapshot) -> Self {
        Self {
            revision: snapshot.revision.clone(),
            clean_digest: Self::digest(snapshot),
        }
    }
}

impl Entry {
    pub(super) fn origin(
        &self,
        attempt: &Assignment,
        current: Option<&workspace::Snapshot>,
    ) -> Value {
        let matches = self.checkout.as_ref().zip(current).map(|(saved, now)| {
            saved.revision == now.revision
                && saved.clean_digest.is_some()
                && saved.clean_digest == Checkout::digest(now)
        });
        json!({
            "attempt":attempt.number,"agent":attempt.agent,"note_number":self.note_number,"at":self.at,
            "revision":self.checkout.as_ref().map(|c| &c.revision),"same_clean_checkout":matches
        })
    }

    pub(super) fn structured(&self) -> bool {
        self.details != Details::default()
    }

    pub(super) fn summary(&self, attempt: &Assignment) -> String {
        format!(
            "№{} · {} · {:?} · заметка {} · {}",
            attempt.number,
            self.details.summary(),
            attempt.agent,
            self.note_number,
            self.at
        )
    }
}

impl Assignment {
    // Returns false for an acknowledged replay. The caller must not renew the lease,
    // record a new checkout, or reset progress on such a request.
    pub(super) fn checkpoint(
        &mut self,
        note: String,
        client_checkpoint_id: Option<String>,
        details: Details,
        capture: Result<Option<workspace::Snapshot>>,
        ts: &str,
    ) -> Result<bool> {
        required(&note)?;
        // #108: checkpoint notes (including the runner's unaccepted-report
        // fallback) share the comment-sized cap.
        check_text_bytes("checkpoint note", &note, MAX_COMMENT_BYTES)?;
        let details = details.normalize(&note)?;
        if let Some(key) = &client_checkpoint_id {
            stats::validate_event_id(key).map_err(|_| conflict("invalid client_checkpoint_id"))?;
            if let Some(old) = self
                .checkpoints
                .iter()
                .find(|e| e.client_checkpoint_id.as_ref() == Some(key))
            {
                let saved = old
                    .note_number
                    .checked_sub(1)
                    .and_then(|i| self.notes.get(i));
                if saved == Some(&note)
                    && old.structured().then_some(&old.details) == details.as_ref()
                {
                    return Ok(false);
                }
                return Err(conflict(
                    "conflicting checkpoint for this client_checkpoint_id",
                ));
            }
        }
        // A lost receipt is recoverable even if the checkout has since
        // disappeared. Only a new checkpoint requires a successful capture.
        let snapshot = capture?;
        let previous = self
            .checkpoints
            .last()
            .filter(|entry| entry.note_number == self.notes.len() && entry.structured())
            .map(|entry| &entry.details);
        let changed_checkout = snapshot.as_ref().is_some_and(|next| {
            self.evidence
                .as_ref()
                .is_none_or(|prev| !prev.same_content(next))
        });
        let changed_note = self
            .notes
            .last()
            .is_none_or(|prev| prev.trim() != note.trim());
        if changed_checkout || changed_note || previous != details.as_ref() {
            self.progress
                .checkpoint(self.notes.len() + 1, self.usage.len(), ts);
        }
        self.notes.push(note);
        if details.is_some() || client_checkpoint_id.is_some() {
            self.checkpoints.push(Entry {
                note_number: self.notes.len(),
                at: ts.into(),
                client_checkpoint_id,
                checkout: details
                    .as_ref()
                    .and(snapshot.as_ref())
                    .map(Checkout::capture),
                details: details.unwrap_or_default(),
            });
        }
        if snapshot.is_some() {
            self.evidence = snapshot;
        }
        Ok(true)
    }
}

pub(in crate::store) fn latest_checkpoint(data: &TasksFile, id: u64) -> Option<String> {
    latest_entry(data, id).map(|(attempt, entry)| entry.summary(attempt))
}

pub(super) fn latest_entry(data: &TasksFile, id: u64) -> Option<(&Assignment, &Entry)> {
    let attempts = data.cycle_attempts(id);
    for (index, attempt) in attempts.iter().rev().enumerate() {
        if index > 0 && attempt.outcome.as_deref() == Some("completed") {
            break;
        }
        if let Some(entry) = attempt
            .checkpoints
            .iter()
            .rev()
            .find(|entry| entry.structured())
        {
            return Some((attempt, entry));
        }
    }
    None
}
