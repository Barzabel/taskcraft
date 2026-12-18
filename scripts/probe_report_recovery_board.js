// Playwright MCP. Open the disposable project served by probe_report_recovery.py --board PORT.
async (page) => {
  const url = new URL(page.url());
  const project = "coordination-probe";
  if (url.hostname !== "127.0.0.1" || url.searchParams.get("project") !== project)
    throw Error("Open the disposable recovery project first");
  const ctx = await page.context().browser().newContext();
  try {
    const p = await ctx.newPage();
    p.setDefaultTimeout(6000);
    const errors = [];
    p.on("pageerror", e => errors.push(e.message));
    const check = (ok, message) => { if (!ok) throw Error(message); };
    await p.goto(url.origin + "/?project=" + project);
    const action = p.locator('#attention [data-key="report:1"]');
    await action.focus();
    await p.keyboard.press("Enter");
    const drawer = p.locator("#drawer-body");
    const preview = drawer.locator(".report-preview");
    await preview.waitFor();
    check(await preview.evaluate(el => el === document.activeElement), "No keyboard focus");
    check((await preview.locator("code").textContent()) ===
      "taskcraft-cli agent recover-report coordination-probe --manager MANAGER --id 1 --attempt 1 --event-id runner-1",
    "Incorrect preview command");
    check(!await drawer.locator('select[aria-label^="Статус задачи"]').count(), "Editable pending card");
    await drawer.locator(".team-history summary").click();
    await drawer.locator(".team-attempt").waitFor();
    check(!(await drawer.innerText()).includes("PRIVATE_"), "Unreviewed text is visible");

    const widths = [1320, 780, 390, 320];
    async function checkLayout() {
      for (const width of widths) {
        await p.setViewportSize({width, height: 780});
        check(await drawer.evaluate(el => el.scrollWidth <= el.clientWidth + 1), "Overflow at " + width);
      }
    }
    await checkLayout();
    for (const id of [2, 7]) {
      await p.goto(url.origin + "/?project=" + project + "&task=" + id);
      await drawer.locator(".team-history summary").click();
      const decision = drawer.locator(".report-decision");
      await decision.waitFor();
      const text = await decision.innerText();
      check(text.includes("lead"), "No reviewer");
      check(id === 2 ? text.includes('PRIVATE_RELAY_ANSWER <img') && text.includes("Проверки") &&
        text.includes("Риски") : !text.includes("PRIVATE_"), "Incorrect disclosure");
      check(!await decision.locator("img,script").count(), "Report markup became HTML");
      check(!await drawer.locator(".report-preview").count(), "Obsolete preview");
      await checkLayout();
    }
    await p.goto(url.origin + "/?project=" + project);
    const expired = p.locator('#attention [data-key^="call:"]');
    await expired.waitFor();
    const id = (await expired.getAttribute("data-key")).split(":")[1];
    check(!await p.locator('#attention [data-key="recover:' + id + '"]').count(), "Concurrent requeue offered");
    await expired.focus();
    await p.keyboard.press("Enter");
    await preview.waitFor();
    check(await preview.evaluate(el => el === document.activeElement), "Call focus");
    const command = "taskcraft-cli agent recover-runs " + project + " --id " + id;
    check(await preview.locator("code").textContent() === command, "Wrong recovery command");
    check(!await drawer.locator(".team-recovery, select[aria-label^='Статус задачи']").count(), "Unprotected call");
    await checkLayout();
    await p.goto(url.origin + "/?project=" + project + "&view=team");
    const row = p.locator("article").filter({has:p.locator('[data-team-id="' + id + '"]')});
    await row.locator(".team-restart summary").click();
    check(await row.locator("code").textContent() === command, "Team offers a restart");
    check(!(await row.innerText()).includes("--apply"), "Wrong resume advice");
    for (const [task, original] of [[id, command], [1,
      "taskcraft-cli agent recover-report " + project + " --manager MANAGER --id 1 --attempt 1 --event-id runner-1"]]) {
      await p.goto(url.origin + "/?project=" + encodeURIComponent("Test R&D") + "&task=" + task);
      await preview.waitFor();
      check(await preview.locator("code").textContent() === original.replace(project, "PROJECT"),
            "Unsafe project name in recovery command");
    }
    check(!errors.length, errors.join(", "));
    return "Report recovery board OK. Keyboard, pending, confirmed, discarded, expired call, untrusted text and four widths.";
  } finally { await ctx.close(); }
}
