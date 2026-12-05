Выполни реализацию из `docs/SPEC_NEXT_PERSONA.md` пошагово:
1. Добавь create_device_link_code и claim_device_link_code в crates/persona-core/src/identity_linker.rs.
2. Зарегистрируй маршруты POST /api/v1/device-link/create и POST /api/v1/device-link/claim в crates/persona-web/src/handlers.rs и main.rs.
3. Добавь UI генерации и ввода кода DEV-XXXX-XXXX в crates/persona-web/assets/ (index.html, style.css, app.js).
4. Реализуй оценку токенов и компакцию контекста с медиа-свёрткой на 75% от slot_ctx_tokens в crates/persona-core/src/orchestrator.rs и config.rs.
5. В конфиг добавь возможность указывать размер контекста на слот `llama.cpp` для модели, например `WaifuGemma4-26B-A4B`.
6. В конце прогони cargo test --workspace и cargo clippy --workspace --all-targets -- -D warnings и остановись с кратким отчётом.
