# `persona-chat-platform` (`persona-web` и `persona-tg-bot`)

> 🌐 **Язык:** [English (`README.md`)](./README.md) | **Русский** · **Экосистема:** [Общий обзор](../README.ru.md) · [`ai-gateway`](../ai-gateway/README.ru.md) · [`melawy-doc-indexer`](../melawy-doc-indexer/README.ru.md)
>
> **Лицензия:** `AGPL-3.0-or-later` · **Стек:** Rust (`edition = "2024"`)

Диалоговая платформа AI-компаньона с веб-интерфейсом в стиле Telegram без внешних CDN (`rust-embed`), каркасом Telegram Userbot, 9-уровневой защитой, памятью Вейбулла, сквозной идентификацией (`Web <-> Telegram`) и 4-канальным RAG.

## Архитектура (`Mermaid`)

```mermaid
flowchart TD
    Web["🌐 Браузер (PoW + WS)"] --> Sec["🛡️ persona-security (9 уровней)"]
    Tg["📱 Telegram Userbot"] --> Sec
    Sec --> Orch["💬 persona-core (ChatOrchestrator)"]
    Orch <--> SQL[("💾 persona.db (SQLite WAL)")]
    Orch <--> Qdrant[("🧊 Qdrant (:6333)<br/>social_chat_episodes")]
    Orch <--> HS[("🕸️ Hindsight (:8888)<br/>банк: social-chat")]
    Orch --> GW["🔀 ai-gateway (:11440)<br/>X-Trust-Tier: untrusted_persona"]
```

## Основные возможности и CLI
* **Сквозная идентификация (`IdentityLinker`):** объединение профилей сайта и Telegram по одноразовым кодам `TG-XXXX-XXXX`, точному `@username` или стилометрии (`>= 0.92`).
* **Умная память и естественность:** кривые затухания Вейбулла (`W(t) = exp(-(t/eta)^k)`), битемпоральное обновление фактов, морфологический детектор пола без вопросов и разбивка баблов по `||`.
* **Запуск и экспорт:**
  ```bash
  persona-web --config /etc/persona-chat-platform/config.toml serve
  persona-web --config /etc/persona-chat-platform/config.toml export-jsonl -o ./chat_dataset.jsonl
  ```
* **Сборка пакета (Arch / Melawy Linux):** `cd packaging && makepkg -si`
