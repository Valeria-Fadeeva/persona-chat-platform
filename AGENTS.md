# AGENTS.md — Архитектурные инварианты и правила работы ИИ-агента

Этот документ задаёт обязательные стандарты разработки для экосистемы Melawy и проекта `persona-chat-platform` при работе в автономной агентской среде (`OMP`).

---

## 1. Протокол точного исполнения и запрет на «тихое упрощение»

1. **Запрет на додумывание бизнес-логики и архитектуры:**
   * Если в спецификации или задаче есть неоднозначность, расхождение с текущим кодом или выбор между двумя вариантами поведения (например, к какому субъекту привязывается состояние, как обрабатывается граничный случай), агент **ОБЯЗАН остановиться и задать точный уточняющий вопрос** до написания кода.
   * Категорически запрещено молча подменять требование спецификации упрощённой заглушкой или менять смысл ТЗ под то, что проще скомпилировать.
2. **Честная синхронизация спецификаций (`Spec Alignment`):**
   * Обновлять файлы `docs/SPEC_*.md` разрешено только для фиксации реальных сигнатур, типов и маршрутов, реализованных по задаче.
   * Если какой-либо пункт ТЗ остался нереализованным или отложенным, агент обязан явно вынести его в раздел **`Not done` / `Deferred`** своего отчёта с указанием причины, а не удалять из спецификации.
3. **Лимит на циклические попытки:**
   * При повторении одной и той же ошибки сборки, тестов или линтера **2 раза подряд** запрещено перебирать случайные правки — остановись, разбери первопричину по тексту ошибки или запроси уточнение.
4. **Запрет на изменение системных файлов хоста:**
   * Агент работает строго внутри директории репозитория. Установка системных пакетов (`pacman`) и управление юнитами `/etc/systemd/system/` выполняются только пользователем.

---

## 2. Полиглот-стандарты по языкам программирования

При работе с любым из языков экосистемы применяются строгие стандарты безопасности, типизации и стиля:

* **Лицензия `AGPL-3.0-or-later`**

* **Rust (`edition = "2024"`):**
  * Запрещено вручную вписывать версии зависимостей в `Cargo.toml` — только через CLI `cargo add -q <crate> [--features ...]` и `cargo update -q`.
  * Для экономии контекстного окна при запуске `cargo add`, `cargo build` и `cargo check` всегда передавать флаг `--quiet` (`-q`), а для тестов использовать `cargo test --workspace -- --quiet` (чтобы выводить только упавшие тесты без многостраничных логов скачивания индексов и списка всех зелёных тестов).
  * Запрещены `.unwrap()`, `.expect()`, `panic!()` в продакшен-коде (`crates/*/src/**`); ошибки оформляются через `thiserror` в библиотеках и `anyhow` в бинарниках.
  * Все SQL-запросы выполняются только параметризованно (`sqlx`), без склейки строк.
  * Перед завершением обязательны: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace -- --quiet`.

* **Dart / Flutter:**
  * Строгая звуковая типизация (`strict-casts`, `strict-raw-types`), запрет `dynamic` без необходимости, очистка контроллеров/стримов в `dispose()`, форматирование `dart format` и проверка `flutter analyze` / `dart analyze`.
* **TypeScript / JavaScript:**
  * В TypeScript — `strict: true`, запрет `any` и `@ts-ignore`. В клиентском JS — запрет `innerHTML` для недоверенных данных (только `textContent` / безопасный DOM API) и соблюдение `CSP nonce`.
* **Python:**
  * Оформление по **Google Python Style Guide**, обязательные аннотации типов (`typing`), работа с путями через `pathlib.Path`, потоковое чтение больших файлов без загрузки целиком в RAM, проверка через `ruff` / `mypy`.
* **Bash / Shell:**
  * Обязательный заголовок `set -euo pipefail`, двойные кавычки вокруг всех переменных `"${VAR}"`, идемпотентность операций, проверка через `shellcheck`.
* **Kotlin / C / C++ / QML:**
  * Kotlin — null-safety без `!!`, корутины со structured concurrency. C/C++ — RAII, без сырых `malloc`/`free` и небезопасных строковых функций (`strcpy`/`sprintf`). QML — декларативные биндинги без тяжёлой бизнес-логики внутри UI-файлов.

---

## 3. Архитектурные границы `persona-chat-platform`

1. **Контуры доверия (`ai-gateway` `127.0.0.1:11440`):**
   * **Публичный контур (`ActorRole::Interlocutor`, `untrusted_persona`):** фиксированная модель персонажа (`WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf`), запрещены `"model": "auto"` и передача `tools` / `MCP`.
   * **Доверенный контур владельца (`ActorRole::Owner`, `trusted_owner`, `SPEC_6`):** изолированный агентский рантайм (`persona-agent`), доступный исключительно после проверки `canonical_person_id` или `owner.telegram_user_id`.
2. **Конфигурация и секреты:**
   * В `config.toml` и коде запрещено хардкодить цельные URL (`http://...`) — только раздельные поля `host`, `port`, `endpoint`.
   * Все секреты и токены читаются исключительно из переменных окружения (`*_env`) и никогда не попадают в логи или репозиторий.
3. **Хранилища и двусторонний Guard:**
   * Используется только связка `SQLite WAL + Qdrant + Hindsight + BGE-large`.
   * Любой ввод проходит `Input Guard` (Unicode NFC, блокировка управляющих токенов, Base64-обфускации и инъекций), выход — `Output Guard` (`thought_fallback`, DLP, `gender_guard`), а в память попадают только проверенные сессии с `trust_score >= 70`.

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
