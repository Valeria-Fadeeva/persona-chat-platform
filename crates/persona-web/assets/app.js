(() => {
  let csrfToken = "";
  let ws = null;
  let replyTo = null;
  let isGenerating = false;
  const msgCache = new Map();
  const pendingBubbles = [];

  const $ = (id) => document.getElementById(id);

  function sha256Fallback(ascii) {
    const K = [
      0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
      0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
      0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
      0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
      0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
      0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
      0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
      0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2
    ];
    let H = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
    const bytes = new TextEncoder().encode(ascii);
    const l = bytes.length * 8;
    const words = [];
    for (let i = 0; i < bytes.length; i++) words[i >> 2] |= bytes[i] << (24 - (i % 4) * 8);
    words[l >> 5] |= 0x80 << (24 - (l % 32));
    words[(((l + 64) >> 9) << 4) + 15] = l;
    const w = new Array(64);
    const rr = (n, x) => (x >>> n) | (x << (32 - n));
    for (let i = 0; i < words.length; i += 16) {
      let [a, b, c, d, e, f, g, h] = H;
      for (let t = 0; t < 64; t++) {
        w[t] = t < 16 ? (words[i + t] | 0) :
        (((rr(17, w[t - 2]) ^ rr(19, w[t - 2]) ^ (w[t - 2] >>> 10)) + w[t - 7] +
        (rr(7, w[t - 15]) ^ rr(18, w[t - 15]) ^ (w[t - 15] >>> 3)) + w[t - 16]) | 0);
        const t1 = (h + (rr(6, e) ^ rr(11, e) ^ rr(25, e)) + ((e & f) ^ (~e & g)) + K[t] + w[t]) | 0;
        const t2 = ((rr(2, a) ^ rr(13, a) ^ rr(22, a)) + ((a & b) ^ (a & c) ^ (b & c))) | 0;
        [h, g, f, e, d, c, b, a] = [g, f, e, (d + t1) | 0, c, b, a, (t1 + t2) | 0];
      }
      H = H.map((v, idx) => (v + [a, b, c, d, e, f, g, h][idx]) | 0);
    }
    const out = new Uint8Array(32);
    for (let i = 0; i < 8; i++) {
      out[i * 4] = (H[i] >>> 24) & 0xff;
      out[i * 4 + 1] = (H[i] >>> 16) & 0xff;
      out[i * 4 + 2] = (H[i] >>> 8) & 0xff;
      out[i * 4 + 3] = H[i] & 0xff;
    }
    return out;
  }

  async function solvePow(challenge, bits) {
    const enc = new TextEncoder();
    const useSubtle = Boolean(window.crypto && window.crypto.subtle);
    const fullBytes = Math.floor(bits / 8);
    const remBits = bits % 8;
    const mask = remBits === 0 ? 0 : (0xff << (8 - remBits)) & 0xff;

    for (let nonce = 0; ; nonce++) {
      const msg = `${challenge}:${nonce}`;
      const bytes = useSubtle
      ? new Uint8Array(await crypto.subtle.digest("SHA-256", enc.encode(msg)))
      : sha256Fallback(msg);
      let ok = true;
      for (let i = 0; i < fullBytes; i++) {
        if (bytes[i] !== 0) { ok = false; break; }
      }
      if (ok && remBits > 0 && (bytes[fullBytes] & mask) !== 0) ok = false;
      if (ok) return nonce;
      if (nonce % 1000 === 0) await new Promise((r) => setTimeout(r, 0));
    }
  }

  function formatTime(iso) {
    try {
      return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    } catch { return ""; }
  }

  function appendBubble(msg, isPending = false) {
    if (!isPending && msg.id) msgCache.set(msg.id, msg);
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
    body.className = "bubble-text";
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
    if (ws && ws.readyState <= WebSocket.OPEN) return;
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(`${proto}//${location.host}/ws/chat`);
    ws = socket;
    socket.onmessage = (ev) => {
      const data = JSON.parse(ev.data);
      if (data.type === "typing") {
        isGenerating = Boolean(data.active);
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
        isGenerating = false;
        $("peer-status").textContent = "в сети";
        appendBubble(data.message, false);
      } else if (data.type === "error") {
        $("peer-status").textContent = "в сети";
        alert(data.message);
      }
    };
    socket.onclose = () => {
      if (ws === socket) ws = null;
      setTimeout(connectWs, 2500);
    };
  }

  async function enterChat() {
    const histRes = await fetch("/api/v1/history");
    if (histRes.ok) {
      const hist = await histRes.json();
      await hydrateChatFromHistory(hist);
    } else {
      $("landing-view").classList.remove("active");
      $("chat-view").classList.add("active");
      connectWs();
    }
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
    if (!text) return;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      connectWs();
      return;
    }

    const replyId = replyTo ? replyTo.id : null;
    const pending = appendBubble(
      { role: "user", content: text, reply_to_message_id: replyId, created_at: new Date().toISOString() },
      true
    );
    pendingBubbles.push(pending);

    ws.send(JSON.stringify({ type: "message", text, reply_to_message_id: replyId }));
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

  if (window.visualViewport) {
    const syncViewportHeight = () => {
      const chat = $("chat-view");
      if (!chat || !chat.classList.contains("active")) return;
      chat.style.height = `${window.visualViewport.height}px`;
      window.scrollTo(0, 0);
      const list = $("messages-list");
      if (list) list.scrollTop = list.scrollHeight;
    };
    window.visualViewport.addEventListener("resize", syncViewportHeight);
    window.visualViewport.addEventListener("scroll", syncViewportHeight);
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
  document.querySelector(".tg-peer").addEventListener("click", () => $("profile-modal").classList.remove("hidden"));
  $("close-profile-btn").addEventListener("click", () => $("profile-modal").classList.add("hidden"));
  $("profile-to-tg-btn").addEventListener("click", () => {
    $("profile-modal").classList.add("hidden");
    $("tg-link-btn").click();
  });
  $("profile-modal").addEventListener("click", (e) => {
    if (e.target === $("profile-modal")) $("profile-modal").classList.add("hidden");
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
    async function hydrateChatFromHistory(hist) {
      if (hist.csrf_token) csrfToken = hist.csrf_token;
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
      msgCache.clear();
      $("messages-list").innerHTML = "";
      (hist.messages || []).forEach((m) => appendBubble(m, false));
      $("landing-view").classList.remove("active");
      $("chat-view").classList.add("active");
      connectWs();
    }
    $("gen-device-code-btn").addEventListener("click", async () => {
      const res = await fetch("/api/v1/device-link/create", {
        method: "POST",
        headers: { "X-CSRF-Token": csrfToken },
      });
      const box = $("device-code-display");
      if (res.ok) {
        const data = await res.json();
        box.textContent = data.link_code;
        box.title = `Действует до ${data.expires_at}`;
        box.classList.remove("hidden");
      } else {
        const err = await res.json().catch(() => ({}));
        box.classList.add("hidden");
        alert(err.error || "Не удалось создать код");
      }
    });
    $("claim-device-code-btn").addEventListener("click", async () => {
      const code = $("device-code-input").value.trim();
      if (!code) return;
      const res = await fetch("/api/v1/device-link/claim", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrfToken },
        body: JSON.stringify({ code }),
      });
      if (res.ok) {
        $("profile-modal").classList.add("hidden");
        const histRes = await fetch("/api/v1/history");
        if (histRes.ok) {
          await hydrateChatFromHistory(await histRes.json());
        }
      } else {
        const err = await res.json().catch(() => ({}));
        alert(err.error || "Не удалось привязать устройство");
      }
    });
    async function syncNewMessages() {
      if (document.visibilityState !== "visible" || pendingBubbles.length > 0 || isGenerating) return;
      if (!$("chat-view").classList.contains("active")) return;
      try {
        const res = await fetch("/api/v1/history");
        if (!res.ok) return;
        const hist = await res.json();
        const messages = hist.messages || [];
        const hasUnseen = messages.some((m) => m.id && !msgCache.has(m.id));
        if (!hasUnseen) return;

        const renderedBubbles = Array.from(document.querySelectorAll("#messages-list .bubble"));
        let needFullHydrate = false;
        for (const m of messages) {
          if (!m.id || msgCache.has(m.id)) continue;
          const content = (m.content || "").replace(/\s+/g, " ").trim();
          const roleClass = m.role === "user" ? "user" : "assistant";
          const existingEl = renderedBubbles.find(
            (el) =>
              !el.dataset.msgId &&
              el.classList.contains(roleClass) &&
              (el.querySelector(".bubble-text")?.textContent || "").replace(/\s+/g, " ").trim() === content
          );
          if (existingEl) {
            existingEl.dataset.msgId = String(m.id);
            msgCache.set(m.id, m);
          } else {
            needFullHydrate = true;
          }
        }
        if (needFullHydrate) {
          await hydrateChatFromHistory(hist);
        }
      } catch {}
    }
    setInterval(syncNewMessages, 4000);
    (async () => {
      try {
        const probe = await fetch("/api/v1/history");
        if (probe.ok) {
          const hist = await probe.json();
          await hydrateChatFromHistory(hist);
        }
      } catch {}
    })();
})();
