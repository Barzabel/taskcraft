// Run in Playwright on a board with at least one populated stage and one empty stage.
async (page) => {
  const stages = page.locator("#stage-nav button");
  const visible = page.locator("#board .col:visible");
  await page.setViewportSize({ width: 1366, height: 840 });
  await page.locator("#board-nav").click();
  await stages.first().waitFor();
  const counts = await stages.evaluateAll((buttons) =>
    buttons.map((b) => ({
      stage: b.dataset.status,
      count: Number(b.querySelector(".rail-count").textContent),
    })),
  );
  const populated = counts.filter((s) => s.count > 0);
  const empty = counts.find((s) => s.count === 0);
  if (!empty || !populated.length) throw Error("Use a partly populated board");

  const toggle = page.getByLabel("Пустые этапы");
  await toggle.uncheck();
  if (await visible.count() !== populated.length) throw Error("Empty stage shown by default");
  await toggle.check();
  if (await visible.count() !== counts.length) throw Error("Missing drop target in full board");
  await toggle.uncheck();
  await page.locator(`#stage-nav [data-status="${empty.stage}"]`).click();
  if (await visible.count() !== 1 || !await visible.locator(".lane-empty").isVisible())
    throw Error("Selecting an empty stage must show its empty state");

  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByLabel("Этап доски").selectOption(populated[0].stage);
  if (await visible.locator(".card").count() !== populated[0].count)
    throw Error("Mobile filter lost cards");
  const subject = visible.locator(".card-subject").first();
  await subject.click();
  await page.keyboard.press("Escape");
  if (!await subject.evaluate((b) => document.activeElement === b))
    throw Error("Closing task details lost keyboard focus");
  await page.getByLabel("Этап доски").selectOption("");
  if (await visible.count() !== populated.length) throw Error("Overview did not restore");
  if (await page.evaluate(() => document.documentElement.scrollWidth > innerWidth))
    throw Error("Horizontal overflow outside the board");
  return "Board views OK";
}
