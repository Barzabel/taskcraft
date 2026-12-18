// Project workspace. All writes use the board's same-origin JSON routes.
window.TaskCraftProcesses = (() => {
  const tabs = {
    decisions: "Решения",
    templates: "Шаблоны",
    materials: "Приёмка",
    tree: "Подзадачи",
    rules: "Правила",
    report: "Отчёт",
  };
  const stages = {
    backlog: "Бэклог",
    refinement: "Проработка",
    pending: "Очередь",
    in_progress: "В работе",
    review: "Ревью",
    testing: "Тестирование",
    blocked: "Заблокировано",
    completed: "Готово",
  };
  let project,
    taskId,
    tab,
    data,
    inbox,
    generation = 0,
    dialog,
    main,
    error,
    target,
    inboxOnly = false,
    filter = "";
  function node(tag, attrs = {}, ...children) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) {
      if (k === "class") e.className = v;
      else if (k === "text") e.textContent = v;
      else if (v !== false && v != null)
        e.setAttribute(k, v === true ? "" : String(v));
    }
    e.append(...children.flat(Infinity).filter((x) => x != null));
    return e;
  }
  const title = (s) => node("h3", { text: s });
  const p = (s) => node("p", { text: s });
  const item = (...c) => node("section", { class: "process-item" }, ...c);
  const actions = (...c) => node("div", { class: "process-actions" }, ...c);
  const input = (value = "", type = "text") =>
    node("input", { class: "input", type, value });
  const label = (s, e) => node("label", {}, s, e);
  const area = (value = "") =>
    node("textarea", { class: "input", rows: 2 }, value);
  const when = (t) => new Date(t * 1000).toLocaleString("ru-RU");
  const duration = (s) =>
    s < 60
      ? s + " с"
      : s < 3600
        ? Math.round(s / 60) + " мин"
        : (s / 3600).toLocaleString("ru-RU", { maximumFractionDigits: 1 }) +
          " ч";
  const task = (n) => data.tasks.find((t) => t.id === Number(n));
  const taskName = (n) => (task(n) ? "#" + n + " " + task(n).subject : "#" + n);
  function select(options, value) {
    const e = node(
      "select",
      { class: "input" },
      options.map(([value, text]) => node("option", { value, text })),
    );
    if (value != null) e.value = value;
    return e;
  }
  const taskSelect = (initial, allowEmpty = false) =>
    select(
      [
        ...(allowEmpty ? [["", "Без родителя"]] : []),
        ...data.tasks.map((t) => [t.id, taskName(t.id)]),
      ],
      initial,
    );
  function button(text, fn) {
    const e = node("button", { type: "button", class: "btn btn-quiet", text });
    e.onclick = async () => {
      e.disabled = true;
      try {
        await fn();
      } catch (err) {
        message(err);
      } finally {
        e.disabled = false;
      }
    };
    return e;
  }
  function form(text, controls, fn) {
    const submit = node("button", { type: "submit", class: "btn", text });
    const f = node("form", {}, controls, actions(submit));
    f.onsubmit = async (ev) => {
      ev.preventDefault();
      submit.disabled = true;
      try {
        await fn();
      } catch (err) {
        message(err);
      } finally {
        submit.disabled = false;
      }
    };
    return f;
  }
  function message(err) {
    error.textContent = err.message;
    error.hidden = false;
  }
  async function json(url, body) {
    const r = await fetch(
      url,
      body
        ? {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(body),
          }
        : { cache: "no-store" },
    );
    const result = await r.json();
    if (!r.ok) throw Error(result.error || r.statusText);
    return result;
  }
  const endpoint = (p) => "/api/processes?project=" + encodeURIComponent(p);
  async function write(body, whichProject = project) {
    const before = generation;
    await json(endpoint(whichProject), body);
    document.dispatchEvent(new CustomEvent("taskcraft:process-change", { detail: whichProject }));
    if (before === generation && dialog.open) await load();
  }
  let actor = "";
  try {
    actor = localStorage.getItem("taskcraft.process.actor") || "";
  } catch {}
  function identity(initial = actor) {
    const a = input(initial);
    a.required = true;
    a.onchange = () => {
      actor = a.value.trim();
      try {
        localStorage.setItem("taskcraft.process.actor", actor);
      } catch {}
    };
    return a;
  }
  function forTask(render) {
    if (taskId != null && !task(taskId)) return main.append(p("Задача больше недоступна."));
    if (!data.tasks.length)
      return main.append(p("В проекте пока нет карточек."));
    if (taskId == null) taskId = data.tasks[0].id;
    const choice = taskSelect(taskId);
    choice.onchange = () => {
      target = null;
      taskId = Number(choice.value);
      draw();
    };
    main.append(label("Карточка", choice));
    render(task(taskId));
  }
  function decisions() {
    const search = input(filter, "search"),
      list = node("div");
    function question(d, source) {
      const value = d.choices.length
        ? select([["", "Выберите ответ"], ...d.choices.map((x) => [x, x])])
        : area();
      value.required = true;
      const who = identity(target ? target.recipient : actor);
      return [
        target ? title(d.question) : node("strong", { text: d.question }),
        p((target ? source + " · " + taskName(d.task) + " · " : "") +
          "для " + d.assignee + " · " + when(d.asked_at)),
        form(
          "Ответить",
          [label("Ваше имя", who), label("Ответ", value)],
          () => write({
            action: "answer",
            decision: d.id,
            actor: who.value.trim(),
            text: value.value,
          }, source),
        ),
      ];
    }
    function renderQueue() {
      list.replaceChildren();
      if (target) {
        const d = data.decisions.find((d) => d.id === target.decision && d.task === taskId &&
          !d.answer && !d.cancelled_at && task(d.task));
        list.append(d ? item(question(d, project)) : p("Вопрос закрыт или больше недоступен."));
        return;
      }
      if (!inbox) return list.append(p("Очередь решений временно недоступна."));
      if (inbox.unavailable.length)
        list.append(p("Не удалось загрузить проекты " + inbox.unavailable.join(", ")));
      if (!inbox.materials) list.append(p("Доступны только вопросы."));
      const recipient = filter.trim().toLowerCase();
      if (recipient && inbox.materials)
        list.append(p("По адресату показаны только вопросы."));
      const questions = inbox.open.filter(({ decision }) =>
        decision.assignee.toLowerCase().includes(recipient));
      const materials = recipient ? [] : inbox.materials || [];
      const groups = new Map();
      function group(row, id) {
        const key = JSON.stringify([row.project, id]);
        if (!groups.has(key))
          groups.set(key, item(title(row.project + " · #" + id + " " + row.subject)));
        return groups.get(key);
      }
      for (const row of questions)
        group(row, row.decision.task).append(...question(row.decision, row.project));
      for (const row of materials) {
        group(row, row.task).append(
          p("На приёмку · версия " + row.version + " · автор " + row.author + " · " + when(row.at)),
          node("a", {
            class: "team-link",
            href: "/?project=" + encodeURIComponent(row.project) + "&task=" + encodeURIComponent(row.task),
            target: "_blank",
            rel: "noopener noreferrer",
            text: "Открыть карточку",
          }),
        );
      }
      list.append(p("Карточек " + groups.size + " · действий " + (questions.length + materials.length)),
        ...groups.values());
      if (!groups.size && !inbox.unavailable.length)
        list.append(p(recipient ? "Открытых вопросов по этому фильтру нет." : "Нет открытых решений."));
    }
    if (target) {
      main.append(list);
      renderQueue();
      return;
    }
    search.oninput = () => {
      filter = search.value;
      renderQueue();
    };
    main.append(
      title("Решения по всем проектам"),
      label("Адресат", search),
      list,
    );
    renderQueue();
    if (inboxOnly) return;
    if (!data)
      return main.append(p("Процессы текущего проекта недоступны. Запросить решение пока нельзя."));
    forTask((t) => {
      const who = input(),
        question = area(),
        choices = area();
      who.required = question.required = true;
      main.append(
        item(
          title("Запросить решение"),
          form(
            "Отправить вопрос",
            [
              label("Кому", who),
              label("Вопрос", question),
              label(
                "Варианты ответа, по одному в строке. Оставьте пустым для свободного ответа.",
                choices,
              ),
            ],
            () =>
              write({
                action: "ask",
                task: t.id,
                assignee: who.value,
                question: question.value,
                choices: choices.value
                  .split(/\r?\n/)
                  .map((x) => x.trim())
                  .filter(Boolean),
              }),
          ),
        ),
      );
      for (const d of data.decisions
        .filter((d) => d.task === t.id && d.answer)
        .reverse())
        main.append(
          item(
            title(d.question),
            p(d.answer.text),
            p([d.answer.actor, d.answer.channel === "telegram" ? "Telegram" :
              d.answer.channel === "slack" ? "Slack" : "Доска", when(d.answer.at)].join(" · ")),
          ),
        );
    });
  }
  function templates() {
    for (const tpl of data.templates) {
      const key = crypto.randomUUID();
      main.append(
        item(
          title(tpl.name),
          node(
            "ol",
            {},
            tpl.steps.map((s) =>
              node("li", {}, s.subject + (s.owner ? " · " + s.owner : "")),
            ),
          ),
          button("Создать задачи", () =>
            write({ action: "launch", template: tpl.id, request_id: key }),
          ),
        ),
      );
    }
    const name = input();
    name.required = true;
    const rows = node("div"),
      fields = [];
    function add(s = { subject: "", expected: "", owner: "", after: [] }) {
      const sub = input(s.subject),
        owner = input(s.owner),
        expected = area(s.expected),
        after = input(s.after.join(","));
      sub.required = true;
      fields.push({ sub, owner, expected, after });
      rows.append(
        node(
          "fieldset",
          { class: "process-step" },
          node("legend", {}, "Шаг " + fields.length),
          label("Название шага", sub),
          label("Исполнитель", owner),
          label("Критерий готовности", expected),
          label("Номера предыдущих шагов, от которых зависит этот", after),
        ),
      );
    }
    add();
    const tools = actions(
      button("Добавить шаг", () => add()),
      button("Убрать последний", () => {
        if (fields.length > 1) {
          fields.pop();
          rows.lastChild.remove();
        }
      }),
    );
    if (data.templates.length) {
      const chosen = select(data.templates.map((t) => [t.id, t.name]));
      tools.append(
        label("Шаги из шаблона", chosen),
        button("Вставить шаги", () => {
          if (
            fields.length === 1 &&
            Object.values(fields[0]).every((e) => !e.value.trim())
          ) {
            fields.pop();
            rows.replaceChildren();
          }
          const offset = fields.length;
          for (const s of data.templates.find((t) => t.id === chosen.value)
            .steps)
            add({ ...s, after: s.after.map((n) => n + offset) });
        }),
      );
    }
    main.append(
      item(
        title("Новый шаблон"),
        form(
          "Сохранить шаблон",
          [label("Название процесса", name), rows, tools],
          () =>
            write({
              action: "create_template",
              name: name.value,
              steps: fields.map((s) => ({
                subject: s.sub.value,
                owner: s.owner.value,
                expected: s.expected.value,
                after: s.after.value.trim()
                  ? s.after.value.split(",").map((x) => Number(x.trim()))
                  : [],
              })),
            }),
        ),
      ),
    );
  }
  function materials() {
    forTask((t) => {
      const rounds = data.submissions.filter((s) => s.task === t.id);
      if (target && rounds.at(-1)?.version !== target.version) {
        main.append(p("Версия на доске устарела."), button("Открыть текущие материалы", () => { target = null; draw(); }));
        return;
      }
      function version(s) {
        const box = item(
          title("Версия " + s.version),
          p(s.summary),
          p(s.author + " · " + when(s.at)),
        );
        for (const f of s.files) {
          const href =
            "/attachments/" +
            t.id +
            "/" +
            encodeURIComponent(f.file.split("/").pop()) +
            "?project=" +
            encodeURIComponent(project);
          const link = node(
            "a",
            { href, target: "_blank", rel: "noopener" },
            f.caption || f.file,
          );
          if (f.kind === "image" || f.kind === "screenshot")
            link.prepend(
              node("img", {
                src: href,
                alt: f.caption || f.file,
                loading: "lazy",
              }),
            );
          box.append(link);
        }
        if (s.verdict)
          box.append(
            p(
              (s.verdict.accepted ? "Принято" : "Возвращено") +
                " · " +
                s.verdict.actor +
                " · " +
                when(s.verdict.at),
            ),
            p(s.verdict.note),
          );
        return box;
      }
      if (rounds.length) {
        const last = rounds.at(-1),
          comparison = node("div", { class: "process-pair" });
        const previous = select(
          rounds.slice(0, -1).map((s) => [s.version, "Версия " + s.version]),
          rounds.at(-2)?.version,
        );
        const compare = () => {
          const older = rounds.find(
            (s) => s.version === Number(previous.value),
          );
          comparison.replaceChildren(
            ...(older ? [version(older)] : []),
            version(last),
          );
        };
        if (rounds.length > 1) {
          previous.onchange = compare;
          main.append(label("Сравнить с текущей версией", previous));
        }
        compare();
        main.append(comparison);
        if (!last.verdict) {
          const who = identity(),
            note = area(),
            verdict = select([
              ["yes", "Принять"],
              ["no", "Вернуть на доработку"],
            ]);
          main.append(
            form(
              "Записать решение",
              [
                label("Ревьюер", who),
                label("Решение", verdict),
                label("Комментарий (обязателен при возврате)", note),
              ],
              () =>
                write({
                  action: "judge",
                  task: t.id,
                  version: last.version,
                  accepted: verdict.value === "yes",
                  actor: who.value,
                  note: note.value,
                }),
            ),
          );
        }
      }
      if (target || t.status === "completed") return;
      const who = identity(),
        summary = area();
      summary.required = true;
      const checks = t.attachments.map((f) => [
        f,
        node("input", { type: "checkbox" }),
      ]);
      main.append(
        item(
          title("Сдать версию"),
          form(
            "Сдать на приёмку",
            [
              label("Автор", who),
              label("Что сделано или изменилось", summary),
              ...checks.map(([f, e]) =>
                node("label", {}, e, f.caption || f.file),
              ),
            ],
            () =>
              write({
                action: "submit",
                task: t.id,
                author: who.value,
                summary: summary.value,
                previous: rounds.at(-1)?.version || 0,
                files: checks.filter(([, e]) => e.checked).map(([f]) => f.file),
              }),
          ),
        ),
      );
    });
  }
  function tree() {
    forTask((t) => {
      const parent = taskSelect(data.parents[t.id] || "", true);
      main.append(
        form(
          "Сохранить родителя",
          [label("Родительская карточка", parent)],
          () =>
            write({
              action: "parent",
              task: t.id,
              parent: parent.value ? Number(parent.value) : null,
            }),
        ),
      );
      const children = new Map();
      for (const [child, p] of Object.entries(data.parents)) {
        if (task(child)) {
          if (!children.has(p)) children.set(p, []);
          children.get(p).push(task(child));
        }
      }
      const direct = children.get(t.id) || [];
      main.append(
        title(
          "Подзадачи · " +
            direct.filter((x) => x.status === "completed").length +
            " из " +
            direct.length +
            " готовы",
        ),
      );
      function branch(parent, seen) {
        return node(
          "ul",
          {},
          (children.get(parent) || [])
            .filter((c) => !seen.has(c.id))
            .map((c) => {
              const blockers = c.blocked_by.filter(
                (id) => task(id) && task(id).status !== "completed",
              );
              return node(
                "li",
                {},
                button(taskName(c.id), () => {
                  taskId = c.id;
                  draw();
                }),
                " · " +
                  stages[c.status] +
                  (c.owner ? " · " + c.owner : "") +
                  (blockers.length
                    ? " · ждёт " + blockers.map((n) => "#" + n).join(", ")
                    : ""),
                branch(c.id, new Set([...seen, c.id])),
              );
            }),
        );
      }
      main.append(branch(t.id, new Set([t.id])));
      const pick = taskSelect();
      main.append(
      form("Связать существующую", [label("Существующая карточка", pick)], () =>
          write({ action: "parent", task: Number(pick.value), parent: t.id }),
        ),
      );
    });
  }
  function rules() {
    for (const r of data.rules) {
      main.append(
        item(
          title(r.name),
          p(
            (r.enabled ? "Включено" : "Остановлено") +
              " · " +
              (r.trigger.type === "approval"
                ? "После приёмки " + taskName(r.trigger.task)
                : "По расписанию" + (r.next_at ? " · " + when(r.next_at) : "")),
          ),
          button(r.enabled ? "Приостановить" : "Включить", () =>
            write({ action: "toggle", rule: r.id, enabled: !r.enabled }),
          ),
        ),
      );
    }
    if (!data.templates.length)
      main.append(p("Для нового правила сначала сохраните шаблон."));
    else {
      const name = input(),
        tpl = select(data.templates.map((t) => [t.id, t.name])),
        type = select([
          ["calendar", "По времени"],
          ["approval", "Принята версия материалов"],
        ]);
      name.required = true;
      const dt = input("", "datetime-local"),
        freq = select([
          ["once", "Один раз"],
          ["daily", "Ежедневно"],
          ["weekly", "Еженедельно"],
          ["first_weekday", "Первый будний день месяца"],
        ]);
      const source = taskSelect();
      const calendar = node(
        "div",
        { class: "process-pair" },
        label("Первый срок", dt),
        label("Повтор", freq),
      );
      const event = label("Задача для приёмки", source);
      const change = () => {
        calendar.hidden = type.value !== "calendar";
        event.hidden = !calendar.hidden;
        dt.required = !calendar.hidden;
      };
      type.onchange = change;
      change();
      main.append(
        item(
          title("Новое правило"),
          form(
            "Создать правило",
            [
              label("Название", name),
              label("Создавать по шаблону", tpl),
              label("Когда", type),
              calendar,
              event,
            ],
            () =>
              write({
                action: "add_rule",
                name: name.value,
                template: tpl.value,
                trigger:
                  type.value === "approval"
                    ? { type: "approval", task: Number(source.value) }
                    : {
                        type: "calendar",
                        first_at: Math.floor(
                          new Date(dt.value).getTime() / 1000,
                        ),
                        frequency: freq.value,
                      },
              }),
          ),
        ),
      );
    }
    main.append(title("История запусков"));
    for (const r of [...data.runs].reverse())
      main.append(
        item(
          button(taskName(r.parent), () => {
            taskId = r.parent;
            tab = "tree";
            draw();
          }),
          p(when(r.at) + " · " + r.cause),
        ),
      );
  }
  function report() {
    const r = data.report;
    main.append(
      title("Последние 7 дней"),
      p(when(r.start) + " — " + when(r.end)),
    );
    if (r.observed_from)
      main.append(p("Наблюдения с " + when(r.observed_from)));
    const u = r.usage;
    main.append(
      title("Использование процессов"),
      p(
        `Вопросы за неделю: задано ${u.asked}, получено ответов ${u.answered}, через Slack ${u.slack_answers}, через Telegram ${u.telegram_answers || 0}.`,
      ),
      p(
        `Запуски шаблонов: вручную ${u.manual_runs}, по времени ${u.calendar_runs}, после приёмки ${u.approval_runs}.`,
      ),
      p(
        `Материалы: сдано версий ${u.submitted}, принято ${u.accepted}, возвращено ${r.material_returns}.`,
      ),
      p(
        `Дерево сейчас: родительских карточек ${u.parents_now}, подзадач ${u.children_now}.`,
      ),
    );
    main.append(
      p(
        "Завершений: " +
          r.completed +
          " · Возвраты по стадиям: " +
          r.workflow_returns +
          " · Возвраты материалов: " +
          r.material_returns,
      ),
      title("Суммарное время карточек по стадиям"),
    );
    for (const [s, t] of Object.entries(r.stage_seconds))
      main.append(p(stages[s] + " · " + duration(t)));
    main.append(
      title("Ожидание ответа"),
      p(
        duration(r.decision_wait_seconds) +
          " суммарно по вопросам; может пересекаться со временем стадии.",
      ),
      title("Самое долгое ожидание в очереди, блокировке и ревью"),
    );
    for (const [id, secs] of r.longest_wait)
      main.append(p(taskName(id) + " · " + duration(secs)));
  }
  function draw() {
    error.hidden = true;
    if (inboxOnly) {
      main.replaceChildren();
      decisions();
      return;
    }
    dialog.querySelector("nav").replaceChildren(
      ...Object.entries(tabs).map(([k, v]) => {
        const b = button(v, async () => {
          target = null;
          tab = k;
          if (tab === "decisions") return load();
          draw();
        });
        if (!data && k !== "decisions") b.disabled = true;
        b.setAttribute("aria-pressed", String(tab === k));
        if (tab === k) b.classList.add("btn-primary");
        return b;
      }),
    );
    main.replaceChildren();
    ({ decisions, templates, materials, tree, rules, report })[tab]();
  }
  async function load() {
    const id = ++generation;
    const globalQueue = tab === "decisions" && !target;
    try {
      // The shared inbox and the local task form can be unavailable independently.
      const values = await Promise.all([
        inboxOnly ? null : globalQueue ? json(endpoint(project)).catch(() => null) : json(endpoint(project)),
        globalQueue ? json("/api/decisions?materials=1").catch(() => null) : null,
      ]);
      if (id !== generation || !dialog.open) return;
      data = values[0];
      inbox = values[1];
      if (!data) tab = "decisions";
      draw();
    } catch (e) {
      if (id === generation) message(e);
    }
  }
  function open(proj, id, action = null, fromInbox = false) {
    project = proj;
    taskId = id;
    target = action;
    inboxOnly = fromInbox;
    filter = "";
    tab = action?.decision ? "decisions" : id ? "materials" : "decisions";
    dialog = document.getElementById("process-dialog");
    error = node("p", {
      id: "process-error",
      class: "form-error",
      role: "alert",
      hidden: true,
    });
    main = node("main", {}, p("Загрузка…"));
    dialog.replaceChildren(
      node(
        "header",
        {},
        node("h2", { id: "process-title", text: fromInbox ? "Входящие" : "Процессы · " + project }),
        actions(
          button("Обновить", load),
          button("Закрыть", () => dialog.close()),
        ),
      ),
      fromInbox ? null : node("nav", { "aria-label": "Разделы процессов" }),
      error,
      main,
    );
    if (!dialog.open) dialog.showModal();
    load();
  }
  return { open };
})();
