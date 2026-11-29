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

