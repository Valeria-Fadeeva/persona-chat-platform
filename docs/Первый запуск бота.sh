#!/bin/bash

# Выставить права на секреты и конфиг для группы persona
sudo chown -R root:persona /etc/persona-chat-platform
sudo chmod 750 /etc/persona-chat-platform
sudo chmod 640 /etc/persona-chat-platform/secrets.env /etc/persona-chat-platform/config.toml

# Один раз пройти интерактивную авторизацию Userbot в консоли (ввести код из TG -> затем Ctrl+C)
sudo -u persona bash -c 'set -a; source /etc/persona-chat-platform/secrets.env; set +a; RUST_LOG=info,persona_tg=debug /usr/bin/persona-tg-bot --config /etc/persona-chat-platform/config.toml'

# Запустить фоновый демон и проверить его лог + базу + лог веб-чата
sudo systemctl enable --now persona-tg-bot.service
sudo journalctl -u persona-tg-bot.service -n 30 --no-pager
