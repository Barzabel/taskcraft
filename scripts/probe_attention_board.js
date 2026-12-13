// Run in Playwright on an isolated local board with one empty project called attention-probe.
async (page) => {
  const project = "attention-probe";
  const { origin, hostname } = new URL(page.url());
  const api = origin + "/api/";
  const tasksUrl = api + "tasks?project=" + project;
  const initial = await (await page.request.get(tasksUrl)).json();
  if (hostname !== "127.0.0.1" || initial.project !== project || initial.tasks.length ||
      await page.locator("#selector-name").textContent() !== project)
    throw Error("An empty local attention-probe project must be selected");

  async function post(url, data) {
    const reply = await page.request.post(url, { data });
    if (!reply.ok()) throw Error(await reply.text());
    return reply.json();
  }
  const process = (data) => post(api + "processes?project=" + project, data);
  const create = (subject) => post(api + "tasks", { project, subject });
  const change = (id, status) => post(api + "tasks/" + id + "/status?project=" + project, { status });
  const card = await create("Проверить макет");
  const review = await create("Согласовать текст");
  const blocked = await create("Ожидание поставки");
  await change(review.id, "review");
  await change(blocked.id, "blocked");
  for (const [assignee, question] of [["Анна", "Какой вариант?"], ["Анна-Мария", "Когда отправлять?"]])
    await process({ action: "ask", task: card.id, assignee, question, choices: ["Первый", "Второй"] });
  const submit = (previous) => process({ action: "submit", task: card.id, previous, author: "Редактор", summary: "Макет " + (previous + 1), files: [] });
  await submit(0);
  await page.reload();
  const panel = page.locator("#attention");
  const rows = panel.locator(".attention-row");
  await panel.getByLabel("Вопросы для").selectOption("Анна");
  const question = rows.filter({ hasText: "Какой вариант?" });
  await question.waitFor();
  if (await rows.count() !== 3 || await rows.filter({ hasText: "Когда отправлять?" }).count() ||
      await rows.filter({ hasText: "Ожидание поставки" }).count()) throw Error("Recipient or task eligibility is incorrect");
  await page.reload();
  await question.click();
  const dialog = page.locator("#process-dialog");
  await dialog.getByRole("combobox", { name: /^Ответ/ }).selectOption("Первый");
  if (await dialog.getByLabel("Ваше имя").inputValue() !== "Анна") throw Error("Wrong recipient");
  await dialog.getByRole("button", { name: "Ответить", exact: true }).click();
  await dialog.getByText("Вопрос закрыт или больше недоступен.").waitFor();
  await dialog.getByRole("button", { name: "Закрыть" }).click();
  await question.waitFor({ state: "detached" });

  // Keep the board one poll behind the store while the user opens a submission.
  const pollUrl = tasksUrl + "&attention=1";
  const snapshot = await (await page.request.get(pollUrl)).json();
  await page.route(pollUrl, (route) => route.fulfill({ json: snapshot }));
  await submit(1);
  await rows.filter({ hasText: "Версия 1" }).click();
  await dialog.getByText("Версия на доске устарела.").waitFor();
  await page.unroute(pollUrl);
  await dialog.getByRole("button", { name: "Открыть текущие материалы" }).click();
  await dialog.getByText("Версия 2", { exact: true }).first().waitFor();
  await dialog.getByLabel("Ревьюер").fill("Анна");
  await dialog.getByRole("button", { name: "Записать решение" }).click();
  await dialog.getByText(/^Принято ·/).waitFor();
  await dialog.getByRole("button", { name: "Закрыть" }).click();
  await rows.filter({ hasText: "Материалы" }).waitFor({ state: "detached" });

  await page.setViewportSize({ width: 390, height: 844 });
  await rows.filter({ hasText: "Согласовать текст" }).click();
  if (!await page.locator("#review-approve").evaluate((b) => document.activeElement === b))
    throw Error("Review action did not receive focus");
  await page.locator("#review-approve").click();
  await page.locator("#review-approve").waitFor({ state: "detached" });
  await page.keyboard.press("Escape");
  await page.locator("#drawer-root").waitFor({ state: "hidden" });
  await panel.getByText("Действий пока нет").waitFor();
  if (await page.evaluate(() => document.documentElement.scrollWidth > innerWidth)) throw Error("Mobile overflow");
  // The team brief covers the whole project, including questions for a different recipient.
  await page.locator("#team-nav").click();
  await page.locator("#team-brief").click();
  const brief = page.locator("#brief-text");
  await page.locator("#brief-copy:enabled").waitFor();
  const text = await brief.innerText();
  if (!text.includes("Когда отправлять?") || !text.includes("Ожидание поставки") ||
      text.includes("Какой вариант?") || text.includes("ждёт решения"))
    throw Error("The project summary includes resolved work or lost an open issue");
  await page.locator("#brief-size").selectOption("2000");
  await page.locator("#brief-copy:enabled").waitFor();
  for (const width of [320, 390, 840, 1366]) {
    await page.setViewportSize({ width, height: 680 });
    if (await brief.evaluate((el) => el.scrollWidth > el.clientWidth + 1)) throw Error("Brief overflow");
  }
  await brief.getByRole("button", { name: /Открыть задачу .*Ожидание поставки/ }).click();
  await page.locator("#drawer-body .drawer-subject").filter({ hasText: "Ожидание поставки" }).waitFor();
  await page.keyboard.press("Escape");
  await page.locator("#team-brief:focus").waitFor();
  await page.locator("#board-nav").click();
  return "Attention OK: exact recipient, answer, superseded version, verdict, review, project brief and mobile";
}
