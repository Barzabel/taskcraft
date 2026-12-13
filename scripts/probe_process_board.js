// Run with playwright-cli run-code --filename against an empty, isolated project named probe.
async (page) => {
  const project = "probe";
  const api = page.url().split("/").slice(0,3).join("/") + "/api/processes?project=" + project;
  const overview = async () => (await page.request.get(api)).json();
  const initial = await overview();
  if (!page.url().startsWith("http://127.0.0.1:") || initial.project !== project ||
      initial.tasks.length || initial.templates.length)
    throw Error("The browser probe requires an empty local probe project");

  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.getByRole("button", {name:"Процессы",exact:true}).click();
  const dialog = page.locator("#process-dialog");
  const click = name => dialog.getByRole("button",{name,exact:true}).click();
  const label = name => dialog.getByLabel(name,{exact:true});
  const visible = text => dialog.getByText(text,{exact:true}).first().waitFor();
  await click("Шаблоны");
  await label("Название процесса").fill("Выпуск памятки");
  await label("Название шага").fill("Сверстать памятку");
  await label("Исполнитель").fill("Редактор");
  await click("Сохранить шаблон");
  await click("Создать задачи");
  await page.waitForFunction(async () => (await (await fetch("/api/processes?project=probe")).json()).tasks.length === 2);
  await click("Подзадачи");
  await visible("Подзадачи · 0 из 1 готовы");
  await click("Решения");
  await label("Кому").fill("Анна");
  await label("Вопрос").fill("Выбираем короткий заголовок?");
  await click("Отправить вопрос");
  await label("Ваше имя").fill("Анна");
  await label("Ответ").fill("Да");
  await click("Ответить");
  await visible("Да");
  await click("Правила");
  await label("Название").fill("Публикация");
  await dialog.getByRole("combobox",{name:"Когда",exact:true}).selectOption("approval");
  if (await label("Первый срок").isVisible()) throw Error("Inactive calendar field is visible");
  await click("Создать правило");
  await visible("Публикация");
  await click("Приёмка");
  await label("Автор").fill("Редактор");
  await label("Что сделано или изменилось").fill("Черновик");
  await click("Сдать на приёмку");
  await visible("Версия 1");
  await label("Ревьюер").fill("Анна");
  await dialog.getByRole("combobox",{name:"Решение",exact:true}).selectOption("no");
  await label("Комментарий (обязателен при возврате)").fill("Уточнить заголовок");
  await click("Записать решение");
  await visible("Уточнить заголовок");
  await label("Автор").fill("Редактор");
  await label("Что сделано или изменилось").fill("Исправила заголовок");
  await click("Сдать на приёмку");
  await visible("Версия 2");
  await label("Ревьюер").fill("Анна");
  await click("Записать решение");
  await page.waitForFunction(async () => (await (await fetch("/api/processes?project=probe")).json()).runs.length === 2);
  await page.setViewportSize({width:390,height:844});
  await click("Отчёт");
  await visible("Использование процессов");
  const metrics=(await overview()).report.usage;
  if (metrics.asked!==1 || metrics.answered!==1 || metrics.accepted!==1 || metrics.submitted!==2 ||
      metrics.approval_runs!==1 || metrics.manual_runs!==1 || metrics.children_now!==2)
    throw Error("Unexpected report " + JSON.stringify(metrics));
  const size=await dialog.boundingBox();
  if (!size || size.width>390) throw Error("Dialog overflows mobile viewport");
  await click("Закрыть");
  if (errors.length) throw Error(errors.join(", "));
  return "Process board OK: decisions, templates, tree, versions, event rule, report, mobile";
}
