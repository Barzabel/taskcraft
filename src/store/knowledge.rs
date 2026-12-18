//! Project-local retrieval. No index to rebuild after a CLI write, git checkout or manual edit.
//! A task snapshot supplies the graph. External evidence is read only for selected cards.
use super::*;
use schemars::JsonSchema;
use std::collections::{BTreeMap, BTreeSet};

mod conflicts;
mod links;
pub(super) use links::SourceBook;
pub use links::{SourceEdit, SourceInput};

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct SearchOptions {
    /// Exact status, excluding deleted.
    #[arg(long)]
    pub status: Option<String>,
    /// general, analysis, design, development, testing, coordination or acceptance.
    #[arg(long)]
    pub work_type: Option<String>,
    /// Include current and previous analysis stages plus likely research on older general cards.
    /// Each hit explains the signal. This filter never changes work_type.
    #[arg(long)]
    #[serde(default)]
    pub research: bool,
    /// Exact assigned owner (not claimant).
    #[arg(long)]
    pub owner: Option<String>,
    /// low, medium, high or critical.
    #[arg(long)]
    pub priority: Option<String>,
    /// Restrict evidence to subject, description, result, comment, attachment, decision,
    /// question, submission, workflow, journal, progress, handoff, reference, jira or document (linked Markdown).
    #[arg(long)]
    pub source: Option<String>,
    /// Page size, 1..50 (default 10).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Skip this many ranked tasks.
    #[arg(long)]
    pub offset: Option<usize>,
}

#[derive(Serialize, Debug)]
pub struct SearchPage {
    pub project: String,
    pub total: usize,
    pub next_offset: Option<usize>,
    pub by_status: BTreeMap<String, usize>,
    pub by_work_type: BTreeMap<String, usize>,
    pub hits: Vec<Hit>,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct Hit {
    pub id: u64,
    pub subject: String,
    pub status: Status,
    pub work_type: WorkType,
    pub priority: Priority,
    pub owner: Option<String>,
    pub human_accepted: bool,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub research_reason: Option<&'static str>,
    pub matches: Vec<Evidence>,
}

#[derive(Serialize, Debug)]
pub struct Evidence {
    pub source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<u64>,
    pub reference: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextPick {
    /// Include this task and prioritize its own search terms and section.
    pub id: u64,
    #[serde(default)]
    pub focus: String,
    /// A task_search source such as comment, attachment or document.
    pub source: Option<String>,
    /// Exact comment within the selected task. Omit focus when set.
    pub comment_id: Option<u64>,
}

fn exact_comment(source: &mut Option<String>, focus: &str, id: Option<u64>) -> Result<()> {
    if let Some(n) = id {
        if n == 0 || !focus.trim().is_empty() || source.as_deref().is_some_and(|s| s != "comment") {
            return Err(invalid(
                "comment_id требует положительный номер, раздел comment и пустой запрос",
            ));
        }
        *source = Some("comment".into());
    }
    Ok(())
}

impl std::str::FromStr for ContextPick {
    type Err = String;
    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if let Some((id, number)) = value
            .split_once("/comment:")
            .filter(|(id, _)| !id.contains('='))
        {
            return Ok(Self {
                id: id.parse().map_err(|_| "invalid task id")?,
                source: Some("comment".into()),
                comment_id: Some(number.parse().map_err(|_| "invalid comment id")?),
                focus: String::new(),
            });
        }
        let (key, focus) = value
            .split_once('=')
            .ok_or("expected ID[/SOURCE]=QUERY or ID/comment:N")?;
        let (id, source) = key
            .split_once('/')
            .map_or((key, None), |(n, s)| (n, Some(s.to_owned())));
        Ok(Self {
            id: id.parse().map_err(|_| "invalid task id")?,
            source,
            comment_id: None,
            focus: focus.into(),
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextRequest {
    pub project: String,
    pub id: u64,
    /// Character budget for text, 500..24000, default 6000.
    pub max_chars: Option<usize>,
    /// Global search words or quoted phrase for tasks without a pick.
    pub focus: Option<String>,
    /// Additional task ids from this project, up to five tasks in total.
    #[serde(default)]
    pub include: Vec<u64>,
    /// Per-task searches. May include the primary id. Additional ids follow include.
    #[serde(default)]
    pub picks: Vec<ContextPick>,
}

#[derive(Default)]
pub(super) struct Focus {
    words: Vec<String>,
    source: Option<String>,
    comment_id: Option<u64>,
}

impl Focus {
    fn is_default(&self) -> bool {
        self.source.is_none() && self.words.is_empty() && self.comment_id.is_none()
    }
}

#[derive(Serialize, Debug)]
pub struct Context {
    pub project: String,
    pub id: u64,
    pub ids: Vec<u64>,
    /// Directly attached references on the primary task. No recursive expansion.
    pub sources: links::SourceList,
    pub text: String,
    pub chars: usize,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidQuery(message.into())
}

fn fold(value: &str) -> String {
    value.to_lowercase().replace('ё', "е")
}

fn terms(query: &str) -> Result<(Option<u64>, Vec<String>)> {
    if query.chars().count() > 256 {
        return Err(invalid("query: максимум 256 символов"));
    }
    let mut id = None;
    let mut words = Vec::new();
    let mut quoted = false;
    let normalized = query.replace(['«', '»'], "\"");
    for part in normalized.split('"') {
        if quoted {
            if !part.trim().is_empty() {
                words.push(fold(part.trim()));
            }
        } else {
            for word in part.split_whitespace() {
                if let Some(n) = word.strip_prefix('#').and_then(|n| n.parse::<u64>().ok()) {
                    if id.replace(n).is_some_and(|prev| prev != n) {
                        return Err(invalid("Укажите один номер задачи"));
                    }
                } else {
                    words.push(fold(word));
                }
            }
        }
        quoted = !quoted;
    }
    if !quoted {
        return Err(invalid("Закройте кавычки в поисковой фразе"));
    }
    words.sort();
    words.dedup();
    if words.len() > 12 {
        return Err(invalid("Укажите не более 12 поисковых слов или фраз"));
    }
    Ok((id, words))
}

// References are whole #numbers. In particular #17 must never pull in #170's journal.
fn references(value: &str) -> BTreeSet<u64> {
    value
        .split('#')
        .skip(1)
        .filter_map(|s| {
            let n = s.bytes().take_while(u8::is_ascii_digit).count();
            s[..n].parse().ok()
        })
        .collect()
}

fn task_references(task: &Task) -> BTreeSet<u64> {
    [&task.subject, &task.description, &task.result]
        .into_iter()
        .flat_map(|s| references(s))
        .collect()
}

pub(super) fn shorten(s: &str, max: usize) -> String {
    if s.chars().nth(max).is_none() {
        s.into()
    } else {
        s.chars().take(max - 1).chain(['…']).collect()
    }
}

// Use character positions instead of slicing original UTF-8 by offsets into lowercase text.
fn excerpt(s: &str, lower: &str, at: usize, size: usize) -> String {
    if s.chars().nth(size).is_none() {
        return s.trim().to_owned();
    }
    let before = lower[..at].chars().count();
    let from = before.saturating_sub(size / 4);
    let slice: String = s.chars().skip(from).take(size + 1).collect();
    let prefix = if from == 0 { "" } else { "…" };
    format!("{prefix}{}", shorten(slice.trim(), size))
}

fn source_name(source: &str) -> &'static str {
    match source {
        "subject" => "Задача",
        "description" => "Описание",
        "result" => "Результат",
        "comment" => "Комментарий",
        "attachment" => "Вложение",
        "question" => "Ждёт ответа",
        "decision" => "Решение",
        "submission" => "Материалы",
        "workflow" => "Проверка",
        "journal" => "Журнал",
        "handoff" => "Передача",
        "progress" => "Ход работы",
        "document" => "Документ проекта",
        "reference" => "Закреплённый источник",
        "jira" => "Jira",
        _ => "",
    }
}

impl SearchPage {
    pub fn render(&self) -> String {
        let mut lines = vec![format!("{} · найдено задач: {}", self.project, self.total)];
        for hit in &self.hits {
            lines.push(format!(
                "#{} [{} · {}] {}",
                hit.id, hit.status, hit.work_type, hit.subject
            ));
            if let Some(reason) = hit.research_reason {
                lines.push(format!("  {reason}"));
            }
            for m in hit.matches.iter().filter(|m| m.source != "subject") {
                let origin = format!("{} {}", source_name(m.source), m.reference);
                lines.push(format!("  {} — {}", origin.trim_end(), m.text));
            }
        }
        if let Some(offset) = self.next_offset {
            lines.push(format!("Дальше: --offset {offset}"));
        }
        lines.extend(self.warnings.iter().map(|w| format!("! {w}")));
        lines.join("\n")
    }
}

type Journal = BTreeMap<u64, Vec<std::sync::Arc<JournalEntry>>>;

// The research view is a discovery aid. Never infer a permission or rewrite a
// card's actual work type from its title or its owner's name.
fn research_reason(t: &Task, work: &project_work::ProjectWork) -> Option<&'static str> {
    if t.work_type == WorkType::Analysis {
        return Some("Тип работы — аналитика");
    }
    if work.had_analysis(t.id) {
        return Some("В истории есть этап аналитики");
    }
    if t.work_type != WorkType::General {
        return None;
    }
    let subject = fold(&t.subject);
    let result = fold(&t.result.chars().take(240).collect::<String>());
    for (text, reason) in [
        (subject, "Похоже на исследование по заголовку"),
        (result, "Похоже на исследование по результату"),
    ] {
        if text.split(|c: char| !c.is_alphanumeric()).any(|word| {
            matches!(
                word,
                "анализ"
                    | "аналитика"
                    | "исследовать"
                    | "спека"
                    | "обзор"
                    | "research"
                    | "analysis"
                    | "investigation"
                    | "specification"
            ) || word.starts_with("исследован")
                || word.starts_with("спецификаци")
        }) || text.contains("архитектурное предложение")
            || text.contains("подготовлен проект docs/")
        {
            return Some(reason);
        }
    }
    None
}

#[derive(Default)]
struct Sources {
    journal: Journal,
    documents: BTreeMap<String, Option<String>>,
}

/// Only explicit docs/<name>.md tokens, no URL fetch, parent components, drive
/// names or absolute paths. The trusted root comes from the launching user.
fn document_names(t: &Task) -> BTreeSet<&str> {
    [&t.subject, &t.description, &t.result]
        .into_iter()
        .flat_map(|text| {
            text.split(|c: char| c.is_whitespace() || "\x60'\"()[]<>,;«»".contains(c))
                .filter_map(|s| s.strip_prefix("docs/"))
                .map(|s| s.trim_end_matches(['.', ':']))
                .filter(|s| {
                    s.ends_with(".md")
                        && s.len() <= 256
                        && s.split('/').all(|part| {
                            !part.is_empty()
                                && !part.starts_with('.')
                                && part
                                    .chars()
                                    .all(|c| c.is_alphanumeric() || "._-".contains(c))
                        })
                })
        })
        .collect()
}

fn read_document(root: &Path, name: &str) -> Option<String> {
    let path = root.join(name).canonicalize().ok()?;
    if !path.starts_with(root) || path.extension()?.to_str()? != "md" {
        return None;
    }
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return None;
    }
    fs::read_to_string(path).ok()
}

impl Store {
    pub fn bind_docs(&mut self, binding: &str, cwd: &Path) -> Result<()> {
        let (project, path) = binding
            .split_once('=')
            .filter(|(_, path)| !path.is_empty())
            .ok_or_else(|| invalid("--project-docs expects PROJECT=DIRECTORY"))?;
        validate_project_name(project)?;
        let root = cwd.join(path).canonicalize()?;
        if !root.is_dir() {
            return Err(invalid("--project-docs expects a directory"));
        }
        self.docs = Some((project.into(), root));
        Ok(())
    }

    fn docs_root(&self, project: &str) -> Option<&Path> {
        self.docs
            .as_ref()
            .filter(|(p, _)| p == project)
            .map(|(_, root)| root.as_path())
    }

    pub fn docs_binding(&self, project: &str) -> Option<String> {
        self.docs_root(project)
            .map(|path| format!("{project}={}", path.display()))
    }

    fn task_journal(&self, project: &str, warnings: &mut Vec<String>) -> Journal {
        let mut journal = Journal::new();
        match self.journal_read(project, None) {
            Ok(entries) => {
                for entry in entries {
                    let entry = std::sync::Arc::new(entry);
                    for id in references(&entry.text) {
                        journal.entry(id).or_default().push(entry.clone());
                    }
                }
            }
            Err(_) => warnings.push("Не удалось прочитать журнал проекта".into()),
        }
        journal
    }

    fn evidence(
        &self,
        data: &TasksFile,
        t: &Task,
        sources: &mut Sources,
        source: Option<&str>,
        compact: bool,
        warnings: &mut Vec<String>,
    ) -> Vec<Evidence> {
        let mut fields = Vec::new();
        let wanted = |kind: &str| source.is_none_or(|s| s == kind);
        let mut add = |source, reference, text: String| {
            if wanted(source) && !text.trim().is_empty() {
                fields.push(Evidence {
                    source,
                    comment_id: None,
                    reference,
                    text,
                });
            }
        };
        add("subject", String::new(), t.subject.clone());
        add("description", String::new(), t.description.clone());
        add("result", String::new(), t.result.clone());
        if wanted("jira")
            && let Some(jira) = data.work.jira.get(&t.id)
        {
            let text = [jira.key.as_str(), &jira.summary, &jira.status]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            add("jira", jira.url(), text);
        }
        if wanted("document")
            && let Some(root) = self.docs_root(&data.project)
        {
            for name in document_names(t) {
                let doc = sources.documents.entry(name.into()).or_insert_with(|| {
                    let doc = read_document(root, name);
                    if doc.is_none() {
                        warnings.push(format!(
                            "Не удалось прочитать docs/{name} (Markdown до 2 МБ)"
                        ));
                    }
                    doc
                });
                if let Some(text) = doc {
                    add("document", format!("docs/{name}"), text.clone());
                }
            }
        }
        data.work.evidence(t.id, &mut add);
        team::evidence(data, t.id, compact, &mut add);
        if let Some(flow) = &t.workflow {
            if compact && let Some(candidate) = &flow.candidate {
                add(
                    "workflow",
                    candidate.developer.clone(),
                    format!(
                        "Ревизия {}\nОжидается {}",
                        candidate.revision, flow.expected
                    ),
                );
            } else {
                add("workflow", "Ожидается".into(), flow.expected.clone());
                if let Some(candidate) = &flow.candidate {
                    add(
                        "workflow",
                        candidate.developer.clone(),
                        format!("Ревизия {}", candidate.revision),
                    );
                }
            }
            for a in flow.attempts.iter().rev() {
                // A submission from agent_work mirrors all the ordinary notes.
                // Preserve direct workflow lookups without repeating them in a brief.
                if a.from_team && compact {
                    continue;
                }
                let name = format!("№{} · {}", a.id, a.agent);
                if let Some(r) = &a.report {
                    add(
                        "workflow",
                        name.clone(),
                        format!(
                            "{} · {} · exit {} · {:?}\n{}",
                            r.revision,
                            r.check,
                            r.exit_code,
                            a.outcome.unwrap_or(workflow::Outcome::Failed),
                            r.observed
                        ),
                    );
                }
                for note in a.checkpoints.iter().rev() {
                    add("workflow", name.clone(), note.clone());
                }
            }
        }
        let mut comments = Vec::new();
        if wanted("comment") {
            match Self::load_comments(&self.root.join(&data.project), t.id) {
                Ok(file) => {
                    for c in file.comments.into_iter().rev() {
                        let mut reference =
                            format!("№{} · {} ({}) · {}", c.id, c.author, c.role, c.created_at);
                        if let Some(n) = c.meta.reply_to {
                            reference.push_str(&format!(" · ответ на №{n}"));
                        }
                        if let Some(name) = c.meta.recipient {
                            reference.push_str(&format!(" → {name}"));
                        }
                        comments.push(Evidence {
                            source: "comment",
                            comment_id: Some(c.id),
                            reference,
                            text: c.text,
                        });
                    }
                }
                Err(_) => warnings.push(format!("#{}: не удалось прочитать комментарии", t.id)),
            }
        }
        if wanted("attachment") {
            for a in t.attachments.iter().rev() {
                let view = self.attachment_view(t, a, true);
                if a.text_extract.is_some() && view.text_extract.is_none() {
                    warnings.push(format!("#{}: нет текста {}", t.id, a.file));
                }
                let body = format!("{}\n{}", a.caption, view.text_extract.unwrap_or_default());
                add(
                    "attachment",
                    a.file.clone(),
                    if body.trim().is_empty() {
                        a.file.clone()
                    } else {
                        body
                    },
                );
            }
        }
        if let Some(entries) = sources.journal.get(&t.id) {
            for e in entries.iter().rev() {
                add(
                    "journal",
                    format!("{} {}", e.ts, e.author.as_deref().unwrap_or("")),
                    e.text.clone(),
                );
            }
        }
        let at = fields
            .iter()
            .position(|f| matches!(f.source, "attachment" | "journal"))
            .unwrap_or(fields.len());
        fields.splice(at..at, comments);
        fields
    }

    pub fn task_search(
        &self,
        project: &str,
        query: &str,
        options: &SearchOptions,
    ) -> Result<SearchPage> {
        let all = query.trim() == "*";
        let (id, mut words) = terms(if all { "" } else { query })?;
        let limit = options.limit.unwrap_or(10);
        let offset = options.offset.unwrap_or_default();
        if !(1..=50).contains(&limit) {
            return Err(invalid("limit: 1..50"));
        }
        let status = options.status.as_deref().map(Status::parse).transpose()?;
        let work = options
            .work_type
            .as_deref()
            .map(WorkType::parse)
            .transpose()?;
        let priority = options
            .priority
            .as_deref()
            .map(Priority::parse)
            .transpose()?;
        let source = options.source.as_deref();
        // Keep the original URL alongside the folded free-text query. Two
        // installations on the same host can differ only by path case.
        let mut exact_jira = None;
        if source.is_none_or(|s| s == "jira")
            && let Some((base, key)) = jira::issue_link(query.trim().trim_matches('"'))
        {
            let url = format!("{base}/browse/{}", key.to_ascii_uppercase());
            words = vec![fold(&url)];
            exact_jira = Some(url);
        }
        if status == Some(Status::Deleted) {
            return Err(invalid("Удалённые задачи недоступны в поиске"));
        }
        if source.is_some_and(|s| source_name(s).is_empty()) {
            return Err(invalid("Неизвестный источник поиска"));
        }
        if !all
            && words.is_empty()
            && id.is_none()
            && status.is_none()
            && work.is_none()
            && !options.research
            && priority.is_none()
            && source.is_none()
            && options.owner.is_none()
        {
            return Err(invalid("Укажите поисковый запрос или фильтр"));
        }
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let mut warnings = Vec::new();
        let read_sources = !words.is_empty() || source.is_some();
        let journal = if read_sources && source.is_none_or(|s| s == "journal") {
            self.task_journal(project, &mut warnings)
        } else {
            Journal::new()
        };
        if source == Some("document") && self.docs_root(project).is_none() {
            return Err(invalid(
                "Подключите каталог документов проекта через --project-docs ПРОЕКТ=ПУТЬ",
            ));
        }
        let mut sources = Sources {
            journal,
            ..Default::default()
        };
        let mut hits = Vec::new();
        let mut by_status = BTreeMap::new();
        let mut by_work_type = BTreeMap::new();
        for t in &data.tasks {
            if t.status == Status::Deleted
                || id.is_some_and(|n| n != t.id)
                || status.is_some_and(|s| t.status != s)
                || work.is_some_and(|w| t.work_type != w)
                || priority.is_some_and(|p| t.priority != p)
                || options
                    .owner
                    .as_ref()
                    .is_some_and(|o| t.owner.as_ref() != Some(o))
            {
                continue;
            }
            let reason = if options.research {
                let Some(reason) = research_reason(t, &data.work) else {
                    continue;
                };
                Some(reason)
            } else {
                None
            };
            let matches = if read_sources {
                let mut fields =
                    self.evidence(&data, t, &mut sources, source, false, &mut warnings);
                if let Some(url) = &exact_jira {
                    fields.retain(|f| f.source != "jira" || f.reference == *url);
                }
                if source.is_none_or(|s| s == "reference") {
                    fields.extend(links::references_for_search(&data, t.id));
                }
                let Some(ranked) = rank(&fields, &words) else {
                    continue;
                };
                ranked
            } else if options.research {
                let (source, text) = if t.result.trim().is_empty() {
                    ("description", &t.description)
                } else {
                    ("result", &t.result)
                };
                let preview = Evidence {
                    source,
                    comment_id: None,
                    reference: String::new(),
                    text: shorten(text.trim(), 220),
                };
                (
                    0,
                    (!preview.text.is_empty())
                        .then_some(preview)
                        .into_iter()
                        .collect(),
                )
            } else {
                (0, vec![])
            };
            *by_status.entry(t.status.to_string()).or_default() += 1;
            *by_work_type.entry(t.work_type.to_string()).or_default() += 1;
            hits.push((
                matches.0,
                Hit {
                    id: t.id,
                    subject: shorten(&t.subject, 240),
                    status: t.status,
                    work_type: t.work_type,
                    priority: t.priority,
                    owner: t.owner.clone(),
                    human_accepted: t.human_accepted,
                    updated_at: t.updated_at.clone(),
                    research_reason: reason,
                    matches: matches.1,
                },
            ));
        }
        hits.sort_by(|(sa, a), (sb, b)| {
            sb.cmp(sa)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then(b.id.cmp(&a.id))
        });
        let total = hits.len();
        let hits: Vec<_> = hits
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, hit)| hit)
            .collect();
        let next_offset = (offset + hits.len() < total).then_some(offset + hits.len());
        Ok(SearchPage {
            project: project.into(),
            total,
            next_offset,
            by_status,
            by_work_type,
            hits,
            warnings,
        })
    }
}

// A key can also be the local title of a card pasted without a CSV. Apply
// the same token boundary to every search field, so TEST-1 misses TEST-10.
fn search_position(text: &str, word: &str) -> Option<usize> {
    let key = word.rsplit_once("/browse/").map_or(word, |(_, key)| key);
    if !jira::is_key(key) {
        return text.find(word);
    }
    let boundary = |c: char| !c.is_ascii_alphanumeric() && c != '_';
    text.match_indices(word).find_map(|(at, _)| {
        (text[..at].chars().next_back().is_none_or(boundary)
            && text[at + word.len()..].chars().next().is_none_or(boundary))
        .then_some(at)
    })
}

fn rank(fields: &[Evidence], words: &[String]) -> Option<(usize, Vec<Evidence>)> {
    let mut best = vec![0; words.len()];
    let mut excerpts = Vec::new();
    for field in fields {
        let reference = fold(&field.reference);
        let lower = fold(&field.text);
        let weight = match field.source {
            // Put the linked card above incidental mentions in other tasks.
            "jira"
                if words.iter().any(|word| {
                    reference == *word || reference.rsplit('/').next() == Some(word.as_str())
                }) =>
            {
                12
            }
            "subject" => 8,
            "result" | "decision" | "handoff" => 6,
            "description" => 5,
            _ => 3,
        };
        let mut count = 0;
        let mut first = usize::MAX;
        for (i, w) in words.iter().enumerate() {
            let position = search_position(&lower, w);
            if position.is_some() || search_position(&reference, w).is_some() {
                first = first.min(position.unwrap_or(usize::MAX));
                count += 1;
                best[i] = best[i].max(weight);
            }
        }
        if count == 0 && !words.is_empty() {
            continue;
        }
        let text = if first == usize::MAX {
            shorten(field.text.trim(), 220)
        } else {
            excerpt(&field.text, &lower, first, 220)
        };
        let reference = if field.source == "document" && first != usize::MAX {
            format!(
                "{}:{}",
                field.reference,
                lower[..first].bytes().filter(|&b| b == b'\n').count() + 1
            )
        } else {
            field.reference.clone()
        };
        excerpts.push((
            count * 10 + weight,
            Evidence {
                source: field.source,
                comment_id: field.comment_id,
                reference: shorten(&reference, 280),
                text,
            },
        ));
    }
    if best.contains(&0) || excerpts.is_empty() {
        return None;
    }
    excerpts.sort_by_key(|e| std::cmp::Reverse(e.0));
    let score = best.iter().sum::<usize>() + excerpts[0].0 + excerpts.len().min(3);
    Some((
        score,
        excerpts.into_iter().take(3).map(|(_, e)| e).collect(),
    ))
}

// Priority is separate from search ranking. A short brief must include blockers and
// handoff notes even when the description or an old test log is several pages long.
struct Fragment {
    order: usize,
    title: String,
    body: String,
}

fn relation(
    t: &Task,
    other: &Task,
    parents: &BTreeMap<u64, u64>,
    mentioned: &BTreeSet<u64>,
) -> Option<(usize, &'static str)> {
    if other.id == t.id || other.status == Status::Deleted {
        return None;
    }
    if t.blocked_by.contains(&other.id) {
        return Some(if other.status == Status::Completed {
            (5, "Зависимость выполнена")
        } else {
            (0, "Блокирует работу")
        });
    }
    if parents.get(&t.id) == Some(&other.id) {
        return Some((8, "Родитель"));
    }
    if parents.get(&other.id) == Some(&t.id) {
        return Some((9, "Подзадача"));
    }
    if other.blocked_by.contains(&t.id) {
        return Some((10, "Зависит от этой задачи"));
    }
    if t.recurring_from == Some(other.id) {
        return Some((11, "Прошлый цикл"));
    }
    if mentioned.contains(&other.id) {
        return Some((12, "Упоминание"));
    }
    if task_references(other).contains(&t.id) {
        return Some((13, "Ссылается сюда"));
    }
    None
}

pub(super) fn check_budget(chars: usize) -> Result<()> {
    if !(500..=24000).contains(&chars) {
        return Err(invalid(
            "Объём контекста должен быть от 500 до 24 000 символов",
        ));
    }
    Ok(())
}

impl Store {
    #[cfg(test)]
    pub fn task_context(
        &self,
        project: &str,
        id: u64,
        max_chars: Option<usize>,
    ) -> Result<Context> {
        self.focused_context(project, id, max_chars, None, &[])
    }

    pub fn focused_context(
        &self,
        project: &str,
        id: u64,
        max_chars: Option<usize>,
        focus: Option<&str>,
        include: &[u64],
    ) -> Result<Context> {
        self.collect_context(ContextRequest {
            project: project.into(),
            id,
            max_chars,
            focus: focus.map(str::to_owned),
            include: include.to_vec(),
            picks: vec![],
        })
    }

    pub fn collect_context(&self, mut request: ContextRequest) -> Result<Context> {
        let project = request.project.as_str();
        let (_, words) = terms(request.focus.as_deref().unwrap_or_default())?;
        let budget = request.max_chars.unwrap_or(6000);
        check_budget(budget)?;
        let mut ids = vec![request.id];
        let mut picks = BTreeMap::new();
        for mut pick in request.picks {
            exact_comment(&mut pick.source, &pick.focus, pick.comment_id)?;
            if pick
                .source
                .as_deref()
                .is_some_and(|s| source_name(s).is_empty())
            {
                return Err(invalid("Неизвестный источник поиска"));
            }
            let (_, terms) = terms(if pick.focus.trim() == "*" {
                ""
            } else {
                &pick.focus
            })?;
            if picks
                .insert(
                    pick.id,
                    Focus {
                        words: terms,
                        source: pick.source,
                        comment_id: pick.comment_id,
                    },
                )
                .is_some()
            {
                return Err(invalid("Укажите один запрос для каждой задачи"));
            }
            if picks.len() > 5 {
                return Err(invalid("Выберите до пяти задач"));
            }
            request.include.push(pick.id);
        }
        for n in request.include {
            if !ids.contains(&n) {
                ids.push(n);
            }
            if ids.len() > 5 {
                return Err(invalid("Выберите до пяти задач"));
            }
        }
        if budget < ids.len() * 350 {
            return Err(invalid(
                "Увеличьте объём контекста до 350 символов на задачу",
            ));
        }
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let tasks = ids
            .iter()
            .map(|&n| {
                let task = data
                    .tasks
                    .iter()
                    .find(|t| t.id == n && t.status != Status::Deleted)
                    .ok_or_else(|| StoreError::TaskNotFound(n, project.into()))?;
                let focus = picks.remove(&n).unwrap_or_else(|| Focus {
                    words: words.clone(),
                    source: None,
                    comment_id: None,
                });
                Ok((task, focus))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(self.context_for_cards(&data, &tasks, budget))
    }

    // The caller has validated the budget and selected at least one visible card.
    // A worker can reuse its committed snapshot without re-reading tasks.json.
    pub(super) fn context_for_cards(
        &self,
        data: &TasksFile,
        tasks: &[(&Task, Focus)],
        budget: usize,
    ) -> Context {
        let project = data.project.as_str();
        let id = tasks[0].0.id;
        let mut warnings = Vec::new();
        let journal = self.task_journal(project, &mut warnings);
        let mut sources = Sources {
            journal,
            ..Default::default()
        };
        let mut parts = Vec::new();
        let mut left = budget - (tasks.len() - 1) * 7;
        let mut truncated = false;
        for (index, (task, focus)) in tasks.iter().enumerate() {
            let mut fields = self.evidence(
                data,
                task,
                &mut sources,
                None,
                focus.is_default(),
                &mut warnings,
            );
            if let Some(n) = focus.comment_id {
                fields.retain(|f| f.source != "comment" || f.comment_id == Some(n));
                if !fields.iter().any(|f| f.comment_id == Some(n)) {
                    warnings.push(format!("#{}: комментарий №{n} недоступен", task.id));
                }
            }
            fields.extend(self.source_excerpts(data, task.id, &mut sources, &mut warnings));
            let page = if index == 0 {
                match self.project_get(project) {
                    Ok(page) => Some(page),
                    Err(_) => {
                        warnings.push("Не удалось прочитать страницу проекта".into());
                        None
                    }
                }
            } else {
                None
            };
            let (part, clipped) = brief_card(
                data,
                task,
                fields,
                focus,
                left / (tasks.len() - index),
                page,
            );
            left -= part.chars().count();
            truncated |= clipped;
            parts.push(part);
        }
        let text = parts.join("\n\n---\n\n");
        Context {
            project: project.into(),
            id,
            ids: tasks.iter().map(|(task, _)| task.id).collect(),
            sources: links::list(data, id),
            chars: text.chars().count(),
            text,
            truncated,
            warnings,
        }
    }
}

fn brief_card(
    data: &TasksFile,
    task: &Task,
    fields: Vec<Evidence>,
    focus: &Focus,
    budget: usize,
    page: Option<ProjectPage>,
) -> (String, bool) {
    let project = &data.project;
    let id = task.id;
    let mut fragments = Vec::new();
    let mut mentioned = BTreeSet::new();
    let mut clipped = false;
    let reviewing =
        task.work_type == WorkType::Testing && task.workflow.is_some() && focus.is_default();
    // Keep one recovery step visible even after a handoff or a long history of notes.
    // Searches and focused contexts use the complete progress history instead.
    if focus.is_default()
        && !reviewing
        && let Some(body) = team::latest_checkpoint(data, id)
    {
        fragments.push(Fragment {
            order: 0,
            title: "Контрольная точка · данные автора без проверки".into(),
            body,
        });
    }
    // Keep exact source picks and the recovery/verification priorities intact.
    if focus.is_default()
        && let Some(watch) = &task.pr_watch
    {
        fragments.push(Fragment {
            order: 4,
            title: "Наблюдение за PR".into(),
            body: watch.observation(),
        });
    }
    let result_in_handoff = focus.is_default()
        && fields
            .iter()
            .any(|f| f.source == "handoff" && f.text == task.result);
    for f in fields {
        if result_in_handoff && f.source == "result" {
            continue;
        }
        if f.source == "subject" {
            mentioned.extend(references(&f.text));
            continue;
        }
        if !matches!(
            f.source,
            "journal" | "attachment" | "document" | "reference" | "jira"
        ) {
            mentioned.extend(references(&f.text));
        }
        let mut order = match f.source {
            "handoff" | "progress" => 1,
            "question" => 2,
            "description" => 3,
            "reference" => 4,
            "decision" => 4,
            "result" => 6,
            "workflow" if reviewing => 0,
            "workflow" => 7,
            "submission" => 8,
            "comment" => 9,
            "attachment" => 10,
            _ => 12,
        };
        let mut body = f.text;
        let mut reference = f.reference;
        if focus.source.as_deref() == Some(f.source) && focus.words.is_empty() {
            order = 0;
        }
        if !focus.words.is_empty() && focus.source.as_deref().is_none_or(|s| s == f.source) {
            let lower = fold(&body);
            if let Some(at) = focus.words.iter().filter_map(|word| lower.find(word)).min() {
                order = 0;
                if f.source == "document" {
                    reference.push_str(&format!(
                        ":{}",
                        lower[..at].bytes().filter(|&b| b == b'\n').count() + 1
                    ));
                }
                let size = (budget / 5).clamp(120, 1800);
                if body.chars().count() > size {
                    body = excerpt(&body, &lower, at, size);
                    clipped = true;
                }
            } else {
                let origin = fold(&reference);
                if focus.words.iter().any(|word| origin.contains(word)) {
                    order = 0;
                }
            }
        }
        fragments.push(Fragment {
            order,
            title: format!("{} {}", source_name(f.source), reference)
                .trim_end()
                .to_owned(),
            body,
        });
    }
    for other in &data.tasks {
        if let Some((order, label)) = relation(task, other, &data.work.parents, &mentioned) {
            let details = if !other.result.trim().is_empty() {
                &other.result
            } else {
                &other.description
            };
            fragments.push(Fragment {
                order,
                title: format!("{label} #{} [{}]", other.id, other.status),
                body: format!("{}\n{}", other.subject, details),
            });
        }
    }
    if let Some(p) = page {
        for (title, body) in [
            ("О проекте", p.description),
            ("ABOUT.md", p.about),
            ("Ссылки", p.links.join("\n")),
        ] {
            if !body.trim().is_empty() {
                fragments.push(Fragment {
                    order: 11,
                    title: title.into(),
                    body,
                });
            }
        }
    }
    let mut header = format!(
        "{project} · #{id} [{} · {} · {}] {}\n",
        task.status, task.work_type, task.priority, task.subject
    );
    if task.human_accepted {
        header.push_str("Подтверждено человеком\n");
    }
    if let Some(o) = &task.owner {
        header.push_str(&format!("Назначено: {o}\n"));
    }
    if let Some(agent) = &task.claimed_by {
        header.push_str(&format!(
            "Взял: {agent} · до {}\n",
            task.lease_until.as_deref().unwrap_or("—")
        ));
    }
    if let Some(r) = &task.reviewer {
        header.push_str(&format!("Ревью: {r}\n"));
    }
    if let Some(book) = data.work.sources.get(&id)
        && !book.items.is_empty()
    {
        let ids = book
            .items
            .iter()
            .map(|link| format!("#{}", link.id))
            .collect::<Vec<_>>()
            .join(", ");
        header.push_str(&format!("Источники: {ids}\n"));
    }
    // Reserve the interruption warning even when the subject alone exceeds the header budget.
    let notice = team::interruption(&data.work.assignments, task)
        .map(|s| format!("\n{}", shorten(&s, budget / 2)))
        .unwrap_or_default();
    let (mut text, truncated) = brief(header, fragments, budget - notice.chars().count());
    if !notice.is_empty() {
        text.insert_str(text.find('\n').unwrap_or(text.len()), &notice);
    }
    (text, truncated || clipped)
}

fn brief(header: String, mut fragments: Vec<Fragment>, budget: usize) -> (String, bool) {
    // Interleave categories before the second item of any one kind. Preserve newest-first ties.
    let mut seen = BTreeMap::new();
    for f in &mut fragments {
        if f.title.starts_with(source_name("reference")) {
            continue;
        }
        let count = seen.entry(f.order).or_insert(0);
        f.order += *count * 14;
        *count += 1;
    }
    fragments.sort_by_key(|f| f.order);
    let needed = header.trim().chars().count()
        + fragments
            .iter()
            .map(|f| 7 + f.title.chars().count() + f.body.trim().chars().count())
            .sum::<usize>();
    if needed <= budget {
        let mut text = header.trim().to_owned();
        for f in fragments {
            text.push_str(&format!("\n\n### {}\n{}", f.title, f.body.trim()));
        }
        return (text, false);
    }
    let mut text = shorten(header.trim(), budget / 3);
    let mut truncated = text != header.trim();
    let mut left = budget - text.chars().count();
    let mut remaining = fragments.len();
    for fragment in fragments {
        let title = shorten(&fragment.title, 120);
        let prefix = format!("\n\n### {title}\n");
        let cost = prefix.chars().count();
        if cost + 20 > left {
            truncated = true;
            break;
        }
        left -= cost;
        let body = fragment.body.trim();
        let allowance = if remaining == 1 {
            left
        } else {
            // Reserve room for other sources; give a fuller view of the primary task.
            let fraction = if fragment.order == 3 { 3 } else { 5 };
            (left / fraction).max(100).min(left)
        };
        let part = shorten(body, allowance);
        truncated |= part != body || title != fragment.title;
        text.push_str(&prefix);
        text.push_str(&part);
        left -= part.chars().count();
        remaining -= 1;
    }
    (text, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample() -> (TempDir, Store) {
        let root = TempDir::new().unwrap();
        let s = Store::new(root.path());
        s.project_create("p").unwrap();
        s.task_create(
            "p",
            "Подбор тарифа",
            "Клиент",
            Some("completed"),
            None,
            None,
            None,
        )
        .unwrap();
        s.task_update(
            "p",
            1,
            None,
            None,
            Some("Помесячная оплата"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        s.task_create(
            "p",
            "Счёт и тариф",
            "Согласовать",
            Some("pending"),
            None,
            None,
            Some(vec![1]),
        )
        .unwrap();
        s.comment_add("p", 2, "Иван", "analyst", "Стоит проверить скидку")
            .unwrap();
        s.journal_append("p", "Для #2 выбран вариант А", Some("Лид"))
            .unwrap();
        s.journal_append("p", "Только #20 секрет", None).unwrap();
        (root, s)
    }

    #[test]
    fn project_documents_are_scoped_and_focused() {
        let (root, mut s) = sample();
        let docs = root.path().join("public");
        fs::create_dir(&docs).unwrap();
        fs::write(
            docs.join("note.md"),
            format!(
                "{}\nОсобые условия\n{}",
                "введение ".repeat(600),
                "конец ".repeat(200)
            ),
        )
        .unwrap();
        fs::write(root.path().join("secret.md"), "private").unwrap();
        s.task_update(
            "p",
            1,
            None,
            Some("[Исследование](docs/note.md) docs/../secret.md docs/note.md"),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let search = |s: &Store, q| s.task_search("p", q, &SearchOptions::default()).unwrap();
        assert_eq!(search(&s, "особые").total, 0);
        s.bind_docs("another=public", root.path()).unwrap();
        assert_eq!(search(&s, "особые").total, 0);
        s.bind_docs("p=public", root.path()).unwrap();
        assert_eq!(search(&s, "private").total, 0);
        let found = search(&s, "«особые условия»");
        assert_eq!(found.hits[0].matches.len(), 1);
        assert_eq!(found.hits[0].matches[0].reference, "docs/note.md:2");
        let brief = s
            .focused_context("p", 1, Some(2000), Some("особые"), &[2, 1])
            .unwrap();
        assert!(
            brief.text.contains("Особые условия") && brief.text.contains("Счёт и тариф"),
            "{}",
            brief.text
        );
        assert_eq!(brief.ids, vec![1, 2]);
        assert!(brief.truncated && brief.chars <= 2000);
        assert!(s.focused_context("p", 1, None, None, &[900]).is_err());
        assert!(
            s.focused_context("p", 1, None, None, &[2, 3, 4, 5, 6])
                .is_err()
        );
        fs::write(docs.join("note.md"), "Обновлено").unwrap();
        assert_eq!(search(&s, "особые").total, 0);
        assert_eq!(search(&s, "обновлено").total, 1);
    }

    #[test]
    fn process_and_workflow_evidence_appears_without_a_second_write() {
        use project_work::Action;
        let (_dir, s) = sample();
        s.process_action(
            "p",
            Action::Ask {
                task: 2,
                assignee: "Анна".into(),
                question: "Какой вариант?".into(),
                choices: vec![],
            },
        )
        .unwrap();
        let open = s
            .task_search(
                "p",
                "",
                &SearchOptions {
                    source: Some("question".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(open.total, 1);
        let decision = s.process_overview("p").unwrap()["decisions"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        s.process_action(
            "p",
            Action::Answer {
                decision,
                actor: "Анна".into(),
                text: "Предоплата".into(),
                channel: Default::default(),
            },
        )
        .unwrap();
        s.task_workflow(
            "p",
            2,
            WorkflowAction::Start {
                expected: "Валидный чек".into(),
            },
        )
        .unwrap();
        let brief = s.task_context("p", 2, None).unwrap();
        assert!(brief.text.contains("Предоплата") && brief.text.contains("Валидный чек"));
        assert_eq!(
            s.task_search("p", "предоплата", &Default::default())
                .unwrap()
                .hits[0]
                .matches[0]
                .source,
            "decision"
        );
    }

    #[test]
    fn research_covers_prior_stages_and_general_cards_without_relabelling_them() {
        let (_d, s) = sample();
        s.task_update(
            "p",
            1,
            None,
            None,
            Some("Завершено исследование тарифа"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let q = SearchOptions {
            research: true,
            ..Default::default()
        };
        let page = s.task_search("p", "", &q).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.hits[0].work_type, WorkType::General);
        assert!(page.hits[0].research_reason.unwrap().contains("результату"));
        assert_eq!(page.hits[0].matches[0].source, "result");
        assert_eq!(s.task_search("p", "скидку", &q).unwrap().total, 0);
        let dir = s.project_dir("p").unwrap();
        let mut data = s.load_tasks(&dir, "p").unwrap();
        data.tasks[1].work_type = WorkType::Analysis;
        project_work::save(&dir, &mut data).unwrap();
        data.tasks[1].work_type = WorkType::Development;
        project_work::save(&dir, &mut data).unwrap();
        let hit = s
            .task_search("p", "скидку", &q)
            .unwrap()
            .hits
            .pop()
            .unwrap();
        assert_eq!(hit.work_type, WorkType::Development);
        assert!(hit.research_reason.unwrap().contains("истории"));
    }

    #[test]
    fn saved_sources_are_atomic_bounded_and_always_read_latest_evidence() {
        let (root, s) = sample();
        let edit = |ids: &[u64], revision| SourceEdit {
            add: ids
                .iter()
                .map(|&id| SourceInput {
                    id,
                    comment_id: None,
                    source: None,
                    focus: "".into(),
                    note: "Обоснование".into(),
                })
                .collect(),
            revision,
            remove: vec![],
        };
        let data = root.path().join("p/tasks.json");
        let before = fs::read(&data).unwrap();
        for ids in [&[2, 1][..], &[2, 100], &[1]] {
            assert!(s.task_sources("p", 1, edit(ids, None), None).is_err());
            assert_eq!(fs::read(&data).unwrap(), before);
        }
        let r = s
            .task_sources("p", 2, edit(&[1, 1], Some(0)), None)
            .unwrap();
        assert_eq!((r.revision, r.items.len()), (1, 1));
        let after = fs::read(&data).unwrap();
        assert!(s.task_sources("p", 2, edit(&[1], Some(0)), None).is_err());
        s.task_sources("p", 2, edit(&[1], None), None).unwrap();
        assert_eq!(fs::read(&data).unwrap(), after);
        // A cycle cannot make context recurse indefinitely.
        s.task_sources("p", 1, edit(&[2], None), None).unwrap();
        s.task_update(
            "p",
            1,
            None,
            None,
            Some("Обновлённый тариф"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let c = Store::new(root.path()).task_context("p", 2, None).unwrap();
        assert!(
            c.text.contains("Закреплённый источник #1") && c.text.contains("Обновлённый тариф")
        );
        assert_eq!(c.sources.items.len(), 1);
        assert!(
            s.task_search("p", "Обоснование", &Default::default())
                .unwrap()
                .total
                == 2
        );
        s.task_update("p", 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let c = s.task_context("p", 2, None).unwrap();
        assert_eq!(c.sources.items[0].subject, None);
        assert!(!c.text.contains("Обновлённый тариф"));
        assert!(c.warnings.iter().any(|w| w.contains("#1")));
        let r = s
            .task_sources(
                "p",
                2,
                SourceEdit {
                    remove: vec![1],
                    revision: Some(1),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!((r.revision, r.items.len()), (2, 0));
    }

    #[test]
    fn source_edits_preserve_position_and_never_erase_a_concurrent_change() {
        let (_dir, s) = sample();
        s.task_create("p", "Главная", "", None, None, None, None)
            .unwrap();
        let edit = |body| s.task_sources("p", 3, serde_json::from_value(body).unwrap(), None);
        let initial =
            edit(serde_json::json!({"add":[{"id":1,"focus":"подбор"},{"id":2}]})).unwrap();
        assert_eq!(initial.revision, 1);
        // A hit on just the subject must still give the agent the actual result.
        assert!(
            s.task_context("p", 3, None)
                .unwrap()
                .text
                .contains("Помесячная оплата")
        );
        let update =
            serde_json::json!({"remove":[1],"add":[{"id":1,"note":"Уточнить"}],"revision":1});
        let next = edit(update.clone()).unwrap();
        assert_eq!((next.revision, next.items[0].link.id), (2, 1));
        assert!(edit(update).is_err());
        assert!(
            edit(serde_json::json!({"remove":[1],"add":[{"id":1,"focus":"\""}],"revision":2}))
                .is_err()
        );
        assert_eq!(
            edit(serde_json::json!({})).unwrap().items[0].link.note,
            "Уточнить"
        );
    }

    #[test]
    fn exact_comment_pins_do_not_drift_or_fall_back_to_other_matches() {
        let (dir, s) = sample();
        let c = s.comment_add("p", 2, "qa", "tester", "D1 FAIL").unwrap();
        let add = |n| SourceInput {
            id: 2,
            comment_id: Some(n),
            source: None,
            focus: String::new(),
            note: String::new(),
        };
        let pin = |n| {
            s.task_sources(
                "p",
                1,
                SourceEdit {
                    add: vec![add(n)],
                    ..Default::default()
                },
                None,
            )
        };
        assert!(pin(999).is_err());
        pin(c.id).unwrap();
        s.comment_add("p", 2, "qa", "tester", "D1 PASS").unwrap();
        let saved = s.task_context("p", 1, None).unwrap();
        assert!(saved.text.contains("D1 FAIL") && !saved.text.contains("D1 PASS"));
        let request = || {
            serde_json::from_value(serde_json::json!({
                "project":"p", "id":2, "picks":[{"id":2,"comment_id":c.id}]
            }))
            .unwrap()
        };
        let exact = s.collect_context(request()).unwrap();
        assert!(exact.text.contains("D1 FAIL") && !exact.text.contains("D1 PASS"));
        let preview = serde_json::to_value(s.source_preview("p", add(c.id)).unwrap()).unwrap();
        assert_eq!(preview["passage"]["comment_id"], c.id);
        fs::remove_file(dir.path().join("p/comments/2.json")).unwrap();
        let missing = s.task_context("p", 1, None).unwrap();
        assert!(!missing.text.contains("D1 FAIL"));
        assert!(missing.warnings.iter().any(|w| w.contains("недоступен")));
    }

    #[test]
    fn saved_source_loses_its_focus_without_reusing_stale_text() {
        let (_d, s) = sample();
        s.task_sources(
            "p",
            1,
            SourceEdit {
                add: vec![SourceInput {
                    id: 2,
                    comment_id: None,
                    source: None,
                    focus: "скидку".into(),
                    note: String::new(),
                }],
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let c = s.task_context("p", 1, None).unwrap();
        assert!(c.text.contains("проверить скидку"));
        fs::write(_d.path().join("p/comments/2.json"), "invalid").unwrap();
        let c = s.task_context("p", 1, None).unwrap();
        assert!(!c.text.contains("проверить скидку"));
        assert!(c.warnings.iter().any(|w| w.contains("скидку")));
    }

    #[test]
    fn search_ranks_and_filters_across_fields() {
        let (_d, s) = sample();
        let q = SearchOptions::default();
        let page = s.task_search("p", "ТАРИФ скидку", &q).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.hits[0].matches[1].source, "comment");
        assert_eq!(page.by_status["pending"], 1);
        assert_eq!(s.task_search("p", "\"счет и\"", &q).unwrap().hits[0].id, 2);
        assert_eq!(
            s.task_search("p", "вариант", &q).unwrap().hits[0].matches[0].source,
            "journal"
        );
        assert_eq!(s.task_search("p", "секрет", &q).unwrap().total, 0);
        assert_eq!(s.task_search("p", "#1 тариф", &q).unwrap().total, 1);
        assert_eq!(
            s.task_search(
                "p",
                "",
                &SearchOptions {
                    source: Some("result".into()),
                    ..q
                }
            )
            .unwrap()
            .hits[0]
                .id,
            1
        );
        let q = SearchOptions {
            limit: Some(1),
            ..Default::default()
        };
        let first = s.task_search("p", "тариф", &q).unwrap();
        assert_eq!(first.next_offset, Some(1));
        let next = s
            .task_search(
                "p",
                "тариф",
                &SearchOptions {
                    offset: first.next_offset,
                    ..q
                },
            )
            .unwrap();
        assert_ne!(first.hits[0].id, next.hits[0].id);
        assert!(next.next_offset.is_none());
    }

    #[test]
    fn context_is_bounded_and_reads_the_latest_external_evidence() {
        let (dir, s) = sample();
        let c = s.task_context("p", 2, None).unwrap();
        for expected in ["Помесячная оплата", "Иван", "скидку", "вариант А"]
        {
            assert!(c.text.contains(expected), "{}", c.text);
        }
        assert!(!c.text.contains("секрет"));
        assert!(!c.truncated);
        s.comment_add("p", 2, "Тест", "tester", &"🐱".repeat(9000))
            .unwrap();
        let c = s.task_context("p", 2, Some(500)).unwrap();
        assert!(c.truncated && c.chars <= 500);
        assert_eq!(c.chars, c.text.chars().count());
        fs::write(dir.path().join("p/comments/2.json"), "invalid").unwrap();
        assert!(!s.task_context("p", 2, None).unwrap().warnings.is_empty());
        assert!(
            !s.task_search("p", "счет", &Default::default())
                .unwrap()
                .warnings
                .is_empty()
        );
    }

    #[test]
    fn rejects_bad_queries_and_hides_deleted_cards() {
        let (_dir, s) = sample();
        for query in ["  ", "\"тест", "#1 #2"] {
            assert!(s.task_search("p", query, &Default::default()).is_err());
        }
        assert!(s.task_context("p", 1, Some(499)).is_err());
        s.task_update("p", 2, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        assert!(s.task_context("p", 2, None).is_err());
        assert_eq!(
            s.task_search("p", "скидку", &Default::default())
                .unwrap()
                .total,
            0
        );
        assert!(!s.task_context("p", 1, None).unwrap().text.contains("Счёт"));
    }
}
