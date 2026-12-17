// Playwright MCP, local test data. Create projects alpha and Пример.
// Give Пример a completed #1 assigned to maria. In alpha make #2 depend on #1.
// No writes or shared profile changes.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== "127.0.0.1") throw Error("Use a local test server");
  const ctx = await page.context().browser().newContext();
  const p = await ctx.newPage();
  p.setDefaultTimeout(5000);
  const errors = [];
  p.on("pageerror", e => errors.push(e.message));
  p.on("request", r => {
    if (r.method() !== "GET") errors.push(r.method() + " request on navigation");
  });
  const selected = name => p.waitForFunction(
    value => document.querySelector("#selector-name")?.textContent === value, name,
  );
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const path = (project, view) => origin + "/?project=" + encodeURIComponent(project)
    + (view ? "&view=" + view : "");
  const address = (project, view) => p.waitForURL(path(project, view));
  const open = async (project, view) => {
    await p.goto(path(project, view));
    await selected(project);
  };
  const saved = () => p.evaluate(() => localStorage.getItem("taskcraft.ui.project"));
  const summary = p.locator("#brief .brief-task").first();
  try {
    await open("Пример", "brief");
    await summary.waitFor();
    check(await saved() === null, "A shared link changed the default project");
    await summary.click();
    await p.locator("#drawer-root").waitFor();
    await address("Пример", "team");
    await p.keyboard.press("Escape");
    await p.locator("#selector-btn").click();
    await p.locator("#selector-list [role=option]").filter({ hasText: "alpha" }).click();
    await address("alpha");
    check(await saved() === "alpha", "Manual switch was not saved");

    const drawer = p.locator("#drawer-root");
    const direct = path("Пример") + "&task=1";
    await p.goto(direct);
    await drawer.waitFor();
    await p.locator("#comment-input-1").waitFor();
    check(await saved() === "alpha" && p.url() === direct, "Task link changed default or address");
    check(!await p.locator("#banner").isVisible(), "Unexpected task warning");
    await p.reload();
    await drawer.waitFor();
    check(p.url() === direct && !await p.locator(".is-target").count(), "Task reload targeted a comment");
    await p.keyboard.press("Escape");
    await address("Пример");
    await p.locator(".card-subject").first().click();
    await p.waitForURL(direct);
    await p.keyboard.press("Escape");
    await address("Пример");

    const parent = path("alpha") + "&task=2";
    await p.goto(parent);
    await drawer.waitFor();
    const stackLength = await p.evaluate(() => history.length);
    await drawer.locator(".chip-link").filter({ hasText: /^#1$/ }).click();
    await p.waitForURL(path("alpha") + "&task=1");
    await p.keyboard.press("Escape");
    await p.waitForURL(parent);
    await p.keyboard.press("Escape");
    await address("alpha");
    check(stackLength === await p.evaluate(() => history.length), "Task navigation added history entries");

    for (const query of ["project=missing&task=1", "task=1", "project=alpha&task=9999",
                         "project=alpha&task=0", "project=alpha&task=1&task=2",
                         "project=alpha&project=other&task=1", "project=alpha&task=9007199254740992",
                         "project=alpha&task=1&comment=", "project=alpha&task=1&comment=1&comment=2"]) {
      await p.goto(origin + "/?" + query);
      await p.locator("#banner").waitFor();
      check(!await drawer.isVisible(), "Invalid link opened a task: " + query);
      check(await saved() === "alpha", "Invalid link changed the selected project");
    }

    await open("Пример", "team");
    await p.locator("#team").waitFor();
    check(await saved() === "alpha", "Explicit URL overwrote a saved project");
    const length = await p.evaluate(() => history.length);
    await p.locator("#team-brief").click();
    await summary.waitFor();
    await address("Пример", "brief");
    await p.reload();
    await summary.waitFor();
    await p.locator("#brief-close").click();
    await address("Пример", "team");
    await p.locator("#board-nav").click();
    await address("Пример");
    check(length === await p.evaluate(() => history.length), "Polling and tabs must not add history");
    await p.locator("#search-nav").click();
    await p.locator("#find-query").fill("Личный запрос");
    await address("Пример", "search");
    await p.reload();
    await p.locator("#knowledge").waitFor();
    await p.locator("#find-filters option[value=maria]").waitFor({ state: "attached" });
    check(await p.locator("#find-query").inputValue() === "", "Shared a search term");
    await p.locator("#project-page-btn").click();
    await address("Пример", "project");
    await p.reload();
    await p.locator("#project-page").waitFor();

    await open("Пример", "unknown");
    await address("Пример");
    check(await p.locator("#board-nav").getAttribute("aria-current") === "page", "Unknown section");
    await p.goto(path("missing-project", "brief"));
    await selected("alpha");
    await address("alpha");
    check(await p.locator("#banner").isVisible() && !await p.locator("#brief").isVisible(),
      "Bad link should warn and avoid opening another summary");
    await p.goto(origin + "/");
    await selected("alpha");
    check(!await p.locator("#banner").isVisible(), "Unexpected warning on normal navigation");
    if (errors.length) throw Error(errors.join(", "));
    return "Project and task links, reload, invalid targets, view restoration and preferences OK";
  } finally { await ctx.close(); }
}
