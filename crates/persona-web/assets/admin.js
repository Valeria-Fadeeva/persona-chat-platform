(() => {
    let csrfToken = "";
    let contactsCache = [];
    let wheelCache = [];

    const $ = (sel) => document.querySelector(sel);
    const showToast = (msg) => {
        const el = $("#toast");
        el.textContent = msg;
        el.classList.remove("hidden");
        setTimeout(() => el.classList.add("hidden"), 3200);
    };

    async function api(url, opts = {}) {
        const headers = Object.assign({ "Content-Type": "application/json" }, opts.headers || {});
        if (csrfToken && opts.method && opts.method !== "GET") {
            headers["X-CSRF-Token"] = csrfToken;
        }
        const res = await fetch(url, Object.assign({}, opts, { headers }));
        if (!res.ok) {
            const errText = await res.text();
            throw new Error(errText || `HTTP ${res.status}`);
        }
        if (res.status === 204) return null;
        return res.json();
    }

    async function initSession() {
        const me = await api("/api/v1/me");
        csrfToken = me.csrf_token || "";
    }

    // Навигация по вкладкам
    document.querySelectorAll(".tab").forEach((btn) => {
        btn.addEventListener("click", () => {
            document.querySelectorAll(".tab").forEach((t) => t.classList.remove("active"));
            document.querySelectorAll(".panel").forEach((p) => p.classList.remove("active"));
            btn.classList.add("active");
            $(`#tab-${btn.dataset.tab}`).classList.add("active");
        });
    });

    // --- 1. Собеседники и карточки ---
    async function loadContacts() {
        contactsCache = await api("/api/v1/admin/contacts");
        renderContacts();
        const evSelect = $("#ev-person-id");
        evSelect.innerHTML = '<option value="">— Личное напоминание —</option>';
        contactsCache.forEach((c) => {
            const opt = document.createElement("option");
            opt.value = c.person_id;
            opt.textContent = c.full_name || c.canonical_name || c.telegram_username || c.person_id;
            evSelect.appendChild(opt);
        });
    }

    function renderContacts() {
        const q = $("#contact-search").value.trim().toLowerCase();
        const modeFilter = $("#contact-mode-filter").value;
        const list = $("#contacts-list");
        list.innerHTML = "";

        contactsCache
        .filter((c) => {
            if (modeFilter !== "all" && c.interaction_mode !== modeFilter) return false;
            if (!q) return true;
            const hay = [c.full_name, c.canonical_name, c.telegram_username, c.city, c.person_id]
            .filter(Boolean)
            .join(" ")
            .toLowerCase();
            return hay.includes(q);
        })
        .forEach((c) => {
            const card = document.createElement("div");
            card.className = "card";
            const title = c.full_name || c.canonical_name || "Без имени";
            const tg = c.telegram_username ? `@${c.telegram_username.replace(/^@/, "")}` : "";
            const modeOptions = ["active", "soft_hold", "manual_pause", "blocked"]
                .map((m) => `<option value="${m}"${c.interaction_mode === m ? " selected" : ""}>${escapeHtml(m)}</option>`)
                .join("");
            card.innerHTML = `
            <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
            <strong>${escapeHtml(title)}</strong>
            <span class="badge">${escapeHtml(c.interaction_mode)}</span>
            </div>
            <div class="muted" style="margin:6px 0;">${escapeHtml([tg, c.city, c.birth_date].filter(Boolean).join(" • "))}</div>
            <div class="muted">${escapeHtml((c.interests || []).join(", "))}</div>
            <div style="display:flex;gap:8px;margin-top:12px;align-items:center;flex-wrap:wrap;">
            <button class="btn secondary edit-contact-btn" type="button">Карточка</button>
            <a class="btn secondary" href="/api/v1/contacts/${encodeURIComponent(c.person_id)}/vcard" download>.vcf</a>
            <select class="mode-quick" aria-label="Режим взаимодействия">${modeOptions}</select>
            ${c.interaction_mode === "manual_pause" || c.manual_pause_until ? '<button class="btn secondary clear-pause-btn" type="button">Снять паузу</button>' : ""}
            </div>
            `;
            card.querySelector(".edit-contact-btn").addEventListener("click", () => openContactModal(c));
            const modeSelect = card.querySelector(".mode-quick");
            modeSelect.addEventListener("change", async () => {
                await api(`/api/v1/admin/contacts/${encodeURIComponent(c.person_id)}`, {
                    method: "PUT",
                    body: JSON.stringify({ interaction_mode: modeSelect.value }),
                });
                showToast("Режим обновлён");
                await loadContacts();
            });
            const clearPauseBtn = card.querySelector(".clear-pause-btn");
            if (clearPauseBtn) {
                clearPauseBtn.addEventListener("click", async () => {
                    await api(`/api/v1/admin/contacts/${encodeURIComponent(c.person_id)}`, {
                        method: "PUT",
                        body: JSON.stringify({ clear_pause: true }),
                    });
                    showToast("Пауза снята");
                    await loadContacts();
                });
            }
            list.appendChild(card);
        });
    }

    function openContactModal(c) {
        $("#cf-person-id").value = c.person_id;
        $("#cf-full-name").value = c.full_name || c.canonical_name || "";
        $("#cf-birth-date").value = c.birth_date || "";
        $("#cf-tg-username").value = c.telegram_username || "";
        $("#cf-phone").value = c.phone || "";
        $("#cf-email").value = c.email || "";
        $("#cf-city").value = c.city || "";
        $("#cf-timezone").value = c.timezone || "Asia/Yekaterinburg";
        $("#cf-gender").value = c.detected_gender || "unknown";
        $("#cf-mode").value = c.interaction_mode || "active";
        $("#cf-interests").value = (c.interests || []).join(", ");
        $("#cf-notes").value = c.notes || "";
        $("#cf-download-vcf").href = `/api/v1/contacts/${encodeURIComponent(c.person_id)}/vcard`;
        $("#contact-modal").classList.remove("hidden");
    }

    $("#modal-close").addEventListener("click", () => $("#contact-modal").classList.add("hidden"));
    $("#contact-search").addEventListener("input", renderContacts);
    $("#contact-mode-filter").addEventListener("change", renderContacts);

    $("#contact-form").addEventListener("submit", async (e) => {
        e.preventDefault();
        const personId = $("#cf-person-id").value;
        const payload = {
            full_name: $("#cf-full-name").value.trim() || null,
                                        birth_date: $("#cf-birth-date").value.trim() || null,
                                        telegram_username: $("#cf-tg-username").value.trim() || null,
                                        phone: $("#cf-phone").value.trim() || null,
                                        email: $("#cf-email").value.trim() || null,
                                        city: $("#cf-city").value.trim() || null,
                                        timezone: $("#cf-timezone").value.trim() || "Asia/Yekaterinburg",
                                        detected_gender: $("#cf-gender").value,
                                        interaction_mode: $("#cf-mode").value,
                                        interests: $("#cf-interests").value.split(",").map((s) => s.trim()).filter(Boolean),
                                        notes: $("#cf-notes").value.trim() || null,
        };
        await api(`/api/v1/admin/contacts/${encodeURIComponent(personId)}`, {
            method: "PUT",
            body: JSON.stringify(payload),
        });
        $("#contact-modal").classList.add("hidden");
        showToast("Карточка контакта сохранена");
        await loadContacts();
    });

    // --- 2. Импорт Telegram ---
    const dropZone = $("#drop-zone");
    const fileInput = $("#tg-file-input");
    let selectedFile = null;

    dropZone.addEventListener("click", () => fileInput.click());
    dropZone.addEventListener("dragover", (e) => { e.preventDefault(); dropZone.classList.add("dragover"); });
    dropZone.addEventListener("dragleave", () => dropZone.classList.remove("dragover"));
    dropZone.addEventListener("drop", (e) => {
        e.preventDefault();
        dropZone.classList.remove("dragover");
        if (e.dataTransfer.files.length) {
            selectedFile = e.dataTransfer.files[0];
            $("#selected-file-name").textContent = selectedFile.name;
        }
    });
    fileInput.addEventListener("change", () => {
        if (fileInput.files.length) {
            selectedFile = fileInput.files[0];
            $("#selected-file-name").textContent = selectedFile.name;
        }
    });

    $("#btn-run-import").addEventListener("click", async () => {
        if (!selectedFile) {
            showToast("Сначала выберите файл экспорта Telegram");
            return;
        }
        const rawText = await selectedFile.text();
        const resBox = $("#import-result");
        resBox.classList.remove("hidden");
        resBox.textContent = "Выполняется импорт и обработка...";
        try {
            const stats = await api("/api/v1/admin/import-tg", {
                method: "POST",
                body: JSON.stringify({
                    content: rawText,
                    mode: $("#import-mode").value,
                                     use_llm_filter: $("#import-llm-filter").checked,
                }),
            });
            resBox.textContent = JSON.stringify(stats, null, 2);
            showToast("Импорт диалога завершён");
            await loadContacts();
        } catch (err) {
            resBox.textContent = `Ошибка: ${err.message}`;
        }
    });

    // --- 3. Календарь и фиды ---
    document.querySelectorAll(".copy-btn").forEach((btn) => {
        btn.addEventListener("click", () => {
            const target = document.getElementById(btn.dataset.target);
            navigator.clipboard.writeText(target.value);
            showToast("Ссылка скопирована");
        });
    });

    async function loadCalendar() {
        const data = await api("/api/v1/admin/calendar");
        if (data.ics_feed_url) $("#feed-ics-url").value = window.location.origin + data.ics_feed_url;
        if (data.vcf_feed_url) $("#feed-vcf-url").value = window.location.origin + data.vcf_feed_url;

        const list = $("#calendar-list");
        list.innerHTML = "";
        (data.events || []).forEach((ev) => {
            const item = document.createElement("div");
            item.className = "list-item";
            const dt = new Date(ev.trigger_at * 1000).toLocaleString("ru-RU");
            item.innerHTML = `
            <div>
            <strong>${escapeHtml(ev.title)}</strong> <span class="badge">${escapeHtml(ev.status)}</span>
            <div class="muted">${escapeHtml(dt)} • ${escapeHtml(ev.context_hint || "")}</div>
            </div>
            <div style="display:flex;gap:8px;">
            <a class="btn secondary" href="/api/v1/calendar/${encodeURIComponent(ev.id)}/ics" download>.ics</a>
            ${ev.status === "pending" ? `<button class="btn danger cancel-ev-btn" type="button">Отменить</button>` : ""}
            </div>
            `;
            const cancelBtn = item.querySelector(".cancel-ev-btn");
            if (cancelBtn) {
                cancelBtn.addEventListener("click", async () => {
                    await api(`/api/v1/admin/calendar/${encodeURIComponent(ev.id)}`, { method: "DELETE" });
                    showToast("Событие отменено");
                    await loadCalendar();
                });
            }
            list.appendChild(item);
        });
    }

    $("#event-form").addEventListener("submit", async (e) => {
        e.preventDefault();
        const ts = Math.floor(new Date($("#ev-trigger-at").value).getTime() / 1000);
        await api("/api/v1/calendar/events", {
            method: "POST",
            body: JSON.stringify({
                person_id: $("#ev-person-id").value || null,
                                 event_type: $("#ev-type").value,
                                 title: $("#ev-title").value.trim(),
                                 trigger_at: ts,
                                 context_hint: $("#ev-hint").value.trim() || null,
            }),
        });
        $("#event-form").reset();
        showToast("Событие добавлено в календарь");
        await loadCalendar();
    });

    // --- 4. Колесо сфер ---
    async function loadWheel() {
        wheelCache = await api("/api/v1/admin/wheel");
        const list = $("#wheel-list");
        const taskDomainSelect = $("#tk-domain-id");
        list.innerHTML = "";
        taskDomainSelect.innerHTML = '— Без привязки —';
        wheelCache.forEach((d) => {
            const opt = document.createElement("option");
            opt.value = d.id;
            opt.textContent = d.title;
            taskDomainSelect.appendChild(opt);
            const pct = Math.min(100, Math.round((d.current_score / Math.max(1, d.target_score)) * 100));
            const card = document.createElement("div");
            card.className = "card";
            card.innerHTML = `<div style="display:flex;justify-content:space-between;align-items:center;"> <strong>${escapeHtml(d.title)}</strong> <span class="badge">${d.current_score} / ${d.target_score}</span> </div> <div class="progress-bar"><div class="progress-fill" style="width:${pct}%"></div></div> <div class="muted">${escapeHtml(d.focus_note || "")}</div> <div style="display:flex;gap:8px;margin-top:10px;align-items:center;"> <input type="number" class="wh-score-input" min="1" max="10" value="${d.current_score}" style="width:70px;" /> <button class="btn secondary save-wh-btn" type="button">Обновить балл</button> <button class="btn danger del-wh-btn" type="button">✕</button> </div>`;
            card.querySelector(".save-wh-btn").addEventListener("click", async () => {
                const val = parseInt(card.querySelector(".wh-score-input").value, 10);
                await api(`/api/v1/admin/wheel/${encodeURIComponent(d.id)}`, {
                    method: "PUT",
                    body: JSON.stringify({
                        title: d.title,
                        current_score: val,
                        target_score: d.target_score,
                        focus_note: d.focus_note,
                    }),
                });
                showToast("Оценка сферы обновлена");
                await loadWheel();
            });
            card.querySelector(".del-wh-btn").addEventListener("click", async () => {
                await api(`/api/v1/admin/wheel/${encodeURIComponent(d.id)}`, { method: "DELETE" });
                await loadWheel();
            });
            list.appendChild(card);
        });
    }
    $("#wheel-add-form").addEventListener("submit", async (e) => {
        e.preventDefault();
        await api("/api/v1/admin/wheel", {
            method: "POST",
            body: JSON.stringify({
                title: $("#wh-title").value.trim(),
                                 current_score: parseInt($("#wh-current").value, 10),
                                 target_score: parseInt($("#wh-target").value, 10),
                                 focus_note: $("#wh-note").value.trim() || null,
            }),
        });
        $("#wheel-add-form").reset();
        showToast("Сфера добавлена");
        await loadWheel();
    });
    // --- 5. Задачи ---
    async function loadTasks() {
        const tasks = await api("/api/v1/admin/tasks");
        const list = $("#tasks-list");
        list.innerHTML = "";
        tasks.forEach((t) => {
            const item = document.createElement("div");
            item.className = "list-item";
            const due = t.due_at ? new Date(t.due_at * 1000).toLocaleString("ru-RU") : "Без срока";
            item.innerHTML = `<div> <strong>${escapeHtml(t.title)}</strong> <span class="badge">${escapeHtml(t.status)}</span> <div class="muted">${escapeHtml(due)} • ${escapeHtml(t.details || "")}</div> </div> <div style="display:flex;gap:8px;"> ${t.status !== "done" ? '<button class="btn secondary done-tk-btn" type="button">Готово</button>' : ""} <button class="btn danger del-tk-btn" type="button">✕</button> </div>`;
            const doneBtn = item.querySelector(".done-tk-btn");
            if (doneBtn) {
                doneBtn.addEventListener("click", async () => {
                    await api(`/api/v1/admin/tasks/${encodeURIComponent(t.id)}`, {
                        method: "PUT",
                        body: JSON.stringify({ status: "done" }),
                    });
                    await loadTasks();
                });
            }
            item.querySelector(".del-tk-btn").addEventListener("click", async () => {
                await api(`/api/v1/admin/tasks/${encodeURIComponent(t.id)}`, { method: "DELETE" });
                await loadTasks();
            });
            list.appendChild(item);
        });
    }
    $("#task-add-form").addEventListener("submit", async (e) => {
        e.preventDefault();
        const dueRaw = $("#tk-due-at").value;
        const dueTs = dueRaw ? Math.floor(new Date(dueRaw).getTime() / 1000) : null;
        await api("/api/v1/admin/tasks", {
            method: "POST",
            body: JSON.stringify({
                title: $("#tk-title").value.trim(),
                                 domain_id: $("#tk-domain-id").value || null,
                                 priority: parseInt($("#tk-priority").value, 10),
                                 due_at: dueTs,
                                 details: $("#tk-details").value.trim() || null,
            }),
        });
        $("#task-add-form").reset();
        showToast("Задача добавлена");
        await loadTasks();
    });
    function escapeHtml(str) {
        return String(str)
        .replace(/&/g, "&amp;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;")
        .replace(/"/g, "&quot;")
        .replace(/'/g, "&#39;");
    }
    (async () => {
        try {
            await initSession();
            await Promise.all([loadContacts(), loadCalendar(), loadWheel(), loadTasks()]);
        } catch (err) {
            showToast(`Ошибка инициализации: ${err.message}`);
        }
    })();
})();