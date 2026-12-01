(() => {
  let csrfToken = "";
  let ws = null;
  let replyTo = null;
  const msgCache = new Map();
  const pendingBubbles = [];

  const $ = (id) => document.getElementById(id);

  async function solvePow(challenge, bits) {
    const enc = new TextEncoder();
    const fullBytes = Math.floor(bits / 8);
    const remBits = bits % 8;
    const mask = remBits === 0 ? 0 : (0xff << (8 - remBits)) & 0xff;

    for (let nonce = 0; ; nonce++) {
      const buf = await crypto.subtle.digest("SHA-256", enc.encode(`${challenge}:${nonce}`));
      const bytes = new Uint8Array(buf);
      let ok = true;
      for (let i = 0; i < fullBytes; i++) {
        if (bytes[i] !== 0) { ok = false; break; }
      }
      if (ok && remBits > 0 && (bytes[fullBytes] & mask) !== 0) ok = false;
      if (ok) return nonce;
      if (nonce % 2000 === 0) await new Promise((r) => setTimeout(r, 0));
    }
  }

  function formatTime(iso) {
    try {
      const d = new Date(iso);
      return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    } catch { return ""; }
  }

  function appendBubble(msg, isPending = false) {
    if (!isPending && msg.id) {
      msgCache.set(msg.id, msg);
    }
    const list = $("messages-list");
    const div = document.createElement("div");
    div.className = `bubble ${msg.role === "user" ? "user" : "assistant"}`;
    if (msg.id) div.dataset.msgId = String(msg.id);

    if (msg.reply_to_message_id && msgCache.has(msg.reply_to_message_id)) {
      const quoted = msgCache.get(msg.reply_to_message_id);
      const qBox = document.createElement("div");
      qBox.className = "quote-box";
      qBox.textContent = quoted.content.slice(0, 100);
      qBox.addEventListener("click", (e) => {
        e.stopPropagation();
        const target = list.querySelector(`[data-msg-id="${quoted.id}"]`);
        if (target) {
          target.scrollIntoView({ behavior: "smooth", block: "center" });
          target.classList.add("highlight");
          setTimeout(() => target.classList.remove("highlight"), 1400);
        }
      });
      div.appendChild(qBox);
    }

    const body = document.createElement("div");
    body.textContent = msg.content;
    div.appendChild(body);

    const meta = document.createElement("div");
    meta.className = "bubble-meta";
    const ticks = msg.role === "user" ? (isPending ? "✓" : "✓✓") : "";
    meta.textContent = `${formatTime(msg.created_at)} ${ticks}`.trim();
    div.appendChild(meta);

    div.addEventListener("dblclick", () => {
      const targetId = Number(div.dataset.msgId);
      if (!targetId) return;
      replyTo = {
        id: targetId,
        author: msg.role === "user" ? "Вы" : $("chat-persona-name").textContent,
                         text: msg.content,
      };
      $("reply-bar-author").textContent = replyTo.author;
      $("reply-bar-text").textContent = replyTo.text.slice(0, 90);
      $("reply-bar").classList.remove("hidden");
      $("msg-input").focus();
    });

    list.appendChild(div);
    list.scrollTop = list.scrollHeight;
    return { div, meta };
  }

  function connectWs() {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    ws = new WebSocket(`${proto}//${location.host}/ws/chat`);
    ws.onmessage = (ev) => {
      const data = JSON.parse(ev.data);
      if (data.type === "typing") {
        $("peer-status").textContent = data.active ? "печатает..." : "в сети";
      } else if (data.type === "read_ack") {
        pendingBubbles.forEach((item) => {
          const timePart = item.meta.textContent.replace("✓✓", "").replace("✓", "").trim();
          item.meta.textContent = `${timePart} ✓✓`;
        });
      } else if (data.type === "user_ack") {
        msgCache.set(data.message.id, data.message);
        if (pendingBubbles.length > 0) {
          while (pendingBubbles.length > 0) {
            const item = pendingBubbles.shift();
            item.div.dataset.msgId = String(data.message.id);
            item.meta.textContent = `${formatTime(data.message.created_at)} ✓✓`;
          }
        } else {
          appendBubble(data.message, false);
        }
      } else if (data.type === "bubble") {
        $("peer-status").textContent = "в сети";
        appendBubble(data.message, false);
      } else if (data.type === "error") {
        $("peer-status").textContent = "в сети";
        alert(data.message);
      }
    };
    ws.onclose = () => setTimeout(connectWs, 2500);
  }

  async function enterChat() {
    $("landing-view").classList.remove("active");
    $("chat-view").classList.add("active");
    const histRes = await fetch("/api/v1/history");
    if (histRes.ok) {
      const hist = await histRes.json();
      const pName = hist.persona_name || "Алиса";
      const firstLetter = pName.trim().charAt(0).toUpperCase() || "А";
      $("chat-persona-name").textContent = pName;
      if ($("header-avatar-letter")) $("header-avatar-letter").textContent = firstLetter;
      if ($("modal-avatar-letter")) $("modal-avatar-letter").textContent = firstLetter;
      if ($("modal-persona-title")) {
        $("modal-persona-title").textContent = hist.persona_age ? `${pName}, ${hist.persona_age}` : pName;
      }
      if ($("modal-persona-location")) $("modal-persona-location").textContent = hist.persona_location || "";
      if ($("modal-persona-bio")) $("modal-persona-bio").textContent = hist.persona_bio || "";

      $("messages-list").innerHTML = "";
      (hist.messages || []).forEach((m) => appendBubble(m, false));
    }
    connectWs();
  }

  $("start-chat-btn").addEventListener("click", async () => {
    const btn = $("start-chat-btn");
    btn.disabled = true;
    $("pow-status").textContent = "Подготовка защищённого канала...";
    try {
      const chRes = await fetch("/api/v1/session/challenge", { method: "POST" });
      const ch = await chRes.json();
      const nonce = await solvePow(ch.challenge, ch.difficulty_bits);
      const initRes = await fetch("/api/v1/session/init", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ challenge: ch, nonce, honeypot: $("hp-field").value }),
      });
      if (!initRes.ok) throw new Error("Не удалось открыть сессию");
      const initData = await initRes.json();
      csrfToken = initData.csrf_token;
      await enterChat();
    } catch (e) {
      $("pow-status").textContent = e.message;
      btn.disabled = false;
    }
  });

  function sendCurrentMessage() {
    const input = $("msg-input");
    const text = input.value.trim();
    if (!text || !ws || ws.readyState !== WebSocket.OPEN) return;

    const replyId = replyTo ? replyTo.id : null;
    const pending = appendBubble(
      { role: "user", content: text, reply_to_message_id: replyId, created_at: new Date().toISOString() },
                                 true
    );
    pendingBubbles.push(pending);

    ws.send(JSON.stringify({
      type: "message",
      text,
      reply_to_message_id: replyId,
    }));
    input.value = "";
    replyTo = null;
    $("reply-bar").classList.add("hidden");
    $("sticker-panel").classList.add("hidden");
  }

  function insertEmojiAtCursor(emoji) {
    const input = $("msg-input");
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? input.value.length;
    input.value = input.value.slice(0, start) + emoji + input.value.slice(end);
    const pos = start + emoji.length;
    input.focus();
    input.setSelectionRange(pos, pos);
  }

  $("send-btn").addEventListener("click", sendCurrentMessage);

  $("msg-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); sendCurrentMessage(); }
  });

  $("cancel-reply-btn").addEventListener("click", () => { replyTo = null; $("reply-bar").classList.add("hidden"); });

  $("toggle-stickers-btn").addEventListener("click", () => $("sticker-panel").classList.toggle("hidden"));

  document.querySelectorAll(".sticker-item").forEach((b) => {
    b.addEventListener("click", () => insertEmojiAtCursor(b.dataset.sticker));
  });

  $("tg-link-btn").addEventListener("click", async () => {
    const res = await fetch("/api/v1/tg-link", {
      method: "POST",
      headers: { "X-CSRF-Token": csrfToken },
    });
    if (res.ok) {
      const data = await res.json();
      $("tg-code-box").textContent = data.link_code;
      $("open-tg-link").href = data.deep_link_url;
      $("tg-modal").classList.remove("hidden");
    }
  });

  $("copy-tg-code-btn").addEventListener("click", () => navigator.clipboard.writeText($("tg-code-box").textContent));

  $("close-modal-btn").addEventListener("click", () => $("tg-modal").classList.add("hidden"));

  document.querySelector(".tg-peer").addEventListener("click", () => {$("profile-modal").classList.remove("hidden");});

  $("close-profile-btn").addEventListener("click", () => {$("profile-modal").classList.add("hidden");});

  $("profile-to-tg-btn").addEventListener("click", () => {$("profile-modal").classList.add("hidden"); $("tg-link-btn").click();});

  $("profile-modal").addEventListener("click", (e) => {if (e.target === $("profile-modal")) $("profile-modal").classList.add("hidden");});

})();
