//! One-way import into a project. A Jira snapshot belongs to a local card, but
//! never owns its subject, notes, workflow, assignee, or status after creation.
use super::*;
use std::collections::BTreeMap;

pub const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ROWS: usize = 1000;
const MAX_MATCHES: usize = 3;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JiraImport {
    #[serde(default)]
    pub base_url: String,
    pub text: String,
    /// Omit for a preview. Applying requires the same input and a current plan.
    pub apply: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraSnapshot {
    pub base_url: String,
    pub key: String,
    pub summary: String,
    pub status: String,
}

impl JiraSnapshot {
    pub fn url(&self) -> String {
        format!("{}/browse/{}", self.base_url, self.key)
    }
}

#[derive(Debug, Serialize)]
pub struct JiraPlan {
    pub token: String,
    pub base_url: String,
    pub rows: Vec<JiraRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal_warning: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct JiraRow {
    pub line: usize,
    pub key: String,
    pub summary: String,
    pub status: String,
    pub action: &'static str,
    pub id: u64,
    /// Advisory examples in other projects, never part of a write or its token.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<JiraMatch>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct JiraMatch {
    pub project: String,
    pub id: u64,
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::InvalidQuery(message.into())
}

fn at(line: usize, reason: &str) -> StoreError {
    invalid(format!("Строка {line}. {reason}"))
}

pub(super) fn is_key(key: &str) -> bool {
    let Some((prefix, number)) = key.split_once('-') else {
        return false;
    };
    (1..=64).contains(&prefix.len())
        && prefix.as_bytes()[0].is_ascii_alphabetic()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && (1..=18).contains(&number.len())
        && !number.starts_with('0')
        && number.bytes().all(|b| b.is_ascii_digit())
}

fn site(input: &str) -> Result<String> {
    let error = || invalid("Укажите HTTPS-адрес сайта Jira без логина, пароля и параметров.");
    let input = input.trim();
    let (scheme, rest) = input.split_once("://").ok_or_else(error)?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    // Reject ambiguous forms before URL normalization can discard credentials,
    // extra slashes or dot segments. Allow an installation path such as /jira.
    if !scheme.eq_ignore_ascii_case("https")
        || input.len() > 512
        || authority.is_empty()
        || authority.ends_with(':')
        || path.starts_with('/')
        || path.contains("//")
        || input.contains(['@', '?', '#', '\\', '%'])
        || input.chars().any(|c| c.is_whitespace() || c.is_control())
        || path.trim_end_matches('/').split('/').any(|part| {
            matches!(part, "." | ".." | "browse")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err(error());
    }
    let url = url::Url::parse(input).map_err(|_| error())?;
    // URL parsing can turn 127.1 or a single number into a different
    // looking IPv4 address. Accept only explicit dotted quads or IPv6.
    let ambiguous_ip = url.domain().is_none()
        && !authority.starts_with('[')
        && authority
            .split(':')
            .next()
            .unwrap_or_default()
            .parse::<std::net::Ipv4Addr>()
            .is_err();
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
        || ambiguous_ip
        || url.domain().is_some_and(|host| {
            host.len() > 253
                || host.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        })
    {
        return Err(error());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Parse a single permalink for both import and exact source lookup. Only
/// the host and key are case-insensitive, never the installation path.
pub(super) fn issue_link(text: &str) -> Option<(String, &str)> {
    if text.chars().any(char::is_whitespace) {
        return None;
    }
    let path = text.split(['?', '#']).next()?;
    let (base, key) = path
        .strip_suffix('/')
        .unwrap_or(path)
        .rsplit_once("/browse/")?;
    if base.ends_with('/') || !is_key(key) {
        return None;
    }
    Some((site(base).ok()?, key))
}

#[derive(Debug)]
struct Entry {
    line: usize,
    key: String,
    summary: String,
    status: String,
}

fn entry(line: usize, key: &str, summary: &str, status: &str) -> Result<Entry> {
    let key = key.trim();
    if !is_key(key) {
        return Err(at(
            line,
            "Нужен ключ Jira вида TEST-123 или ссылка на задачу.",
        ));
    }
    let clean = |s: &str, limit| {
        if s.chars().count() > limit
            || s.chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
        {
            return Err(at(line, "Проверьте длину и символы темы или статуса."));
        }
        Ok(s.trim().replace(['\t', '\r', '\n'], " "))
    };
    Ok(Entry {
        line,
        key: key.to_ascii_uppercase(),
        summary: clean(summary, 1024)?,
        status: clean(status, 256)?,
    })
}

fn parse_list(text: &str, base_url: &mut String) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        for word in line.split_whitespace() {
            for part in word.split([',', ';']).filter(|p| !p.is_empty()) {
                let key = if part.contains("://") {
                    let (base, key) = issue_link(part).ok_or_else(|| {
                        at(n, "Нужна HTTPS-ссылка на задачу Jira с /browse/ и ключом.")
                    })?;
                    if !base_url.is_empty() && *base_url != base {
                        return Err(at(
                            n,
                            "За один раз можно перенести задачи только с одного сайта Jira.",
                        ));
                    }
                    *base_url = base;
                    key
                } else {
                    part
                };
                if entries.len() == MAX_ROWS {
                    return Err(at(n, "Разделите список на группы до 1000 задач."));
                }
                entries.push(entry(n, key, "", "")?);
                // Commas and semicolons are valid in a query or fragment.
                // Only whitespace can end a URL after its first '?' or '#'.
                if part.contains(['?', '#']) {
                    break;
                }
            }
        }
    }
    Ok(entries)
}

// The CSV reader deliberately tolerates broken quoting. Check it first so an
// unmatched quote cannot silently swallow subsequent tasks into one cell.
// Record starts are physical lines, including blank lines and embedded LF.
fn csv_lines(text: &str, separator: u8) -> Result<Vec<usize>> {
    let mut starts = Vec::new();
    let mut quoted = false;
    for (i, line) in text.lines().enumerate() {
        if !quoted {
            if line.is_empty() {
                continue;
            }
            if starts.len() > MAX_ROWS {
                return Err(at(i + 1, "Разделите CSV на группы до 1000 задач."));
            }
            starts.push(i + 1);
        }
        let mut start = true;
        let mut bytes = line.bytes().peekable();
        while let Some(b) = bytes.next() {
            if b == b'"' {
                if quoted && bytes.next_if_eq(&b'"').is_some() {
                    continue;
                }
                if (!quoted && !start) || (quoted && bytes.peek().is_some_and(|&b| b != separator))
                {
                    return Err(at(i + 1, "Проверьте кавычки в CSV."));
                }
                quoted = !quoted;
            }
            start = b == separator;
        }
    }
    if quoted {
        return Err(at(
            *starts.last().unwrap_or(&1),
            "В CSV не закрыты кавычки.",
        ));
    }
    Ok(starts)
}

fn parse_csv(text: &str, separator: u8) -> Result<Vec<Entry>> {
    let starts = csv_lines(text, separator)?;
    let header = starts.first().copied().unwrap_or(1);
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(separator)
        .from_reader(text.as_bytes());
    let mut key = None;
    let mut summary = None;
    let mut status = None;
    let columns = reader
        .headers()
        .map_err(|_| at(header, "Проверьте первую строку CSV."))?;
    for (index, column) in columns.iter().enumerate() {
        let field = match column.trim().to_lowercase().as_str() {
            "issue key" | "work item key" | "key" | "ключ" | "ключ задачи" => {
                &mut key
            }
            "summary" | "тема" | "заголовок" | "название" => &mut summary,
            "status" | "статус" | "состояние" => &mut status,
            _ => continue, // Repeated Comment, attachment and custom fields are never copied.
        };
        if field.replace(index).is_some() {
            return Err(at(
                header,
                "Оставьте по одному столбцу для ключа, темы и статуса.",
            ));
        }
    }
    let (Some(key), Some(summary)) = (key, summary) else {
        return Err(at(
            header,
            "Выгрузите столбцы Issue key (Ключ) и Summary (Тема).",
        ));
    };
    let mut entries = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let line = *starts
            .get(index + 1)
            .ok_or_else(|| at(header, "Проверьте переносы строк в CSV."))?;
        let record =
            record.map_err(|_| at(line, "Число столбцов в CSV отличается от заголовка."))?;
        if record[summary].trim().is_empty() {
            return Err(at(line, "Заполните тему задачи в столбце Summary."));
        }
        entries.push(entry(
            line,
            &record[key],
            &record[summary],
            status.map_or("", |n| &record[n]),
        )?);
    }
    Ok(entries)
}

fn parse(request: &JiraImport) -> Result<(String, Vec<Entry>)> {
    if request.text.len() > MAX_TEXT_BYTES {
        return Err(invalid("Размер выгрузки Jira превышает 2 МиБ."));
    }
    let mut base_url = if request.base_url.trim().is_empty() {
        String::new()
    } else {
        site(&request.base_url)?
    };
    let text = request
        .text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    let first_word = first
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .next()
        .unwrap_or_default();
    let mut quoted = false;
    let delimiter = first.bytes().find(|&b| {
        if b == b'"' {
            quoted = !quoted;
        }
        !quoted && matches!(b, b',' | b';')
    });
    let entries = match delimiter {
        Some(separator) if !is_key(first_word) && !first_word.contains("://") => {
            parse_csv(&text, separator)?
        }
        _ => parse_list(&text, &mut base_url)?,
    };
    if entries.is_empty() {
        return Err(invalid("Вставьте ключи, ссылки или CSV с задачами Jira."));
    }
    if base_url.is_empty() {
        return Err(invalid(
            "Укажите сайт Jira или вставьте полную ссылку на задачу.",
        ));
    }
    Ok((base_url, entries))
}

fn plan(
    data: &TasksFile,
    base_url: String,
    entries: &[Entry],
    input_hash: &str,
) -> Result<JiraPlan> {
    let mut existing = BTreeMap::new();
    for task in &data.tasks {
        if let Some(snapshot) = data.work.jira.get(&task.id)
            && snapshot.base_url == base_url
            && existing
                .insert(snapshot.key.as_str(), (task, snapshot))
                .is_some()
        {
            return Err(StoreError::Workflow(
                "Один ключ Jira привязан к нескольким задачам. Проверьте проект.".into(),
            ));
        }
    }

    let mut seen = BTreeMap::<&str, usize>::new();
    let mut previous = Vec::new();
    let mut rows = Vec::<JiraRow>::with_capacity(entries.len());
    let mut next = data.next_id;
    for (index, item) in entries.iter().enumerate() {
        let mut summary = item.summary.clone();
        let mut status = item.status.clone();
        let (id, action) = if let Some(&first) = seen.get(item.key.as_str()) {
            let other = &entries[first];
            if item.summary != other.summary || item.status != other.status {
                return Err(at(
                    item.line,
                    &format!("Данные по ключу отличаются от строки {}.", other.line),
                ));
            }
            summary.clone_from(&rows[first].summary);
            status.clone_from(&rows[first].status);
            (rows[first].id, "duplicate")
        } else {
            seen.insert(&item.key, index);
            if let Some(&(task, old)) = existing.get(item.key.as_str()) {
                previous.push((task, old));
                if summary.is_empty() {
                    summary.clone_from(&old.summary);
                }
                if status.is_empty() {
                    status.clone_from(&old.status);
                }
                let action = if task.status == Status::Deleted {
                    "deleted"
                } else if old.summary == summary && old.status == status {
                    "unchanged"
                } else {
                    "update"
                };
                (task.id, action)
            } else {
                let id = next;
                next = next
                    .checked_add(1)
                    .ok_or_else(|| invalid("Невозможно присвоить номер задачи."))?;
                (id, "create")
            }
        };
        rows.push(JiraRow {
            line: item.line,
            key: item.key.clone(),
            summary,
            status,
            action,
            id,
            matches: Vec::new(),
        });
    }

    // Hash both sides. A concurrent change can leave the proposed action
    // "update" and the new summary identical while changing what it replaces.
    let bytes = serde_json::to_vec(&(
        "jira-v1",
        &data.project,
        &base_url,
        input_hash,
        &rows,
        previous,
    ))
    .map_err(|_| invalid("Не удалось проверить план переноса Jira."))?;
    Ok(JiraPlan {
        token: crate::sha256::hex(&bytes),
        base_url,
        rows,
        journal_warning: None,
    })
}

// Only inspect siblings for new keys. Read each project at most once per
// batch and never let a missing or damaged neighbour block the destination.
fn preview_matches(
    root: &Path,
    project: &str,
    plan: &mut JiraPlan,
    mut load: impl FnMut(&Path, &str) -> Result<TasksFile>,
) {
    let mut wanted: BTreeMap<_, _> = plan
        .rows
        .iter_mut()
        .filter(|row| row.action == "create")
        .map(|row| (row.key.as_str(), &mut row.matches))
        .collect();
    if wanted.is_empty() {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut names: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != project)
        .collect();
    names.sort_unstable();
    for name in names {
        if wanted.is_empty() {
            break;
        }
        let dir = root.join(&name);
        let Some(files) = ProjectFiles::inspect(&dir) else {
            continue;
        };
        if files.tasks != LocalEntry::File || files.metadata().ok().flatten().is_none() {
            continue;
        }
        let Ok(data) = load(&dir, &name) else {
            continue;
        };
        if data.work.jira.is_empty() {
            continue;
        }
        // load_tasks orders cards by ID; the cap is deterministic across reads.
        for task in data.tasks {
            if task.status == Status::Deleted {
                continue;
            }
            if let Some(source) = data.work.jira.get(&task.id)
                && source.base_url == plan.base_url
                && let Some(matches) = wanted.get_mut(source.key.as_str())
            {
                matches.push(JiraMatch {
                    project: name.clone(),
                    id: task.id,
                });
                if matches.len() == MAX_MATCHES {
                    wanted.remove(source.key.as_str());
                }
            }
        }
    }
}

impl Store {
    pub fn jira_import(&self, project: &str, request: JiraImport) -> Result<JiraPlan> {
        let (base_url, entries) = parse(&request)?;
        let input_hash = crate::sha256::hex(request.text.as_bytes());
        let dir = self.project_dir(project)?;
        // Only the destination determines the plan. Sibling hints are added
        // after hashing, and never read while holding the destination lock.
        let lock = request
            .apply
            .as_ref()
            .map(|_| acquire_lock(&dir))
            .transpose()?;
        let mut data = self.load_tasks(&dir, project)?;
        let mut plan = plan(&data, base_url, &entries, &input_hash)?;
        let Some(token) = request.apply else {
            preview_matches(&self.root, project, &mut plan, |dir, name| {
                self.load_tasks(dir, name)
            });
            return Ok(plan);
        };
        if token != plan.token {
            return Err(StoreError::Workflow(
                "Данные изменились. Обновите предпросмотр Jira перед переносом.".into(),
            ));
        }
        let ts = now();
        let mut created = 0;
        let mut updated = 0;
        for row in &plan.rows {
            match row.action {
                "create" => {
                    let subject = if row.summary.is_empty() {
                        &row.key
                    } else {
                        &row.summary
                    };
                    let task = new_task(
                        row.id,
                        project,
                        subject,
                        "",
                        Status::Backlog,
                        WorkType::General,
                        Priority::default(),
                        None,
                        Vec::new(),
                        ts.clone(),
                    );
                    data.push_created(task);
                    data.next_id += 1;
                    created += 1;
                }
                "update" => updated += 1,
                _ => continue,
            }
            data.work.jira.insert(
                row.id,
                JiraSnapshot {
                    base_url: plan.base_url.clone(),
                    key: row.key.clone(),
                    summary: row.summary.clone(),
                    status: row.status.clone(),
                },
            );
        }
        if created + updated > 0 {
            project_work::save(&dir, &mut data)?;
            drop(lock); // journal_append acquires the project lock itself.
            // The tasks are committed. A journal failure must not make a
            // caller retry a successful import or expose local diagnostics.
            if self
                .journal_append(
                    project,
                    &format!("Jira. Создано задач — {created}, обновлено источников — {updated}."),
                    None,
                )
                .is_err()
            {
                plan.journal_warning =
                    Some("Задачи сохранены. Записать итог в журнал не удалось.".into());
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::knowledge::SearchOptions;
    use tempfile::TempDir;

    const SITE: &str = "https://jira.example.test";
    const P: &str = "personal";

    fn setup() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        store.project_create(P).unwrap();
        (dir, store)
    }

    fn request(text: &str) -> JiraImport {
        JiraImport {
            base_url: SITE.into(),
            text: text.into(),
            apply: None,
        }
    }

    fn apply(store: &Store, mut input: JiraImport) -> JiraPlan {
        input.apply = Some(store.jira_import(P, input.clone()).unwrap().token);
        store.jira_import(P, input).unwrap()
    }

    fn files(dir: &TempDir) -> [Option<Vec<u8>>; 2] {
        ["tasks.json", "JOURNAL.md"].map(|name| fs::read(dir.path().join(P).join(name)).ok())
    }

    fn seed_project(store: &Store, name: &str, mut input: JiraImport) {
        store.project_create(name).unwrap();
        input.apply = Some(store.jira_import(name, input.clone()).unwrap().token);
        store.jira_import(name, input).unwrap();
    }

    #[test]
    fn preview_shows_only_exact_live_matches_without_affecting_confirmation() {
        let (dir, store) = setup();
        let mut input = JiraImport {
            base_url: format!("{SITE}/Jira"),
            ..request("TEST-1,test-1 TEST-10")
        };
        let original = store.jira_import(P, input.clone()).unwrap();
        let before = files(&dir);
        seed_project(
            &store,
            "team",
            JiraImport {
                base_url: "https://JIRA.EXAMPLE.test:443/Jira/".into(),
                ..request(
                    "Issue key,Summary,Status\nOTHER-1,private-title,Done\nTEST-1,private-summary,private-status",
                )
            },
        );
        store
            .task_update(
                "team",
                2,
                None,
                None,
                None,
                Some("completed"),
                None,
                None,
                None,
            )
            .unwrap();
        let team_tasks = dir.path().join("team/tasks.json");
        let team_before = fs::read(&team_tasks).unwrap();
        for (name, site) in [
            ("host", "https://other.example.test/Jira"),
            ("path", "https://jira.example.test/jira"),
            ("root", SITE),
        ] {
            seed_project(
                &store,
                name,
                JiraImport {
                    base_url: site.into(),
                    ..input.clone()
                },
            );
        }
        seed_project(
            &store,
            "removed",
            JiraImport {
                text: "TEST-1".into(),
                ..input.clone()
            },
        );
        store
            .task_update(
                "removed",
                1,
                None,
                None,
                None,
                Some("deleted"),
                None,
                None,
                None,
            )
            .unwrap();
        for (name, file) in [("bad-meta", "project.json"), ("bad-tasks", "tasks.json")] {
            seed_project(&store, name, input.clone());
            fs::write(dir.path().join(name).join(file), "{").unwrap();
        }
        let preview = store.jira_import(P, input.clone()).unwrap();
        assert_eq!(files(&dir), before);
        assert_eq!(preview.token, original.token);
        let json = serde_json::to_value(&preview).unwrap();
        assert_eq!(
            json["rows"][0]["matches"],
            serde_json::json!([{"project": "team", "id": 2}])
        );
        assert_eq!(json["rows"][1]["action"], "duplicate");
        assert!(json["rows"][1].get("matches").is_none());
        assert!(json["rows"][2].get("matches").is_none());
        assert!(!json.to_string().contains("private-"));

        // A new match in a neighbour cannot invalidate a confirmed destination.
        seed_project(&store, "late", input.clone());
        input.apply = Some(preview.token);
        let applied = store.jira_import(P, input.clone()).unwrap();
        assert_eq!(applied.rows, original.rows);
        assert!(!serde_json::to_string(&applied).unwrap().contains("matches"));
        assert_eq!(fs::read(&team_tasks).unwrap(), team_before);
        input.apply = None;
        input.text = "Issue key,Summary\nTEST-1,Changed\nTEST-10,New".into();
        let update = store.jira_import(P, input.clone()).unwrap();
        assert!(
            update
                .rows
                .iter()
                .all(|r| r.action == "update" && r.matches.is_empty())
        );
        input.text = "TEST-1 TEST-10".into();
        let repeat = store.jira_import(P, input).unwrap();
        assert!(
            repeat
                .rows
                .iter()
                .all(|r| r.action == "unchanged" && r.matches.is_empty())
        );
    }

    #[test]
    fn preview_reads_each_project_once_and_caps_matches_in_stable_order() {
        let (dir, store) = setup();
        for name in ["z", "c", "a", "b"] {
            seed_project(&store, name, request("TEST-2 TEST-1"));
        }
        let target = store.load_tasks(&dir.path().join(P), P).unwrap();
        let inspect = |count: usize| {
            let text = (1..=count)
                .map(|id| format!("TEST-{id}"))
                .collect::<Vec<_>>()
                .join("\n");
            let (base, entries) = parse(&request(&text)).unwrap();
            let mut preview = plan(&target, base, &entries, "input").unwrap();
            let mut reads = Vec::new();
            preview_matches(dir.path(), P, &mut preview, |path, name| {
                reads.push(name.to_owned());
                store.load_tasks(path, name)
            });
            (preview, reads)
        };
        let (full, reads) = inspect(MAX_ROWS);
        assert_eq!(reads, ["a", "b", "c", "z"]);
        for (row, id) in full.rows.iter().zip([2, 1]) {
            let expected = ["a", "b", "c"].map(|name| JiraMatch {
                project: name.into(),
                id,
            });
            assert_eq!(row.matches, expected);
        }
        assert!(full.rows[2..].iter().all(|r| r.matches.is_empty()));
        let (small, reads) = inspect(2);
        assert_eq!(reads, ["a", "b", "c"]);
        assert_eq!(small.rows, full.rows[..2]);

        apply(&store, request("TEST-1 TEST-2"));
        let mut repeat = store.jira_import(P, request("TEST-1 TEST-2")).unwrap();
        preview_matches(dir.path(), P, &mut repeat, |_, _| {
            panic!("unnecessary read")
        });
    }

    #[test]
    fn csv_preserves_rows_and_only_copies_permitted_fields() {
        let (dir, store) = setup();
        let csv = concat!(
            "\u{feff}Status,Summary,Issue key,Comment,Comment,Assignee,Description\r\n",
            "In Progress,\"Поиск, \"\"ещё\"\"\",test-1,\"private-a\r\nprivate-b\",private-c,private-d,private-e\r\n",
            "Open,\"Поиск, \"\"ещё\"\"\",TEST-10,x,y,z,w\r\n",
        );
        let before = files(&dir);
        let preview = store.jira_import(P, request(csv)).unwrap();
        assert_eq!(files(&dir), before);
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0].summary, "Поиск, \"ещё\"");
        assert_eq!(preview.rows[0].key, "TEST-1");
        assert_eq!(preview.rows[0].line, 2);
        assert_eq!(preview.rows[1].line, 4);
        let plan = apply(&store, request(csv));
        assert_eq!(plan.rows, preview.rows);
        assert_eq!((plan.rows[0].id, plan.rows[1].id), (1, 2));
        let view = store.task_get(P, 1).unwrap();
        assert_eq!(view.task.status, Status::Backlog);
        assert_eq!(view.task.owner, None);
        assert!(view.task.description.is_empty());
        assert_eq!(view.task.subject, "Поиск, \"ещё\"");
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["jira"]["status"], "In Progress");
        assert_eq!(json["jira"]["key"], "TEST-1");
        let saved = files(&dir);
        for bytes in saved.iter().flatten() {
            assert!(!String::from_utf8_lossy(bytes).contains("private-"));
        }
        assert!(!serde_json::to_string(&plan).unwrap().contains("private-"));
        let repeat = apply(&store, request(csv));
        assert!(repeat.rows.iter().all(|r| r.action == "unchanged"));
        assert_eq!(files(&dir), saved);
    }

    #[test]
    fn pasted_keys_links_and_csv_share_identity_and_keep_local_edits() {
        let (_dir, store) = setup();
        let links =
            "test-1,TEST-10  https://JIRA.EXAMPLE.test:443/browse/TEST-1?share=secret#note\nTEST-2";
        let result = apply(
            &store,
            JiraImport {
                base_url: String::new(),
                ..request(links)
            },
        );
        assert_eq!(result.base_url, SITE);
        assert_eq!(result.rows[2].action, "duplicate");
        assert_eq!(result.rows[2].id, 1);
        assert_eq!(result.rows[3].id, 3);
        assert!(!serde_json::to_string(&result).unwrap().contains("secret"));
        assert_eq!(store.task_get(P, 1).unwrap().task.subject, "TEST-1");

        store
            .task_update(
                P,
                1,
                Some("Мой заголовок"),
                Some("Мои заметки"),
                Some("Локальный результат"),
                Some("in_progress"),
                Some("high"),
                Some(Some("local".into())),
                Some(vec![2]),
            )
            .unwrap();
        store
            .comment_add(P, 1, "local", "человек", "Оставить заметку")
            .unwrap();
        let local = store.task_get(P, 1).unwrap().task;
        let csv = "Ключ;Тема;Статус\ntest-1;\"Сверить;\nпротокол\";Done\n";
        let plan = apply(&store, request(csv));
        assert_eq!(plan.rows[0].action, "update");
        assert_eq!(plan.rows[0].id, 1);
        let view = store.task_get(P, 1).unwrap();
        assert_eq!(view.task, local);
        let source = view.jira.unwrap();
        assert_eq!(source.summary, "Сверить; протокол");
        assert_eq!(source.status, "Done");
        assert_eq!(source.url(), format!("{SITE}/browse/TEST-1"));

        let csv = "Work item key,Summary\nTEST-1,Обновление";
        apply(&store, request(csv));
        let repeated = apply(&store, request("test-1"));
        assert_eq!(repeated.rows[0].action, "unchanged");
        assert_eq!(repeated.rows[0].status, "Done");
        assert_eq!(repeated.rows[0].summary, "Обновление");
        assert_eq!(store.task_get(P, 1).unwrap().task, local);
        let found = store
            .task_search(P, "test-1", &SearchOptions::default())
            .unwrap();
        assert_eq!(found.total, 1);
        assert_eq!(found.hits[0].id, 1);
        assert_eq!(found.hits[0].matches[0].source, "jira");
        assert_eq!(found.hits[0].matches[0].reference, source.url());
        assert_eq!(
            store
                .task_search(P, "Оставить", &SearchOptions::default())
                .unwrap()
                .total,
            1
        );
        let jira = SearchOptions {
            source: Some("jira".into()),
            ..Default::default()
        };
        assert_eq!(store.task_search(P, "TEST-1", &jira).unwrap().total, 1);
        let by_url = store.task_search(P, &source.url(), &jira).unwrap();
        assert_eq!(by_url.total, 1);
        store
            .task_create(P, "Проверить TEST-1", "", None, None, None, None)
            .unwrap();
        let mentions = store
            .task_search(P, "TEST-1", &SearchOptions::default())
            .unwrap();
        assert_eq!(mentions.total, 2);
        assert_eq!(mentions.hits[0].id, 1);
    }

    #[test]
    fn same_key_different_sites_are_distinct_and_deletion_is_respected() {
        let (dir, store) = setup();
        apply(&store, request("ABC-1"));
        let second = apply(
            &store,
            JiraImport {
                base_url: "https://second.example.test:8443/jira/".into(),
                ..request("https://second.example.test:8443/jira/browse/abc-1")
            },
        );
        assert_eq!(second.rows[0].id, 2);
        store
            .task_update(P, 1, None, None, None, Some("deleted"), None, None, None)
            .unwrap();
        let before = files(&dir);
        let deleted = apply(&store, request("ABC-1"));
        assert_eq!(deleted.rows[0].action, "deleted");
        assert_eq!(files(&dir), before);
        assert_eq!(store.task_list(P, None, None, None).unwrap().len(), 1);
    }

    #[test]
    fn rejects_invalid_rows_and_ambiguous_duplicates_without_any_write() {
        let (dir, store) = setup();
        let before = files(&dir);
        for (text, line) in [
            ("Issue key,Summary\nABC-1,ok\nABC-2,\"private-secret", 3),
            (
                "Issue key,Summary\nABC-1,ok\nABC-2,\"bad\"private-secret",
                3,
            ),
            (
                "Issue key,Summary\nABC-1,\"one\ntwo\"\nABC-2,private-secret,other",
                4,
            ),
            ("Issue key,Summary\nABC-1,ok\nabc-1,private-secret", 3),
            ("Issue key,Summary\nABC-1,ok\nprivate-secret,missing", 3),
            ("Issue key,Summary\nABC-1,ok\nABC-2,", 3),
            ("Issue key,Key,Summary\nABC-1,ABC-2,private-secret", 1),
            ("Issue id,Summary\n1234,private-secret", 1),
            ("TEST-1\nhttps://other.example.test/browse/TEST-2", 2),
        ] {
            let error = store
                .jira_import(
                    P,
                    JiraImport {
                        apply: Some("bad-token".into()),
                        ..request(text)
                    },
                )
                .unwrap_err()
                .to_string();
            assert!(error.contains(&format!("Строка {line}.")), "{error}");
            assert!(!error.contains("private-secret"));
            assert_eq!(files(&dir), before);
        }
    }

    #[test]
    fn rejects_untrusted_or_oversized_input() {
        let userinfo = "user:secret";
        let private_site = format!("https://{userinfo}@jira.example.invalid");
        let private_issue = format!("{private_site}/browse/ABC-1");
        for base_url in [
            "http://jira.example.test",
            private_site.as_str(),
            "https://@jira.example.test",
            "https://jira.example.test?token=secret",
            "https://jira.example.test#secret",
            "javascript:alert(1)",
            "https:///empty",
            "https://.",
            "https://jira..example.test",
            "https://-jira.example.test",
            "https://jira.example.test:0",
            "https://jira.example.test//jira",
            "https://jira.example.test/jira//part",
            "https://127.1",
            "https://2130706433",
            "https://0x7f000001",
            "https://jira.example.test/../other",
            "https://jira.example.test\\bad",
            "https://jira.example.test/browse/ABC-1",
            "",
        ] {
            let input = JiraImport {
                base_url: base_url.into(),
                ..request("ABC-1")
            };
            let error = parse(&input).unwrap_err().to_string();
            assert!(!error.contains("secret"));
        }
        for text in [
            private_issue.as_str(),
            "https://jira.example.test/browse/ABC-1/extra",
            "https://jira.example.test//browse/ABC-1",
            "https://jira.example.test/jira//browse/ABC-1",
            "https://jira.example.test/browse/ABC-1%2Fmore",
            "ABC-0",
            "123",
            "ABC-X",
            "ABC-12-3",
            "ABC-001",
            "",
            "Issue key,Summary",
        ] {
            assert!(parse(&request(text)).is_err(), "{text:?}");
        }
        assert!(parse(&request(&"ABC-1 ".repeat(MAX_ROWS + 1))).is_err());
        assert!(parse(&request(&"x".repeat(MAX_TEXT_BYTES + 1))).is_err());
        assert!(
            serde_json::from_str::<JiraImport>(r#"{"base_url":"","text":"","token":"x"}"#).is_err()
        );
    }

    #[test]
    fn query_and_fragment_are_never_extra_tasks() {
        let (dir, store) = setup();
        let input = format!(
            "DEMO-1,{SITE}/browse/DEMO-2?labels=private,DEMO-8;DEMO-9\n\
             {SITE}/browse/DEMO-3#context;DEMO-10,DEMO-11 \t\
             {SITE}/browse/DEMO-4,DEMO-5;demo-6 {SITE}/browse/DEMO-7?x=1, DEMO-12"
        );
        let result = apply(
            &store,
            JiraImport {
                base_url: String::new(),
                ..request(&input)
            },
        );
        let keys: Vec<_> = result.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "DEMO-1", "DEMO-2", "DEMO-3", "DEMO-4", "DEMO-5", "DEMO-6", "DEMO-7", "DEMO-12"
            ]
        );
        assert_eq!(
            store.task_list(P, None, None, None).unwrap().len(),
            keys.len()
        );
        for bytes in files(&dir).iter().flatten() {
            assert!(!String::from_utf8_lossy(bytes).contains("private"));
        }
    }

    #[test]
    fn full_link_preserves_installation_path_case_but_not_host_or_key_case() {
        let (_dir, store) = setup();
        for path in ["Jira", "jira"] {
            let base_url = format!("{SITE}/{path}/");
            apply(
                &store,
                JiraImport {
                    base_url,
                    ..request("TASK-1")
                },
            );
        }
        for source in [None, Some("jira".into())] {
            let filter = SearchOptions {
                source,
                ..Default::default()
            };
            assert_eq!(store.task_search(P, "task-1", &filter).unwrap().total, 2);
            for (path, id) in [("Jira", 1), ("jira", 2)] {
                let url = format!("https://JIRA.EXAMPLE.test:443/{path}/browse/task-1?share=1#c");
                let hits = store.task_search(P, &url, &filter).unwrap();
                assert_eq!(hits.total, 1);
                assert_eq!(hits.hits[0].id, id);
            }
            let unknown = format!("{SITE}/JIRA/browse/TASK-1");
            assert_eq!(store.task_search(P, &unknown, &filter).unwrap().total, 0);
        }
        for base in [
            "https://127.0.0.1:8443/jira",
            "https://[::1]:8443",
            "https://tracker/team/jira",
        ] {
            assert_eq!(site(base).unwrap(), base);
        }
    }

    #[test]
    fn journal_failure_is_a_warning_only_after_commit() {
        let (dir, store) = setup();
        // A directory cannot be appended to, regardless of account privileges.
        fs::create_dir(dir.path().join(P).join("JOURNAL.md")).unwrap();
        for (text, action) in [("DEMO-1", "create"), ("Key,Summary\nDEMO-1,New", "update")] {
            let preview = store.jira_import(P, request(text)).unwrap();
            assert!(
                serde_json::to_value(&preview)
                    .unwrap()
                    .get("journal_warning")
                    .is_none()
            );
            let saved = apply(&store, request(text));
            assert_eq!(saved.rows, preview.rows);
            assert_eq!(saved.rows[0].action, action);
            assert_eq!(
                saved.journal_warning.as_deref(),
                Some("Задачи сохранены. Записать итог в журнал не удалось.")
            );
            let before = files(&dir);
            let repeated = apply(&store, request(text));
            assert_eq!(repeated.rows[0].action, "unchanged");
            assert!(repeated.journal_warning.is_none());
            assert_eq!(files(&dir), before);
        }
        assert_eq!(store.task_list(P, None, None, None).unwrap().len(), 1);
        assert_eq!(store.task_get(P, 1).unwrap().jira.unwrap().summary, "New");
    }

    #[test]
    fn independent_previews_do_not_invalidate_each_other_until_conflicting_edits() {
        let (dir, store) = setup();
        apply(&store, request("DEMO-1 DEMO-2"));
        let preview = |number, status: &str| {
            let mut input = request(&format!("Key,Summary,Status\nDEMO-{number},Test,{status}"));
            input.apply = Some(store.jira_import(P, input.clone()).unwrap().token);
            input
        };
        let before = files(&dir);
        let a = preview(1, "Open");
        let b = preview(1, "Done");
        let unrelated = preview(2, "Ready");
        assert_eq!(files(&dir), before);
        store.jira_import(P, a).unwrap();
        assert!(matches!(
            store.jira_import(P, b),
            Err(StoreError::Workflow(_))
        ));
        store.jira_import(P, unrelated).unwrap();
        let first = store.task_get(P, 1).unwrap();
        assert_eq!(first.task.status, Status::Backlog);
        assert_eq!(first.jira.unwrap().status, "Open");
        assert_eq!(store.task_get(P, 2).unwrap().jira.unwrap().status, "Ready");
    }

    #[test]
    fn token_is_bound_to_project_input_and_previous_snapshot_even_for_updates() {
        let (dir, store) = setup();
        let text = "Key,Summary\nABC-1,Original";
        let preview = store.jira_import(P, request(text)).unwrap();
        store.project_create("other").unwrap();
        for (project, changed) in [("other", text), (P, "Key,Summary\nABC-1,Other")] {
            let input = JiraImport {
                apply: Some(preview.token.clone()),
                ..request(changed)
            };
            assert!(matches!(
                store.jira_import(project, input),
                Err(StoreError::Workflow(_))
            ));
        }
        let signed = || JiraImport {
            apply: Some(preview.token.clone()),
            ..request(text)
        };
        let other_site = JiraImport {
            base_url: "https://another.example.test".into(),
            ..signed()
        };
        assert!(matches!(
            store.jira_import(P, other_site),
            Err(StoreError::Workflow(_))
        ));
        store.jira_import(P, signed()).unwrap();
        assert!(matches!(
            store.jira_import(P, signed()),
            Err(StoreError::Workflow(_))
        ));

        let target = "Key,Summary\nABC-1,Target";
        let preview = store.jira_import(P, request(target)).unwrap();
        apply(&store, request("Key,Summary\nABC-1,Intermediate"));
        let before = files(&dir);
        let old_token = JiraImport {
            apply: Some(preview.token),
            ..request(target)
        };
        assert!(matches!(
            store.jira_import(P, old_token),
            Err(StoreError::Workflow(_))
        ));
        assert_eq!(files(&dir), before);
        assert_eq!(
            store.task_get(P, 1).unwrap().jira.unwrap().summary,
            "Intermediate"
        );
    }

    #[test]
    fn simultaneous_confirmations_commit_one_batch_and_one_journal_entry() {
        let (_dir, store) = setup();
        let mut batch = request("ABC-1, ABC-2, ABC-3");
        batch.apply = Some(store.jira_import(P, batch.clone()).unwrap().token);
        let start = std::sync::Barrier::new(2);
        let confirm = || {
            start.wait();
            store.jira_import(P, batch.clone())
        };
        let results = std::thread::scope(|scope| {
            let worker = scope.spawn(confirm);
            [confirm(), worker.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(
            results
                .iter()
                .any(|r| matches!(r, Err(StoreError::Workflow(_))))
        );
        assert_eq!(store.task_list(P, None, None, None).unwrap().len(), 3);
        assert_eq!(store.journal_read(P, None).unwrap().len(), 1);
    }

    #[test]
    fn stale_preview_cannot_override_local_work_or_apply_the_rest_of_a_batch() {
        let (dir, store) = setup();
        let links = "https://jira.example.test/browse/ABC-1?share=x, ABC-2";
        assert_eq!(apply(&store, request(links)).rows.len(), 2);
        let mut batch = request("Issue key,Summary,Status\nABC-3,Start,New\nABC-1,Change,Done");
        batch.apply = Some(store.jira_import(P, batch.clone()).unwrap().token);
        store
            .task_update(
                P,
                1,
                Some("Мой новый план"),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let before = files(&dir);
        assert!(matches!(
            store.jira_import(P, batch),
            Err(StoreError::Workflow(_))
        ));
        assert_eq!(files(&dir), before);
        assert_eq!(store.task_list(P, None, None, None).unwrap().len(), 2);
    }
}
