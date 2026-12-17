//! Source lists live on the destination card. Store references and intent only,
//! so every reader gets the current evidence and the same project access rules.
use super::*;

const LIMIT: usize = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceInput {
    /// Another visible card in this project.
    pub id: u64,
    /// Optional task_search source filter, e.g. comment, decision or document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Pin this exact comment on the source task instead of a changing search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<u64>,
    /// Optional terms for locating the relevant passage in that card.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus: String,
    /// Why this source matters, at most 400 characters.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl SourceInput {
    fn normalize(&mut self) -> Result<()> {
        self.note = self.note.trim().to_owned();
        if self.note.chars().count() > 400 {
            return Err(invalid(
                "Примечание к источнику должно содержать не более 400 символов",
            ));
        }
        self.focus = self.focus.trim().to_owned();
        if self.focus == "*" {
            self.focus.clear();
        }
        terms(&self.focus)?;
        exact_comment(&mut self.source, &self.focus, self.comment_id)?;
        if self
            .source
            .as_deref()
            .is_some_and(|s| source_name(s).is_empty())
        {
            return Err(invalid("Неизвестный источник поиска"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct SourcePreview {
    passage: Option<Evidence>,
    warnings: Vec<String>,
}

#[derive(Default, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceEdit {
    /// Attach up to five direct references. Existing identical links are a no-op.
    #[serde(default)]
    pub add: Vec<SourceInput>,
    /// Detach these source task ids. The source cards are never edited.
    #[serde(default)]
    pub remove: Vec<u64>,
    /// Optional optimistic version returned by the last read.
    pub revision: Option<u64>,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub(crate) struct SourceBook {
    pub(in crate::store) revision: u64,
    pub(in crate::store) items: Vec<SourceInput>,
}

#[derive(Debug, Serialize)]
pub struct SourceList {
    pub id: u64,
    pub revision: u64,
    pub items: Vec<SourceView>,
}

#[derive(Debug, Serialize)]
pub struct SourceView {
    #[serde(flatten)]
    pub link: SourceInput,
    pub subject: Option<String>,
    pub status: Option<Status>,
    pub updated_at: Option<String>,
}

fn find(data: &TasksFile, id: u64) -> Option<&Task> {
    data.tasks
        .iter()
        .find(|t| t.id == id && t.status != Status::Deleted)
}

fn conflict(message: &str) -> StoreError {
    StoreError::Workflow(message.to_owned())
}

pub(super) fn list(data: &TasksFile, id: u64) -> SourceList {
    let book = data.work.sources.get(&id);
    let items = book
        .into_iter()
        .flat_map(|b| &b.items)
        .map(|link| {
            let task = find(data, link.id);
            SourceView {
                link: link.clone(),
                subject: task.map(|t| shorten(&t.subject, 240)),
                status: task.map(|t| t.status),
                updated_at: task.map(|t| t.updated_at.clone()),
            }
        })
        .collect();
    SourceList {
        id,
        revision: book.map_or(0, |b| b.revision),
        items,
    }
}

impl Store {
    pub fn task_sources(
        &self,
        project: &str,
        id: u64,
        edit: SourceEdit,
        worker: Option<&Worker>,
    ) -> Result<SourceList> {
        let write = !edit.add.is_empty() || !edit.remove.is_empty();
        let dir = self.project_dir(project)?;
        let _lock = if write {
            Some(acquire_lock(&dir)?)
        } else {
            None
        };
        let mut data = self.load_tasks(&dir, project)?;
        let task = find(&data, id).ok_or_else(|| StoreError::TaskNotFound(id, project.into()))?;
        if !write {
            return Ok(list(&data, id));
        }
        self.check_source_writer(&dir, &data, task, worker)?;
        if edit.add.len() > LIMIT || edit.remove.len() > LIMIT {
            return Err(invalid("Можно закрепить до пяти источников"));
        }
        let current = data.work.sources.get(&id);
        let revision = current.map_or(0, |b| b.revision);
        if edit.revision.is_some_and(|expected| expected != revision) {
            return Err(conflict("Подборка изменилась. Откройте её заново."));
        }
        let mut items = current.map(|b| b.items.clone()).unwrap_or_default();
        items.retain(|item| !edit.remove.contains(&item.id));
        for mut item in edit.add {
            if item.id == id {
                return Err(invalid("Задача не может быть источником для самой себя"));
            }
            if find(&data, item.id).is_none() {
                return Err(StoreError::TaskNotFound(item.id, project.into()));
            }
            item.normalize()?;
            if let Some(n) = item.comment_id
                && !Self::load_comments(&dir, item.id)?
                    .comments
                    .iter()
                    .any(|c| c.id == n)
            {
                return Err(invalid(&format!(
                    "#{}: комментарий №{n} недоступен",
                    item.id
                )));
            }
            if let Some(old) = items.iter().find(|v| v.id == item.id) {
                if old != &item {
                    return Err(conflict(
                        "Источник уже закреплён с другими настройками. Измените его в карточке задачи.",
                    ));
                }
                continue;
            }
            items.push(item);
        }
        if items.len() > LIMIT {
            return Err(invalid("У задачи может быть не более пяти источников"));
        }
        // A replace (remove + add in one edit) must not demote that passage
        // in a short context. New links follow the previously saved ones.
        if let Some(book) = current {
            items.sort_by_key(|item| {
                book.items
                    .iter()
                    .position(|old| old.id == item.id)
                    .unwrap_or(LIMIT)
            });
        }
        if current.map_or(items.is_empty(), |b| b.items == items) {
            return Ok(list(&data, id));
        }
        let revision = revision
            .checked_add(1)
            .ok_or_else(|| conflict("Превышено число изменений подборки"))?;
        data.work.sources.insert(id, SourceBook { revision, items });
        if let Some(task) = data.tasks.iter_mut().find(|t| t.id == id) {
            task.updated_at = now();
        }
        project_work::save(&dir, &mut data)?;
        Ok(list(&data, id))
    }

    pub fn source_preview(&self, project: &str, mut link: SourceInput) -> Result<SourcePreview> {
        link.normalize()?;
        let data = self.load_tasks(&self.project_dir(project)?, project)?;
        let task = find(&data, link.id)
            .ok_or_else(|| StoreError::TaskNotFound(link.id, project.into()))?;
        let mut warnings = Vec::new();
        let mut sources = Sources::default();
        if link.source.as_deref().is_none_or(|s| s == "journal") {
            sources.journal = self.task_journal(project, &mut warnings);
        }
        let passage = self.source_passage(&data, task, &link, &mut sources, &mut warnings);
        Ok(SourcePreview { passage, warnings })
    }

    // Both the preview and the brief resolve the same live evidence. Do not
    // silently substitute a result for a missing comment or document.
    fn source_passage(
        &self,
        data: &TasksFile,
        task: &Task,
        link: &SourceInput,
        sources: &mut Sources,
        warnings: &mut Vec<String>,
    ) -> Option<Evidence> {
        let filter = link.source.as_deref();
        let mut fields = self.evidence(data, task, sources, filter, false, warnings);
        if let Some(n) = link.comment_id {
            let Some(mut found) = fields.into_iter().find(|f| f.comment_id == Some(n)) else {
                warnings.push(format!("#{}: комментарий №{n} недоступен", task.id));
                return None;
            };
            found.text = shorten(found.text.trim(), 600);
            return Some(found);
        }
        if filter == Some("reference") {
            fields.extend(references_for_search(data, task.id));
        }
        let (_, words) = terms(&link.focus).ok()?;
        if !words.is_empty() {
            let Some((_, matches)) = rank(&fields, &words) else {
                warnings.push(format!("#{}: запрос «{}» больше не находит фрагмент. Проверьте источник и подключение документов.", link.id, link.focus));
                return None;
            };
            if let Some(hit) = matches
                .into_iter()
                .find(|m| m.source != "subject" || filter.is_some())
            {
                return Some(hit);
            }
            // A title-only match identifies the task. Include its findings too.
        }
        let best = if let Some(kind) = filter {
            let first = fields.first();
            if first.is_none() {
                warnings.push(format!(
                    "#{}: нет данных в разделе «{}». Проверьте источник.",
                    link.id,
                    source_name(kind)
                ));
            }
            first
        } else {
            [
                "handoff",
                "result",
                "decision",
                "submission",
                "description",
                "comment",
                "attachment",
                "document",
                "progress",
                "workflow",
                "question",
                "journal",
            ]
            .into_iter()
            .find_map(|source| fields.iter().find(|f| f.source == source))
        };
        best.map(|f| Evidence {
            source: f.source,
            comment_id: f.comment_id,
            reference: f.reference.clone(),
            text: shorten(f.text.trim(), 600),
        })
    }

    /// One hop only. Explicit references cannot turn into an unbounded graph or
    /// duplicate the contents of another project, even in a cycle.
    pub(super) fn source_excerpts(
        &self,
        data: &TasksFile,
        id: u64,
        sources: &mut Sources,
        warnings: &mut Vec<String>,
    ) -> Vec<Evidence> {
        let mut out = vec![];
        let Some(book) = data.work.sources.get(&id) else {
            return out;
        };
        for link in &book.items {
            let Some(other) = find(data, link.id) else {
                warnings.push(format!(
                    "#{id}: закреплённый источник #{} недоступен",
                    link.id
                ));
                continue;
            };
            let mut parts = vec![];
            if !link.note.is_empty() {
                parts.push(link.note.clone());
            }
            parts.push(shorten(&other.subject, 180));
            if let Some(e) = self.source_passage(data, other, link, sources, warnings)
                && e.source != "subject"
            {
                let name = format!("{} {}", source_name(e.source), e.reference);
                parts.push(format!("{} — {}", name.trim(), e.text));
            }
            out.push(Evidence {
                source: "reference",
                comment_id: None,
                reference: format!("#{} [{}]", other.id, other.status),
                text: parts.join("\n"),
            });
        }
        out
    }
}

// Only link metadata is indexed, never another card's excerpts.
pub(super) fn references_for_search(data: &TasksFile, id: u64) -> impl Iterator<Item = Evidence> {
    list(data, id).items.into_iter().filter_map(|linked| {
        Some(Evidence {
            source: "reference",
            comment_id: None,
            reference: format!("#{}", linked.link.id),
            text: format!(
                "{}\n{}\n{}",
                linked.subject?, linked.link.note, linked.link.focus
            ),
        })
    })
}
