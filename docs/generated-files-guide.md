# Документация по сгенерированным файлам: назначение, пути размещения и порядок применения

В этом руководстве собраны все **11 файлов**, сгенерированных в ходе проектирования инфраструктуры, разделённые по трём направлениям:
1. Инференс диалоговой модели `WaifuGemma4-26b-a4b-v1-i1` (`llama.cpp`, порт `11441`).
2. Веб-платформа и Telegram-компаньон `persona-chat-platform` (Rust + Hindsight + Qdrant + SQLite WAL).
3. Системный индексатор документации `melawy-doc-indexer` и сборочный пакет для **Melawy Linux**.

---

## 1. Контур живого общения: `WaifuGemma4-26b-a4b-v1-i1` (Порт `11441`)

Модель выделена под естественный диалог на сайте и в Telegram. Подготовлено два варианта `systemd`-юнита (быстрый режим без рассуждений и режим с мышлением) и базовый системный промпт.

### Сводная таблица файлов

| Имя файла при скачивании | Целевой путь в системе | Назначение и ключевые особенности |
| :--- | :--- | :--- |
| `llama-small-waifu-no-thinking.service` | `/etc/systemd/system/llama-small-waifu-no-thinking.service` *(или замена основного `/etc/systemd/system/llama-small.service`)* | **Основной рекомендованный юнит.** Запускает `WaifuGemma4-26b-a4b-v1.i1-Q4_K_M.gguf` в каноническом режиме без рассуждений (`--reasoning off --reasoning-budget 0`, `--temp 0.90`, `--top-k 64`), в котором проходило GRPO-обучение. Обеспечивает мгновенный отклик (~1–2 сек) в чате. |
| `llama-small-waifu-thinking.service` | `/etc/systemd/system/llama-small-waifu-thinking.service` | **Альтернативный юнит с мышлением.** Включает `--reasoning on --reasoning-preserve --reasoning-format auto` (`--temp 0.85`). Позволяет модели продумывать сложные сцены и контекст переписки внутри `<|channel>thought...<channel|>` (при необходимости отключается на отдельных запросах через `reasoning_effort: "none"`). |
| `persona_system.md` *(шаблон системного промпта)* | `/development/projects/persona-chat/prompts/persona_system.md` *(или в настройках персонажа в Open WebUI)* | Задаёт характер девушки в личной переписке, жёстко ограничивает длину ответа (`45–60` токенов), вводит разделитель `||` для отправки серии коротких сообщений подряд, запрещает ролеплей в звёздочках `*...*` и содержит плейсхолдеры `{{current_time}}` и `{{hindsight_context}}`. |

### Команды установки и активации

```bash
# Копирование выбранного юнита (например, быстрого режима без мышления)
sudo cp ~/Downloads/llama-small-waifu-no-thinking.service /etc/systemd/system/llama-small.service

# Перезагрузка конфигурации systemd и запуск сервиса
sudo systemctl daemon-reload
sudo systemctl enable --now llama-small.service

# Проверка статуса и расхода видеопамяти
sudo systemctl status llama-small.service
```

---

## 2. Веб-платформа и Telegram-компаньон: `persona-chat-platform`

Проект на языке **Rust (`edition = "2024"`, лицензия `AGPL-3.0-or-later`)**, объединяющий веб-сервис знакомства и чата с 9-уровневой защитой, локальное хранилище `SQLite WAL`, долгосрочную память (`Hindsight` + `Qdrant` + `BGE-large`) и каркас адаптера для Telegram Userbot (`grammers`).

### Сводная таблица файлов

| Имя файла при скачивании | Целевой путь в рабочем пространстве | Назначение и содержимое |
| :--- | :--- | :--- |
| `persona-chat-SPEC.md` | `/development/projects/persona-chat/SPEC.md` | **Полное техническое задание для `Qwen 3.8 Flash Next` (через `OMP`).** Описывает структуру Cargo Workspace (`persona-core`, `persona-security`, `persona-web`, `persona-tg`), контракты API с раздельными `host`/`port`/`endpoint`, схему `SQLite WAL` (включая таблицу `memory_items` с затуханием Вейбулла, жизненным циклом обязательств и битемпоральным закрытием устаревших фактов), настройки коллекции Qdrant `social_chat_episodes` (`int8` + `on_disk: true`), 9 уровней защиты и пошаговый план разработки. |

### Порядок запуска разработки в `OMP`

```bash
# Создание директории проекта и размещение ТЗ и промпта
mkdir -p /development/projects/persona-chat/prompts
cp ~/Downloads/persona-chat-SPEC.md /development/projects/persona-chat/SPEC.md

# Далее открыть /development/projects/persona-chat в OMP Web на модели qwen-3.8-flash-next
# и отдать команду: «Изучи SPEC.md и приступай к реализации Этапа 1».
```

---

## 3. Системный индексатор документации и пакет для Melawy Linux: `melawy-doc-indexer`

Инструмент на **Rust (`edition = "2024"`, лицензия `AGPL-3.0-or-later`)** для индексации заголовочных файлов (`/usr/include`), `pkg-config` (`*.pc`) и `man`-страниц в векторную базу `Qdrant` через локальный сервер эмбеддингов `BGE-large` (`127.0.0.1:8081`), с автоматическим обновлением при установке или обновлении пакетов через `pacman`.

### 3.1. Спецификация и инициализация Qdrant

| Имя файла при скачивании | Целевой путь | Назначение |
| :--- | :--- | :--- |
| `melawy-doc-indexer-SPEC.md` | `/development/projects/melawy-doc-indexer/SPEC.md` | **Техническое задание для генерации кода `melawy-doc-indexer` в `Qwen 3.8 Flash Next`.** Описывает CLI-режимы (`sync-stdin`, `full-scan`, `remove-stdin`, `status`), парсеры `.h`/`.pc`/`.man`, инкрементальный трекинг изменений по `mtime` + `BLAKE3` в `SQLite WAL` и пакетную отправку векторов в `Qdrant`. |
| `init-melawy-qdrant.sh` | `/development/projects/melawy-doc-indexer/scripts/init-melawy-qdrant.sh` *(или `/usr/share/melawy-doc-indexer/init-melawy-qdrant.sh`)* | **Скрипт инициализации коллекций `Qdrant`.** Идемпотентно создаёт три коллекции (`melawy_headers`, `melawy_pkgconfig`, `melawy_man`) с размерностью `1024` (`Cosine`), скалярной квантизацией `int8` в RAM (`always_ram: true`), выгрузкой оригиналов и payload на NVMe (`on_disk: true`) и регистрирует payload-индексы (`file_path`, `package_name`, `doc_type`, `symbol_or_section`). |

### 3.2. Файлы сборки пакета `PKGBUILD` для репозитория Melawy Linux

Все перечисленные ниже файлы помещаются в единую директорию сборки пакета (например, `/development/packages/melawy-doc-indexer/`), откуда выполняется `makepkg -s`:

| Имя файла в директории сборки | Куда устанавливается в системе после `pacman -U` | Назначение |
| :--- | :--- | :--- |
| `PKGBUILD` | *(сборочный сценарий пакета)* | Сценарий сборки пакета `melawy-doc-indexer` (`AGPL-3.0-or-later`): загружает зависимости (`cargo fetch --locked`), собирает релизный бинарник (`cargo build --frozen --release`), прогоняет тесты и раскладывает все файлы по системным каталогам. |
| `melawy-doc-indexer.install` | *(хук жизненного цикла пакета `alpm`)* | Выполняет `systemd-sysusers` и `systemd-tmpfiles` при установке/обновлении пакета и выводит подсказку по запуску первичной индексации и активации таймера. |
| `90-melawy-doc-indexer.hook` | `/usr/share/libalpm/hooks/90-melawy-doc-indexer.hook` | **`pacman`-хук (`PostTransaction`, `NeedsTargets`).** Автоматически запускает `/usr/bin/melawy-doc-indexer sync-stdin` при установке, обновлении или удалении любых файлов в `/usr/include/*`, `/usr/lib/pkgconfig/*`, `/usr/share/pkgconfig/*` и `/usr/share/man/*`. |
| `melawy-doc-indexer.service` | `/usr/lib/systemd/system/melawy-doc-indexer.service` | `oneshot`-юнит для фоновой полной сверки (`full-scan`) с пониженным приоритетом CPU/IO (`Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=50%`) и строгой изоляцией файловой системы (`ProtectSystem=strict`, `NoNewPrivileges=yes`). |
| `melawy-doc-indexer.timer` | `/usr/lib/systemd/system/melawy-doc-indexer.timer` | Ежедневный таймер (`OnCalendar=daily`, `Persistent=yes`) для страховочной сверки документации на случай ручных изменений файлов в обход `pacman`. |
| `melawy-doc-indexer.sysusers` | `/usr/lib/sysusers.d/melawy-doc-indexer.conf` | Декларирует изолированного системного пользователя и группу `melawy-doc-indexer` без домашнего каталога и права интерактивного входа (`/usr/bin/nologin`). |
| `melawy-doc-indexer.tmpfiles` | `/usr/lib/tmpfiles.d/melawy-doc-indexer.conf` | Автоматически создаёт рабочий каталог `/var/lib/melawy-doc-indexer` с правами `0750` для хранения локальной базы состояний `SQLite WAL`. |

### Порядок развёртывания индексатора

```bash
# 1. Инициализировать коллекции в Qdrant (однократно)
chmod +x ~/Downloads/init-melawy-qdrant.sh
~/Downloads/init-melawy-qdrant.sh

# 2. Сгенерировать исходный код в /development/projects/melawy-doc-indexer по melawy-doc-indexer-SPEC.md
# 3. Собрать и установить пакет в Melawy Linux
cd /development/packages/melawy-doc-indexer
updpkgsums && makepkg -si

# 4. Включить ежедневный страховочный таймер и запустить первичную индексацию
sudo systemctl enable --now melawy-doc-indexer.timer
sudo systemctl start melawy-doc-indexer.service
```
