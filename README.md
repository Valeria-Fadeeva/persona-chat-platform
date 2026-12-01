# `persona-chat-platform` (`persona-web` & `persona-tg-bot`)

> 🌐 **Language:** **English** | [Русский (`README.ru.md`)](./README.ru.md) · **Ecosystem:** [Main Overview](../README.md) · [`ai-gateway`](../ai-gateway/README.md) · [`melawy-doc-indexer`](../melawy-doc-indexer/README.md)
>
> **License:** `AGPL-3.0-or-later` · **Stack:** Rust (`edition = "2024"`)

Conversational AI companion platform featuring a zero-CDN Telegram-style Web UI (`rust-embed`), MTProto userbot skeleton, 9-layer anti-fraud security, Weibull memory decay, cross-channel identity linking (`Web <-> Telegram`), and 4-lane polyphonic recall.

## Architecture (`Mermaid`)

```mermaid
flowchart TD
    Web["🌐 Browser (PoW + WS)"] --> Sec["🛡️ persona-security (9 Layers)"]
    Tg["📱 Telegram Userbot"] --> Sec
    Sec --> Orch["💬 persona-core (ChatOrchestrator)"]
    Orch <--> SQL[("💾 persona.db (SQLite WAL)")]
    Orch <--> Qdrant[("🧊 Qdrant (:6333)<br/>social_chat_episodes")]
    Orch <--> HS[("🕸️ Hindsight (:8888)<br/>bank: social-chat")]
    Orch --> GW["🔀 ai-gateway (:11440)<br/>X-Trust-Tier: untrusted_persona"]
```

## Key Features & CLI
* **Cross-Channel Identity (`IdentityLinker`):** Links Web and Telegram profiles via one-time `TG-XXXX-XXXX` invite codes, exact `@username` matching, or high-threshold stylometric matching (`>= 0.92`).
* **Smart Memory & Natural Persona:** Weibull retention curves (`W(t) = exp(-(t/eta)^k)`), bitemporal supersession, first-person Russian morphological gender detection, and `||` bubble splitting.
* **Run & Export:**
  ```bash
  persona-web --config /etc/persona-chat-platform/config.toml serve
  persona-web --config /etc/persona-chat-platform/config.toml export-jsonl -o ./chat_dataset.jsonl
  ```
* **Packaging (Arch / Melawy Linux):** `cd packaging && makepkg -si`
