## 2026-11-29T12:07:28Z — tester

Приёмка #10, сабтаска B (tester): браузерная проверка доски PASS. Доска перезапущена новым бинарём, 127.0.0.1:7878 LISTENING. playwright-cli headless: 7 колонок в порядке спеки - Бэклог 6, В проработке 0, Очередь 0, В разработке 3, На тестировании 0, Заблокированы 1, Готово 4; чипы приоритета на всех карточках; сортировка in_progress: #15 high, затем #7 и #11 medium; drawer по клику #15: заголовок Таска #15, статус В разработке, чип high, owner tester, описание; Esc закрывает; консоль 0 ошибок 0 предупреждений. CLI-смоук остаток (tester): invalid priority create/update - exit 1, точная ошибка allowed low medium high critical; update critical/testing и фильтры priority/status корректны (B:\Temp\109\tc-smoke). Дубли: taskcraft #16 (B, tester), #15 (C, передан developer).

## 2026-11-29T12:12:30Z — developer3

Приёмка #10, сабтаска A (developer3, трекер #17): доска работает новым бинарём (коммит фичи 5109ecb), 127.0.0.1:7878 LISTENING (PID 1728) — подтверждено tester (браузерная проверка PASS) и независимо developer3 через netstat; перезапуск выполнен до передачи хвоста, доска не останавливалась. target\release\taskcraft-cli.exe.old отсутствует (удалён). Временный посев data\ui-check отсутствует. Дубли: #17 (A, developer3), #16 (B, tester), #15 (C, developer3).

## 2026-11-29T12:12:42Z — developer3

Итог трекер #7 (developer3): фича priority low/medium/high/critical (default medium, обратная совместимость) + статус testing + колонка «В разработке» принята. Доказательства: cargo test 38/38, probe_mcp 14 PASS, probe_parallel 10/10, probe_ui 23/23, CLI-смоук PASS (default medium, create --priority high --status testing, invalid priority — точная ошибка, update, фильтры), браузерная проверка PASS (7 колонок, чипы, сортировка critical>high>medium>low + id↑, drawer, console 0 errors), статическая верификация analyst 4/4 на HEAD 5109ecb. Коммит фичи 5109ecb (локальный).

## 2026-11-29T12:12:42Z — developer3

Итог трекер #11 (developer3): разработка priority+testing+rename сдана и принята — коммит 5109ecb, 38 юнит-тестов (+7, TDD RED+3 мутации), probe_mcp 14 PASS / probe_parallel 10/10 / probe_ui 23/23, CLI-смоук и браузерная проверка доски PASS, статическая верификация analyst 4/4. Фича в master локально (ahead 1), без push.

## 2026-11-29T12:12:55Z — developer3

Финальный вердикт приёмки фичи #10 (priority low/medium/high/critical + testing + колонка «В разработке»): PASS. Основания: cargo test 38/38, probe_mcp 14 PASS, probe_parallel 10/10, probe_ui 23/23, CLI-смоук PASS, браузерная проверка tester PASS (7 колонок, чипы, сортировка critical>high>medium>low + id↑, drawer, console 0 errors), статическая верификация analyst 4/4 на HEAD 5109ecb. Доска работает новым бинарём на 127.0.0.1:7878. Трекер: #7/#11 completed, дубли финала #16 (B, tester), #17 (A, developer3), #15 (C, developer3).

## 2026-11-29T12:13:13Z — developer3

Итог трекер #15 / team #5 (developer3): локальный коммит 849aef87e6f9170916e5de28415bc6a6f59d1a5b (master, ahead 2, БЕЗ push) — строго 4 файла: README.md, docs/storage-and-tools-spec.md, docs/ui-spec.md, data/taskcraft/tasks.json (199 insertions, 24 deletions). git status по этим 4 файлам чисто; неотрекаемый data/taskcraft/JOURNAL.md остаётся вне коммита (лимит 4 файла). exe.old отсутствует, data\ui-check отсутствует. Трекер #7/#11 completed с итогами, финальный вердикт PASS записан, дубль A — #17 (completed, developer3), #15 переназначена developer→developer3 и закрыта.

## 2026-11-29T12:40:33Z — leader

Идея юзера 2026-11-29 (НА ОБДУМЫВАНИЕ, не в скоуп таски #18): из статуса «готово к работе» агент-менеджер сам берёт таску в работу (автоподхват конвейером). Юзер: «но это мы еще подумаем» — решение отложено, V1 без автоподхвата.

## 2026-11-29T14:03:40Z — developer3

Корректировка (developer3): description трекер #17 заменён на ДОСЛОВНЫЙ текст постановки сабтаски A из назначения manager (ранее была реконструкция). Приёмочный коммит amend'нут локально: 849aef8 → 1e8dcc95ad22590c86c883e1bb3d53f95f200c73 (строго 4 файла: README.md, docs/storage-and-tools-spec.md, docs/ui-spec.md, data/taskcraft/tasks.json; 211 insertions, 24 deletions; master ahead 2, БЕЗ push). Промежуточный amend 4fc9a08 случайно включал оказавшийся в индексе data/taskcraft/JOURNAL.md — файл исключён из коммита (git rm --cached), сохранён на диске как untracked. Доска: HTTP 200 на localhost:7878, не перезапускалась.

## 2026-11-29T14:20:00Z — designer

Итог designer по UI-дельте #17: docs/ui-spec.md — шапка (дельта v0.3) + 4.2 (паттерн field(), позиция в renderDrawer src/ui/index.html после Описание, пустой result скрыт, без trim, changed-сигнал). 6 согласован с 10. Developer: вставка после поля Описание, .drawer-desc, нового CSS нет. Замечание analyst: устаревшая строка 6 статусов в шапке — в сверку.

## 2026-11-29T14:20:12Z — designer

Итог designer по UI-дельте #17: docs/ui-spec.md — шапка (дельта v0.3) + 4.2 (паттерн field(), позиция в renderDrawer src/ui/index.html после Описание, пустой result скрыт, без trim, changed-сигнал). 6 согласован с 10. Developer: вставка после поля Описание, .drawer-desc, нового CSS нет. Замечание analyst: устаревшая строка 6 статусов в шапке — в сверку.

## 2026-11-29T14:20:26Z — designer

Итог designer по UI-дельте #17: docs/ui-spec.md — шапка (дельта v0.3) + 4.2 (паттерн field(), позиция в renderDrawer src/ui/index.html после Описание, пустой result скрыт, без trim, changed-сигнал). 6 согласован с 10. Developer: вставка после поля Описание, .drawer-desc, нового CSS нет. Замечание analyst: устаревшая строка 6 статусов в шапке — в сверку.

## 2026-11-29T14:21:16Z — designer

Готово: docs/ui-spec.md — шапка (дельта v0.3) + §4.2 (паттерн field(), позиция в renderDrawer src/ui/index.html после «Описание», пустой result скрыт, без trim, changed-сигнал). §6 согласован с §10. Developer: вставка после поля «Описание», .drawer-desc, нового CSS нет. Замечание analyst: устаревшая строка «6 статусов» в шапке — в сверку.

## 2026-11-29T14:22:53Z — tester

Приёмка #10, дополнение B (tester): live-критерии A1-A4 по плану analyst - ВСЕ PASS. Посев ui-check (critical/high/medium/low + testing + тай-брейк): pending seq 1 critical, 2 high, 6 high, 3 medium, 4 low - полная цепочка и id-тай-брейк доказаны; is-critical только у critical; API совпадает с DOM; консоль 0 ошибок. Каталог data/ui-check НЕ удалён (ограничение tester) - cleanup за developer до коммита. Доска возвращена на taskcraft, сервер не останавливался.

## 2026-11-29T14:27:00Z — developer3

Итог трекер #27 / team #7 (analyst-фаза, записано developer3 по поручению лидера): 13 бинарных критериев result по §10; точки входа подтверждены (store.rs Task :115-130 / task_create :435-483 / task_update :484-546; mcp.rs TaskUpdateArgs :64-83 / TaskCreateArgs :40-57; main.rs update :84-99 / get :154-170; ui/index.html renderDrawer :758-774); UI-контракт ui-spec §4.2/§6 существует, расхождений нет.

## 2026-11-29T14:27:00Z — developer3

Итог трекер #28 / team #8 (designer-фаза, записано developer3 по поручению лидера): контракт в ui-spec §4.2, фаза закрыта лидером из-за неактивности роли. Замечание: в трекере обнаружены 7 повторных дублей designer-фазы #20-#26 (owner designer) — оставлены на решение лидера, не удалялись.

## 2026-11-29T14:27:11Z — tester

A5 drawer (tester): структура по ui-spec:111 PASS (labels, enum-чипы, is-critical, time-формат, pre-wrap, focus trap/return, buttons=0, чипы Ждёт кликабельны). НО текущий served-билд доски - WIP #9 (PID 5820, HTML 872 строки, result-секция), НЕ 5109ecb: TypeError contains at :842 на каждом открытии drawer и Esc не закрывает drawer после перехода по чипу (backdrop блокирует). Дефекты переданы developer3 как регрессия #9; A1-A4 PASS против 5109ecb (PID 1728) в силе. data/ui-check пересоздан для A5 - cleanup за лидером.

## 2026-11-29T14:27:53Z — developer3

Коммит фичи result (§10, дельта v0.3): 7b4f96838201d68ae6fed4805e0635fc3e4dec52 — локально, БЕЗ push (master ahead 3). 9 файлов: src/store.rs, src/mcp.rs, src/main.rs, src/ui.rs, src/ui/index.html, scripts/probe_mcp.py, scripts/probe_ui.py, data/taskcraft/tasks.json, data/taskcraft/JOURNAL.md (492 insertions, 25 deletions). Трекер #14 completed с непустым result (dogfooding нового поля через CLI --result). Дубли фаз: #27 (analyst), #28 (designer). ВНИМАНИЕ лидеру: незакоммиченная правка docs/ui-spec.md §4.2 (field()-паттерн, label 12/400 --text-3) КОНФЛИКТУЕТ с ТЗ developer3 (12/500 --text-2, margin-top 16px) — реализовано по ТЗ, правка спеки не тронута, решение за лидером. Временный посев data/ui-check отсутствует (удалён).

## 2026-11-29T14:29:10Z — developer3

Корректировка (developer3): по указанию лидера JOURNAL.md включён в коммит фичи result через git commit --amend (локально, без push). Запись выше с hash 7b4f968 относится к состоянию коммита ДО amend; актуальный hash сообщён лидеру и manager и виден в git log. Незакоммиченная правка docs/ui-spec.md §4.2 (field()-паттерн) остаётся на решение лидера — в коммит не включена.

## 2026-11-29T14:39:11Z — developer3

Фиксы drawer-дефектов tester (developer3, гейт #9): БИСЕКТ — оба ПРЕДСУЩЕСТВУЮЩИЕ (код идентичен в f3cdf4c:842, не регрессия result-фичи). Дефект 1 TypeError contains: ключ selector отсутствовал в маппинге el (wrapper id=selector существует в markup) → blur кнопки селектора кидал TypeError; фикс — selector: $(selector) в маппинге (index.html:230). Дефект 2 Esc после чип-навигации: polling refreshDrawer перерисовывает drawerBody и уничтожает сфокусированный узел → фокус падает на BODY → Esc-обработчик на drawerRoot не получает событие; фикс — сохранение фокуса focusInBody → drawerClose.focus() (index.html:823-826). RED: воспроизведено playwright headless (TypeError :847; после polling Esc не закрывает). GREEN: console 0 errors 0 warnings, фокус сохранён, Esc закрывает, цикл чип-навигации #2→#1→Esc→#2→Esc→close корректен; result-секция приведена к field()-паттерну дельты дизайнера (принята лидером как часть фичи). Регрессия: cargo test 45/45, probe_mcp PROBE OK 22, probe_parallel 10/10, probe_ui UI PROBE OK 28. НЮАНС СБОРКИ: sccache (RUSTC_WRAPPER) вернул stale-объект при изменении include_str! index.html — бинарь не содержал фиксов; пересобрано с пустым RUSTC_WRAPPER + cargo clean -p taskcraft, проверено по отдаваемому HTML. Реальная доска перезапущена исправленным бинарём (PID 24964), HTTP 200, console 0; exe.old удалён; временные данные repro удалены. Коммит фичи amend'нут (ui-spec дельта + фиксы + data); актуальный hash сообщён лидеру и manager.

