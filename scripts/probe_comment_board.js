// Playwright MCP. Dedicated local fixture only: alpha #1 has at least 105 comments
// (#1 "D1 FAIL <img src=x>", #105 "D1 PASS"), #2 is an editable destination.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== "127.0.0.1") throw Error("Use a local fixture");
  const ctx = await page.context().browser().newContext();
  const a = await ctx.newPage(), b = await ctx.newPage();
  const errors = [];
  for (const p of [a, b]) {
    p.setDefaultTimeout(9000);
    p.on("pageerror", e => errors.push(e.message));
  }
  const check = (v, msg) => { if (!v) throw Error(msg); };
  const path = origin + "/?project=alpha&task=1&comment=";
  const input = a.locator("#comment-input-1");
  const packet = a.locator(".team-review-packet");
  let loads = 0;
  a.on("request", req => { if (new URL(req.url()).pathname === "/api/review-packet") ++loads; });
  const nonce = "round-" + Date.now();
  try {
    await a.setViewportSize({ width: 390, height: 844 });
    await a.goto(path + "105");
    await a.locator('.is-target[data-comment="105"]').waitFor();
    await a.reload();
    await a.locator('.is-target[data-comment="105"]').waitFor();
    check(await a.locator(".comment img").count() === 0, "Unsafe markup");
    await b.goto(path + "1");
    await b.locator('.is-target[data-comment="1"]').waitFor();
    await packet.locator("summary").first().click();
    await packet.getByText("Исходный текст пакета").waitFor();
    check(!await packet.locator("img, script").count(), "Unsafe packet");
    await a.setViewportSize({ width: 320, height: 760 });
    check(await a.locator("#drawer-body").evaluate(el => el.scrollWidth <= el.clientWidth + 1), "Mobile overflow");
    await a.setViewportSize({ width: 390, height: 844 });
    await a.getByRole("button", { name: "Ответить на комментарий №1", exact: true }).click();
    await input.fill(nonce);
    await b.locator("#comment-input-1").fill("peer-" + nonce);
    await b.locator("#comment-input-1").press("Control+Enter");
    await b.getByText("peer-" + nonce, { exact: true }).waitFor();
    await a.getByText("peer-" + nonce, { exact: true }).waitFor();
    await packet.getByText(/Данные изменились/).waitFor();
    check(loads === 1 && !await packet.locator(".team-entry").count(), "Stale packet or automatic refresh");
    await packet.getByRole("button", { name: "Обновить пакет" }).click();
    await packet.getByText("Исходный текст пакета").waitFor();
    check(loads === 2, "Manual refresh");
    check(await input.inputValue() === nonce, "Lost draft");
    let dropped = false;
    await a.route("**/comments?*", async route => {
      if (route.request().method() === "POST" && !dropped) {
        dropped = true;
        await route.fetch();
        await route.abort();
      } else await route.continue();
    });
    await input.press("Control+Enter");
    await a.locator(".comment-form .form-error").waitFor();
    check(await input.inputValue() === nonce, "Lost retry");
    await input.press("Control+Enter");
    const sent = a.locator(".comment").filter({ has: a.getByText(nonce, { exact: true }) });
    await sent.locator(".comment-quote").click();
    check(a.url() === path + "1", "Quote target");
    await a.reload();
    await sent.waitFor();
    check(await sent.count() === 1, "Duplicate reply");
    await a.keyboard.press("Escape");
    await a.locator("#search-nav").click();
    await a.locator("#find-query").fill("D1 FAIL");
    await a.locator("#find-query").press("Enter");
    await a.locator('[data-comment-pick="1"][data-number="1"]').click();
    await a.getByText("Закрепить в задаче", { exact: true }).click();
    await a.locator("#source-target").selectOption("2");
    await a.locator(".source-preview").getByText(/Комментарий · №1/).waitFor();
    await a.locator("#source-submit").click();
    await a.locator(".source-row .hit-title").first().click();
    await a.locator('.is-target[data-comment="1"]').waitFor();
    await a.getByRole("button", { name: "Закрепить комментарий №1 в другой задаче", exact: true }).click();
    await a.locator("#source-target").selectOption("2");
    await a.locator("#source-submit").click();
    await a.getByText("Закреплено в #2", { exact: true }).waitFor();
    await a.goto(path + "9999999");
    await a.getByText("Комментарий №9999999 недоступен.").waitFor();
    await a.goto(origin + "/?project=no-such-project&task=1&comment=1");
    await a.locator("#banner").waitFor();
    check(!await a.locator("#drawer-root").isVisible(), "Cross-project fallback");
    check(!errors.length, errors.join(", "));
    return "Links, paging, drafts, retry, quotes, exact pins and fallback OK";
  } finally { await ctx.close(); }
}
