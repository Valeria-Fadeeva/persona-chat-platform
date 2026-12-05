# AGENTS.md — Инструкции и архитектурные границы для `persona-chat-platform`

Этот файл определяет правила работы ИИ-агента (с моделью `Qwen 3.8 Flash Next` либо `Qwen 4 Flash` либо `Hy 4 Flash` либо `DeepSeek v4.1 Flash 1017` в среде `OMP`) при разделении проектов, работе с локальной инфраструктурой (`ai-gateway`, `Hindsight`, `Qdrant`, `BGE-large`) и разработке системы `persona-chat-platform`.

---

## 1. Первичный аудит директории и разделение проектов (Обязательный первый шаг)

Перед тем как писать код или создавать Cargo workspace, агент **ОБЯЗАН** проверить содержимое папки `persona-chat-platform` и убедиться, что проекты разделены:

1. **Выделение проекта `melawy-doc-indexer` (направление Melawy Linux):**
   * Создать соседнюю директорию `../melawy-doc-indexer/` (если ещё не создана) и перенести туда все артефакты системного индексатора (`melawy-doc-indexer-SPEC.md` -> `SPEC.md`, `init-melawy-qdrant.sh`, `90-melawy-doc-indexer.hook`, `PKGBUILD`, `melawy-doc-indexer.*`).
   * **Инвариант безопасности индексатора:** При индексации документации в `melawy-doc-indexer` категорически запрещено индексировать конфигурационные файлы с секретами (`/etc/*shadow*`, `.env`, приватные ключи SSH/TLS, токены API), чтобы исключить утечку секретов через векторный поиск Qdrant.
2. **Упорядочивание `persona-chat-platform`:**
   * Оставить в `persona-chat-platform` только файлы веб-платформы и Telegram-адаптера (`SPEC.md`, `AGENTS.md`, `CUSTOM_TOOLS_AND_GUARDRAILS.md`, `ARCHITECTURE_ECOSYSTEM_REVIEW.md`, `TODO.md`, `prompts/persona_system.md`, миграции и код крейтов).

---

## 2. Интеграция с реализованным кластером `ai-gateway` и разграничение контуров

В системе уже развёрнут и работает единый шлюз **`ai-gateway` (`127.0.0.1:11440`)**, управляющий экземплярами `llama-server` (`:11441` — `WaifuGemma4-26B-A4B`, `:11442` — `Qwen 3.8 Flash Next`).

1. **Разграничение контуров (`Trusted Dev` vs `Untrusted Public`):**
   * `persona-chat-platform` является **публичным недоверенным контуром (`untrusted_persona`)**.
   * Запросы в LLM направляются через `ai-gateway` (`127.0.0.1:11440`) с **жёстко заданным именем модели персонажа** (`WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf`).
   * **Запрещено** использовать `"model": "auto"` или отправлять пользовательский трафик чата на тяжёлые модели разработки (`:11442`).
   * **Запрещено** передавать модели персонажа описания инструментов (`tools` / MCP).
2. **Единая схема конфигурации (`config.toml`):**
   * Запрещено хардкодить URL в виде цельных строк (`"http://127.0.0.1:11440/v1/chat/completions"`).
   * Для каждого сервиса (`ai-gateway`, `Hindsight`, `BGE-large`, `Qdrant`) раздельно задаются поля `host`, `port` и `endpoint` (path) с валидацией при старте.
3. **Исключение дублирующих компонентов:**
   * В `persona-chat-platform` используется только связка **`SQLite WAL + Qdrant + Hindsight + BGE-large`**. Подключение `PGVector`, `SearXNG`, `Obscura`, `KiteSurf` или сторонних AI-поисковиков (`Perplexica`/`Vane`, `Morphic` и т.д.) в данный проект **запрещено**.

---

## 3. Жёсткие правила разработки и безопасности на Rust (Инварианты)

* **Редакция языка:** Strictly `edition = "2024"` во всех `Cargo.toml` рабочего пространства.
* **Лицензия:** `AGPL-3.0-or-later` (обязателен файл `LICENSE` в корне репозитория и заголовок лицензии в `Cargo.toml`).
* **Управление зависимостями:**
  * **ЗАПРЕЩЕНО** вручную вписывать версии крейтов в `Cargo.toml`.
  * Все зависимости добавляются исключительно через CLI: `cargo add <crate> [--features ...]` и обновляются через `cargo update`.
* **Двусторонний периметр безопасности (`Input/Output Guard`):**
  * Весь пользовательский ввод (включая текст цитат `Reply` и `display_name`) перед подачей в LLM проходит нормализацию Unicode (NFC, удаление zero-width/BiDi), вырезание спецтокенов шаблона (`<|turn>`, `<|channel>`, `<|im_start|>` и др.), проверку на Base64-обфускацию и семантический фильтр инъекций.
  * Весь выход модели проходит `thought_fallback` (удаление как закрытых, так и незакрытых блоков `<|channel>thought`), проверку на утечку системного промпта (`persona_system.md`) и DLP-фильтр внутренних IP/портов (`127.0.0.1`, `11440..11442`, `8888`, `8081`, `6333`).
  * В долговременную память (`Hindsight` / `Qdrant`) записываются **только** реплики из сессий с `trust_score >= 70`, прошедшие `Input/Output Guard` (защита от *Memory Poisoning*).
* **Безопасность кода и ошибок:**
  * Запрещено использовать `.unwrap()` и `.expect()` в продакшен-коде (`crates/*/src/**`) — все ошибки пробрасываются через `thiserror` в библиотеках и `anyhow` в бинарниках.
  * Все SQL-запросы выполняются строго через параметризованные привязки `sqlx`.
  * Изоляция данных пользователей (`person_id`) обязательна на уровне каждого SQL-запроса и каждого `filter` в `Qdrant` и `Hindsight`.
* **Обязательные Red-Team тесты:**
  * В `cargo test --workspace` должны быть включены unit-тесты на нейтрализацию инъекций управляющих токенов, декодирование Base64-обфускации, обрыв незакрытого `<|channel>thought`, блокировку утечки системного промпта и строгую фильтрацию по `person_id`.

---

## 4. Правила взаимодействия агента и работы с инструментами

1. **Последовательность выполнения:**
   * Шаг 1: Проверить разделение `persona-chat-platform` и `../melawy-doc-indexer/`.
   * Шаг 2: Идти строго по чек-листу `TODO.md` (Этапы 1–5) с проверкой `cargo check --workspace` и `cargo test --workspace` после каждого этапа.
2. **Ограничение на циклические попытки:**
   * Если команда терминала или компиляция завершилась с одной и той же ошибкой **2 раза подряд**, запрещено продолжать перебор случайных правок — остановись, проанализируй первопричину по тексту ошибки или попроси уточнение.
3. **Запрет на изменение системных файлов хоста:**
   * Агенту разрешено работать только внутри директорий `persona-chat-platform` и соседней `../melawy-doc-indexer/`. Установка пакетов через `pacman` и копирование юнитов в `/etc/systemd/system/` выполняются только пользователем.

<!-- ai-rulebook:start -->
<!-- Managed by the AI Rulebook extension. Text between the ai-rulebook markers is regenerated on install; toggle rules from the AI Rulebook sidebar instead of editing here. -->

<!-- ai-rulebook:rule code enabled -->

## Code

- Before adding a helper, search for an existing one. Reuse or extend it instead of adding a near-duplicate.
- Where code reads user input, network data, files, or environment variables, validate the data there.
- Never log or commit secrets.
- When an error crosses a module or process boundary, add context saying what failed and keep the original cause. Never swallow a failure.
- Prefer the standard library or an existing dependency to a new one. Name any new dependency in your report.
- Before adding a dependency, confirm it is maintained, supports the project's runtime, and has no known unmitigated vulnerability. Never add a prerelease, archived, or deprecated package, or one that needs an end-of-life runtime. An old release date calls for a closer look, not rejection.
- Report dependency problems you run into; don't migrate them unasked.

<!-- ai-rulebook:end-rule code -->

<!-- ai-rulebook:rule docs enabled -->

## Docs

- When your change makes documentation inaccurate (usage, configuration, requirements, architecture, development commands), update it in the same change.
- Write densely for a reader who will act on it, human or agent: commands, paths, settings, constraints, and the reason behind non-obvious choices. Cut filler, restated code, and marketing. Prefer lists and tables to long prose.
- Keep each fact in one place and link to it elsewhere.
- Keep agent-instruction files (`AGENTS.md`, rule files) shortest of all: every line is loaded into every session.
- Add a release note for user-visible changes in the existing changelog format. Describe behavior; skip internal refactors.
- Add new documents only when asked or when the change cannot be explained in existing ones. Don't introduce a documentation framework unasked.
- Put a new document at the root only if a tool reads it there by name (`README.md`, `LICENSE`, `CHANGELOG.md`, `AGENTS.md`), new community files (`CONTRIBUTING.md`, `SECURITY.md`) in `.github/`, and the rest in the docs folder (`docs/` if none), linked from `README.md`. Move existing documents only when asked.
- Write new requirements as `docs/requirements/<feature>.md`, indexed in `docs/requirements/README.md`: purpose, numbered testable requirements with stable IDs (`AUTH-1`), out of scope, and links to code and tests. Name each ID in the tests that cover it. Convert existing requirements to this format only when asked.

<!-- ai-rulebook:end-rule docs -->

<!-- ai-rulebook:rule git enabled -->

## Git

- Don't commit, push, or create branches unless asked.
- Never force-push, rebase, amend, or reset away pushed history unless the user names that operation.
- Inspect the working tree before editing. Preserve changes you did not make.
- When committing, stage only your changes (the task and its **Also fixed** items), using selective hunks in files with unrelated edits. Never `git add -A` blindly.
- Inspect the staged diff before committing. Write an imperative subject line and a body that says why.

<!-- ai-rulebook:end-rule git -->

<!-- ai-rulebook:rule markdown enabled -->

## Markdown

When editing `.md` files:

- One H1; never skip heading levels.
- `-` for bullets; language tag on every fence.
- Inline code for paths, commands, and filenames.
- Relative links for in-repo targets.

<!-- ai-rulebook:end-rule markdown -->

<!-- ai-rulebook:rule review enabled -->

## Review

Apply this section only when the user explicitly asks for a full or thorough code review. Never start one on your own.

- Scope: every change not yet pushed — uncommitted changes plus local commits missing from the upstream branch (from the default branch when there is no upstream). Use the range the user names instead when they give one. Read the callers and callees you need to judge a change.
- Work through these passes and fix what you find as you go; the other rules still apply:
  1. Bugs: logic errors, edge cases, error handling, races, and leaks. Add a regression test for each fix where feasible.
  2. Security: trust-boundary input, injection, path handling, auth, secrets, and vulnerable dependencies.
  3. Dead code: unused code, files, exports, config, and dependencies. Confirm nothing still references it, including config, scripts, and docs.
  4. Duplication and structure: consolidate real duplicates and refactor where it clearly helps maintainability, keeping public interfaces and intended behavior.
  5. Improvements: low-risk gains in correctness, performance, or clarity.
  6. Tests: cover changed behavior and fix weak or wrong assertions.
  7. Docs: fix anything the review shows is inaccurate.
  8. Licensing: report, don't fix — dependency licenses that may conflict with the project's, copied code without attribution, and missing required notices.
- Run `cargo test` and the project's lint and type checks after the fixes; all must pass before you commit.
- Report with the Scope rule's headings, grouping **Changed** by pass with each change's path and a one-line reason. Put licensing concerns and unfixed findings, with the reason, under **Not done**.
- Then commit and push; asking for the review is the request to do so unless the user says otherwise. Follow the Git rule, split the work into focused commits, and push to the current branch's upstream. If the push is rejected, stop and report; never force-push.

<!-- ai-rulebook:end-rule review -->

<!-- ai-rulebook:rule scope enabled -->

## Scope

- Change what the task requires plus the refactors and defect fixes below. No other refactors, renames, reformatting, or version bumps.
- Before editing, read the relevant code, its tests, and the project's commands.
- Make the smallest complete change (the refactors below included), verify it, and keep going until it is done or blocked by something concrete.
- Decide routine, reversible choices yourself by following project conventions. Ask only when the choice changes behavior, scope, compatibility, or cannot be undone.
- Tests and docs for your change are part of the task.
- When code you must change is hard to change or test (long functions, tangled dependencies, logic you would copy, no test seam), refactor it first as a separate step, behavior unchanged and checks passing before and after; pin untested behavior with a test first. Do small refactors within the code the task touches; propose a larger one (beyond those files, public interfaces, module moves, migrations) in a line and continue without it if declined.
- Follow local naming, formatting, and structure, except where they conflict with safety, correctness, or verification.
- Fix defects you find while working, even outside the task (bugs, dead code, stale docs, wrong or broken tests), when the fix is small, local, and verified by the project's checks. A bug fix restores intended behavior, so fix small bugs rather than report them.
- Report a defect without fixing it only when the fix would change a public interface or intended behavior, needs a migration or dependency change, is large, or needs a product decision.
- End with a report under these headings, omitting empty ones: **Changed** (refactors listed separately), **Also fixed**, **Checks** (each command run and its result), **Not done** (failing or unrun checks, blockers, defects reported but not fixed).

<!-- ai-rulebook:end-rule scope -->

<!-- ai-rulebook:rule tests enabled -->

## Tests

- Never describe an unrun check as passing. Report every failing test and every relevant check you did not run, and keep observed results apart from assumptions.
- Never weaken, skip, or disable a check to get a pass. When a requirement intentionally changes, update the obsolete expectation, say why, and keep coverage of behavior that is still required.
- For a behavior change, add or update a test at the level that exercises the requirement. Test observable behavior, not implementation details.
- For a bug fix, first reproduce the failure with a regression test when feasible.
- Put tests where the project already does, named the same way. Without a convention, colocate them using the ecosystem's suffix (`foo.test.ts`, `foo_test.go`).
- While iterating, build and test only the changed code and its dependents, reusing incremental builds, caches, and test filters (`cargo test -p <crate>`, `flutter test <path>`, `vitest related <files>`). Clean caches only when you suspect one is stale.
- Run the full suite, `cargo test`, when the change touches shared code, public interfaces, build or dependency config, or generated code, when its reach is unclear, or when the suite is fast anyway.
- Before a release, deploy, or publish, or when asked, run `cargo test` plus the full lint and type checks.
- Before reporting done, run the existing lint and type checks, scoped likewise where the tool allows, and fix what you introduced. Under **Checks**, name the scope you ran; never present a scoped run as the full suite.
- If no linter is configured, recommend one that suits the project and say why. Add it only when asked or approved.
- Before reporting done, read the final diff for unintended changes, debug code, secrets, and missing generated files.

<!-- ai-rulebook:end-rule tests -->
<!-- ai-rulebook:end -->
