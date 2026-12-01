#!/bin/bash

# Проверяем права root (исправлено для работы в Bash)
if [[ "$EUID" != 0 ]]; then
    echo "USER NOT ROOT. Escalating via sudo..."
    sudo "$0" "$@"
    exit
else
    echo "USER IS ROOT"
fi

# 1. ОТКЛЮЧАЕМ СТАРЫЕ ЮНИТЫ LLAMA.CPP
echo "Disabling old llama-small units..."
installed_llama_units=$(ls -1 /etc/systemd/system 2>/dev/null | grep "llama-small")
for installed_unit in $installed_llama_units; do
    if [ -f "/etc/systemd/system/${installed_unit}" ]; then
        echo "Disabling: ${installed_unit}"
        systemctl disable --now "${installed_unit}"
    fi
done

# 2. ОТКЛЮЧАЕМ ЮНИТЫ OLLAMA (если есть)
echo "Disabling ollama units..."
installed_ollama_units=$(ls -1 /etc/systemd/system 2>/dev/null | grep "ollama")
for installed_unit in $installed_ollama_units; do
    if [ -f "/etc/systemd/system/${installed_unit}" ]; then
        echo "Disabling: ${installed_unit}"
        systemctl disable --now "${installed_unit}"
    fi
done

echo "Waiting 5 seconds for processes to terminate..."
sleep 5

# 3. УДАЛЯЕМ СТАРЫЕ ФАЙЛЫ И ДИРЕКТОРИИ СЛУЖБ
echo "Cleaning up old service files..."
files_and_dirs_to_remove=$(find /etc/systemd/system/ -name "*llama-small*" 2>/dev/null)
for f in $files_and_dirs_to_remove; do
    if [ -f "${f}" ]; then
        echo "Removing service file: $f"
        rm -f "$f"
    elif [ -d "${f}" ] && [ "${f}" != "/etc/systemd/system/" ] && [ "${f}" != "/etc/systemd/system" ]; then
        echo "Removing service dir: $f"
        rm -rf "$f"
    fi
done

sync -f /

# Перезагружаем конфигурацию systemd после удаления
systemctl daemon-reload

sync -f /

# 4.КОПИРУЕМ И ЗАПУСКАЕМ ВСЕ НОВЫЕ ЮНИТЫ ИЗ ТЕКУЩЕЙ ПАПКИ
echo "Installing new units..."
new_units=$(ls -1 . 2>/dev/null | grep -e "^llama-small" | grep -e "\.service$")

if [ -z "${new_units}" ]; then
    echo "ERROR: No new llama-small units found in the current directory!"
    exit 1
fi

for unit in $new_units; do
    if [ -f "./${unit}" ]; then
        echo "Copying and enabling: ${unit}"
        cp -vf "./${unit}" /etc/systemd/system/
        sync -f "/etc/systemd/system/${unit}"
        # Перезагружаем конфигурацию systemd после удаления
        systemctl daemon-reload
        # systemctl enable --now "${unit}"
        systemctl start "${unit}"
    fi
done

echo "------------------------------------------------"
echo "All units installed successfully!"
echo "Showing logs for the last installed unit in background (Ctrl+C to exit script):"
echo "------------------------------------------------"

# Показываем логи последнего обработанного юнита
if [ -n "${unit}" ]; then
    journalctl -u "${unit}" -f -n 50 --no-pager
fi

echo "Finish"
