# Где взять и в каком формате прописать переменные Telegram (bot_token_env, api_id_env, api_hash_env, phone_env)

В config.toml прописываются имена переменных окружения (например, TELEGRAM_BOT_TOKEN), а сами секретные значения кладутся в /etc/persona-chat-platform/secrets.env (который подгружается systemd-юнитом через EnvironmentFile=):

| Переменная в secrets.env | Где взять | Формат | Пример значения |
| -------------------------|-----------|--------|-----------------|
| TELEGRAM_BOT_TOKEN (bot_token_env) | В Telegram написать официальному боту @BotFather -> отправить /newbot (или выбрать существующего бота через /mybots -> API Token). | Строка вида <цифры>:<35 символов> | TELEGRAM_BOT_TOKEN=7123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw |
| TELEGRAM_API_ID (api_id_env) | Зайти на официальный портал разработчиков Telegram my.telegram.org -> раздел API development tools -> создать приложение (название любое, например MelawyDesktop, платформа Desktop). | Целое число (7–8 цифр) | TELEGRAM_API_ID=24910582 |
| TELEGRAM_API_HASH (api_hash_env) | Там же на my.telegram.org в разделе API development tools сразу под App api_id. | 32-символьная hex-строка | TELEGRAM_API_HASH=a1b2c3d4e5f60718293a4b5c6d7e8f90 |
| TELEGRAM_PHONE (phone_env) | Номер телефона аккаунта Telegram, от имени которого будет работать Userbot (MTProto). | Международный формат с +, без пробелов и дефисов | TELEGRAM_PHONE=+79123456789 |

_(Примечание: для Userbot в grammers при первом запуске в консоли потребуется один раз ввести код подтверждения, который придёт в твой Telegram, после чего авторизованная сессия сохранится в файл SQLite по пути telegram.session_db_path, и дальнейшие запуски через systemd будут проходить автоматически без ввода кода.)_
