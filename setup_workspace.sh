#!/usr/bin/env bash
set -euo pipefail

# Скрипт инициализации Cargo Workspace (Edition 2024, AGPL-3.0-or-later)
# Строго соблюдает инвариант: ни одной версии крейта не вписывается вручную,
# все зависимости устанавливаются только через CLI `cargo add`.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

mkdir -p crates/persona-core/src
mkdir -p crates/persona-security/src
mkdir -p crates/persona-web/src
mkdir -p crates/persona-tg/src
mkdir -p migrations
mkdir -p data
mkdir -p exports

cat > Cargo.toml <<'EOF'
[workspace]
resolver = "3"
members = [
    "crates/persona-core",
    "crates/persona-security",
    "crates/persona-web",
    "crates/persona-tg",
]

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "AGPL-3.0-or-later"
authors = ["Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>"]
EOF

create_crate_manifest() {
    local crate_name="$1"
    local is_bin="$2"
    local crate_dir="crates/${crate_name}"

    cat > "${crate_dir}/Cargo.toml" <<EOF
[package]
name = "${crate_name}"
version.workspace = true
edition.workspace = true
license.workspace = true
authors.workspace = true
EOF

    if [ "$is_bin" = "true" ]; then
        cat > "${crate_dir}/src/main.rs" <<EOF
fn main() {
    println!("${crate_name} initialized");
}
EOF
    else
        cat > "${crate_dir}/src/lib.rs" <<EOF
//! ${crate_name} library crate
EOF
    fi
}

create_crate_manifest "persona-core" "false"
create_crate_manifest "persona-security" "false"
create_crate_manifest "persona-web" "true"
create_crate_manifest "persona-tg" "true"

# 1. Зависимости persona-core
cargo add -p persona-core tokio --features full
cargo add -p persona-core reqwest --no-default-features --features json,stream
cargo add -p persona-core sqlx --features runtime-tokio,sqlite,migrate,chrono,uuid
cargo add -p persona-core serde --features derive
cargo add -p persona-core serde_json
cargo add -p persona-core toml
cargo add -p persona-core chrono --features serde
cargo add -p persona-core chrono-tz --features serde
cargo add -p persona-core uuid --features v4,v7,serde
cargo add -p persona-core regex
cargo add -p persona-core rand
# cargo add -p persona-core blake3
cargo add -p persona-core sha2
# cargo add -p persona-core unicode-normalization
cargo add -p persona-core thiserror
# cargo add -p persona-core anyhow
cargo add -p persona-core tracing
# cargo add -p persona-core async-trait

# cargo remove -p persona-core anyhow async-trait blake3 unicode-normalization

# 2. Зависимости persona-security
cargo add -p persona-security --path crates/persona-core
cargo add -p persona-security tokio --features full
# cargo add -p persona-security axum --features ws
# cargo add -p persona-security tower
# cargo add -p persona-security tower-http --features set-header,limit,trace
cargo add -p persona-security governor
cargo add -p persona-security blake3
cargo add -p persona-security sha2
cargo add -p persona-security hmac
cargo add -p persona-security hex
cargo add -p persona-security rand
cargo add -p persona-security unicode-normalization
cargo add -p persona-security chrono --features serde
cargo add -p persona-security serde --features derive
cargo add -p persona-security serde_json
# cargo add -p persona-security regex
cargo add -p persona-security thiserror
cargo add -p persona-security tracing

cargo add -p persona-security sqlx --features runtime-tokio,sqlite,chrono,uuid
cargo add -p persona-security uuid --features v4,v7

# cargo remove -p persona-security axum persona-core tower-http
# cargo remove -p persona-security regex tower

# 3. Зависимости persona-web
cargo add -p persona-web --path crates/persona-core
cargo add -p persona-web --path crates/persona-security
cargo add -p persona-web tokio --features full
cargo add -p persona-web axum --features ws
cargo add -p persona-web rust-embed
cargo add -p persona-web mime_guess
cargo add -p persona-web clap --features derive
cargo add -p persona-web serde --features derive
cargo add -p persona-web serde_json
cargo add -p persona-web chrono --features serde
cargo add -p persona-web anyhow
cargo add -p persona-web tracing
cargo add -p persona-web tracing-subscriber --features env-filter,fmt

cargo add -p persona-web sqlx --features runtime-tokio,sqlite,migrate,chrono,uuid
cargo add -p persona-web uuid --features v4,v7,serde
cargo add -p persona-web rand

# 4. Каркас зависимостей persona-tg (под Telegram Userbot на базе grammers)
cargo add -p persona-tg --path crates/persona-core
cargo add -p persona-tg tokio --features full
cargo add -p persona-tg chrono --features serde
cargo add -p persona-tg rand
cargo add -p persona-tg anyhow
cargo add -p persona-tg tracing
cargo add -p persona-tg tracing-subscriber --features env-filter,fmt
cargo add -p persona-tg grammers-client grammers-session grammers-mtsender grammers-tl-types

cargo add -p persona-tg --path crates/persona-security
cargo add -p persona-tg clap --features derive
cargo add -p persona-tg chrono-tz
# cargo remove -p persona-tg grammers-client grammers-session grammers-mtsender grammers-tl-types

cargo check --workspace
echo "Workspace успешно инициализирован и проверен!"
