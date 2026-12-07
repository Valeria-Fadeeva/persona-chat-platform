// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Каскадный резолвер подключений к Telegram (`Direct` -> локальный `SOCKS5` ->
//! встроенный `TG WS Proxy` -> системный VPN -> `Tor`) и политика реконнекта
//! с переходом на 30-минутный интервал при длительной потере связи.

use std::future::Future;
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use anyhow::bail;
use persona_core::config::{TelegramProxyConfig, TelegramProxyMode};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    time::timeout,
};
use tracing::{info, warn};

use crate::ws_bridge::{WsBridgeHandle, start_local_ws_bridge};

/// Тестовый IP DC 2 Telegram для быстрой проверки прохождения MTProto-трафика.
const TG_PROBE_IP: Ipv4Addr = Ipv4Addr::new(149, 154, 167, 51);
const TG_PROBE_PORT: u16 = 443;

pub struct ActiveTelegramTransport {
    pub label: &'static str,
    pub proxy_uri: Option<String>,
    pub bridge: Option<WsBridgeHandle>,
}

impl Drop for ActiveTelegramTransport {
    fn drop(&mut self) {
        if let Some(handle) = self.bridge.take() {
            handle.shutdown();
        }
    }
}

/// Вычислить задержку перед следующей попыткой реконнекта:
/// первые `max_fast_attempts` попыток идут с быстрым экспоненциальным ростом (`5с..120с`),
/// после чего возвращается фиксированный интервал `offline_retry_secs` (по умолчанию 1800с = 30 мин).
pub fn next_reconnect_delay(
    attempt: u32,
    max_fast_attempts: u32,
    offline_retry_secs: u64,
) -> Duration {
    if attempt >= max_fast_attempts {
        return Duration::from_secs(offline_retry_secs.max(60));
    }
    let exp_secs = 5u64.saturating_mul(1u64 << attempt.min(5)).min(120);
    Duration::from_secs(exp_secs)
}

async fn probe_direct_tcp(probe_timeout: Duration) -> bool {
    let target = SocketAddr::from((TG_PROBE_IP, TG_PROBE_PORT));
    matches!(
        timeout(probe_timeout, TcpStream::connect(target)).await,
        Ok(Ok(_))
    )
}

async fn probe_socks5_to_telegram(
    socks_host: &str,
    socks_port: u16,
    auth: Option<(&str, &str)>,
    probe_timeout: Duration,
) -> bool {
    let fut = async move {
        let mut stream = TcpStream::connect((socks_host, socks_port)).await.ok()?;
        if let Some((user, pass)) = auth {
            stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await.ok()?;
            let mut resp = [0u8; 2];
            stream.read_exact(&mut resp).await.ok()?;
            if resp[0] != 0x05 {
                return None;
            }
            if resp[1] == 0x02 {
                let u_bytes = user.as_bytes();
                let p_bytes = pass.as_bytes();
                if u_bytes.len() > 255 || p_bytes.len() > 255 {
                    return None;
                }
                let mut auth_pkt = Vec::with_capacity(3 + u_bytes.len() + p_bytes.len());
                auth_pkt.push(0x01);
                auth_pkt.push(u_bytes.len() as u8);
                auth_pkt.extend_from_slice(u_bytes);
                auth_pkt.push(p_bytes.len() as u8);
                auth_pkt.extend_from_slice(p_bytes);
                stream.write_all(&auth_pkt).await.ok()?;
                let mut auth_resp = [0u8; 2];
                stream.read_exact(&mut auth_resp).await.ok()?;
                if auth_resp[1] != 0x00 {
                    return None;
                }
            } else if resp[1] != 0x00 {
                return None;
            }
        } else {
            stream.write_all(&[0x05, 0x01, 0x00]).await.ok()?;
            let mut resp = [0u8; 2];
            stream.read_exact(&mut resp).await.ok()?;
            if resp != [0x05, 0x00] {
                return None;
            }
        }

        // SOCKS5 CONNECT -> 149.154.167.51:443
        let oct = TG_PROBE_IP.octets();
        let port_be = TG_PROBE_PORT.to_be_bytes();
        let connect_req = [
            0x05, 0x01, 0x00, 0x01, oct[0], oct[1], oct[2], oct[3], port_be[0], port_be[1],
        ];
        stream.write_all(&connect_req).await.ok()?;
        let mut connect_resp = [0u8; 10];
        stream.read_exact(&mut connect_resp).await.ok()?;
        if connect_resp[0] == 0x05 && connect_resp[1] == 0x00 {
            Some(())
        } else {
            None
        }
    };

    matches!(timeout(probe_timeout, fut).await, Ok(Some(())))
}

async fn try_start_systemd_vpn(unit: &str) -> bool {
    let trimmed = unit.trim();
    if trimmed.is_empty() {
        return false;
    }
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", trimmed])
        .status()
        .await
        .is_ok_and(|s| s.success());
    if active {
        return true;
    }
    info!("connector: попытка запуска системного VPN-юнита '{trimmed}'");
    Command::new("sudo")
        .args(["-n", "systemctl", "start", trimmed])
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Подобрать рабочий транспорт для подключения к Telegram согласно `TelegramProxyConfig`.
pub async fn resolve_telegram_transport(
    cfg: &TelegramProxyConfig,
) -> anyhow::Result<ActiveTelegramTransport> {
    let probe_timeout = Duration::from_millis(cfg.connect_timeout_ms.max(500));
    let resolved_pass = cfg.resolve_password();
    let custom_auth = cfg
        .username
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .map(|u| (u, resolved_pass.as_deref().unwrap_or("")));

    match cfg.mode {
        TelegramProxyMode::Direct => {
            if probe_direct_tcp(probe_timeout).await {
                return Ok(ActiveTelegramTransport {
                    label: "direct",
                    proxy_uri: None,
                    bridge: None,
                });
            }
            bail!("прямое подключение к Telegram недоступно (mode = direct)");
        }
        TelegramProxyMode::Socks5 => {
            if probe_socks5_to_telegram(&cfg.host, cfg.port, custom_auth, probe_timeout).await {
                return Ok(ActiveTelegramTransport {
                    label: "socks5",
                    proxy_uri: Some(cfg.socks5_uri()?),
                    bridge: None,
                });
            }
            bail!("SOCKS5 прокси {}:{} недоступен", cfg.host, cfg.port);
        }
        TelegramProxyMode::WsProxy => {
            let bridge = start_local_ws_bridge(cfg.endpoint.clone()).await?;
            let port = bridge.local_addr.port();
            if probe_socks5_to_telegram("127.0.0.1", port, None, probe_timeout).await {
                let uri = bridge.socks5_uri();
                return Ok(ActiveTelegramTransport {
                    label: "ws_proxy",
                    proxy_uri: Some(uri),
                    bridge: Some(bridge),
                });
            }
            bridge.shutdown();
            bail!("встроенный TG WS Proxy не смог связаться с kws*.web.telegram.org");
        }
        TelegramProxyMode::Tor => {
            for &port in &cfg.tor_ports {
                if probe_socks5_to_telegram("127.0.0.1", port, None, probe_timeout).await {
                    warn!("connector: используется резервный Tor SOCKS5 на 127.0.0.1:{port}");
                    return Ok(ActiveTelegramTransport {
                        label: "tor",
                        proxy_uri: Some(format!("socks5://127.0.0.1:{port}")),
                        bridge: None,
                    });
                }
            }
            bail!("локальный Tor SOCKS5 недоступен");
        }
        TelegramProxyMode::AutoCascade => {
            // Шаг 1: Direct
            if probe_direct_tcp(probe_timeout).await {
                info!("connector: выбран прямой маршрут (Direct)");
                return Ok(ActiveTelegramTransport {
                    label: "direct",
                    proxy_uri: None,
                    bridge: None,
                });
            }

            // Шаг 2: Настроенный пользовательский SOCKS5 и сканируемые локальные порты
            if probe_socks5_to_telegram(&cfg.host, cfg.port, custom_auth, probe_timeout).await {
                info!(
                    "connector: найден рабочий SOCKS5 на {}:{}",
                    cfg.host, cfg.port
                );
                return Ok(ActiveTelegramTransport {
                    label: "socks5",
                    proxy_uri: Some(cfg.socks5_uri()?),
                    bridge: None,
                });
            }
            for &port in &cfg.scan_socks5_ports {
                if port == cfg.port && cfg.host == "127.0.0.1" {
                    continue;
                }
                if probe_socks5_to_telegram("127.0.0.1", port, None, probe_timeout).await {
                    info!("connector: найден локальный SOCKS5 на 127.0.0.1:{port}");
                    return Ok(ActiveTelegramTransport {
                        label: "socks5_local",
                        proxy_uri: Some(format!("socks5://127.0.0.1:{port}")),
                        bridge: None,
                    });
                }
            }

            // Шаг 3: Встроенный TG WS Proxy
            if let Ok(bridge) = start_local_ws_bridge(cfg.endpoint.clone()).await {
                let port = bridge.local_addr.port();
                if probe_socks5_to_telegram("127.0.0.1", port, None, probe_timeout).await {
                    let uri = bridge.socks5_uri();
                    info!("connector: поднят встроенный TG WS Proxy на {uri}");
                    return Ok(ActiveTelegramTransport {
                        label: "ws_proxy",
                        proxy_uri: Some(uri),
                        bridge: Some(bridge),
                    });
                }
                bridge.shutdown();
            }
            // Шаг 4: Опциональный системный VPN-юнит
            if let Some(ref unit) = cfg.vpn_systemd_unit
                && try_start_systemd_vpn(unit).await
            {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if probe_direct_tcp(probe_timeout).await {
                    info!("connector: маршрут восстановлен после запуска VPN '{unit}'");
                    return Ok(ActiveTelegramTransport {
                        label: "vpn_direct",
                        proxy_uri: None,
                        bridge: None,
                    });
                }
                if probe_socks5_to_telegram(&cfg.host, cfg.port, custom_auth, probe_timeout).await {
                    info!("connector: маршрут восстановлен через SOCKS5 VPN '{unit}'");
                    return Ok(ActiveTelegramTransport {
                        label: "vpn_socks5",
                        proxy_uri: Some(cfg.socks5_uri()?),
                        bridge: None,
                    });
                }
            }
            // Шаг 5: Крайний резерв — Tor
            if cfg.allow_tor_fallback {
                for &port in &cfg.tor_ports {
                    if probe_socks5_to_telegram("127.0.0.1", port, None, probe_timeout).await {
                        warn!(
                            "connector: все основные каналы недоступны, переключение на Tor (127.0.0.1:{port})"
                        );
                        return Ok(ActiveTelegramTransport {
                            label: "tor",
                            proxy_uri: Some(format!("socks5://127.0.0.1:{port}")),
                            bridge: None,
                        });
                    }
                }
            }
            bail!("ни один из 5 уровней каскада подключения к Telegram не смог установить связь")
        }
    }
}

/// Устойчивый цикл: резолвит транспорт, запускает сессию контура и повторяет её
/// с бэкоффом `next_reconnect_delay` при любой ошибке подключения или обработки.
pub async fn reconnect_loop<F, Fut>(
    cfg: &TelegramProxyConfig,
    label: &str,
    mut run_session: F,
) -> anyhow::Result<()>
where
    F: FnMut(ActiveTelegramTransport) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let mut attempt = 0u32;
    loop {
        match resolve_telegram_transport(cfg).await {
            Ok(transport) => {
                info!("connector: {label} подключён через {}", transport.label);
                attempt = 0;
                if let Err(err) = run_session(transport).await {
                    warn!("connector: {label} сессия завершилась ошибкой: {err:#}");
                }
            }
            Err(err) => {
                warn!("connector: {label} не смог выбрать транспорт: {err:#}");
            }
        }
        let delay = next_reconnect_delay(
            attempt,
            cfg.max_fast_reconnect_attempts,
            cfg.offline_retry_interval_secs,
        );
        attempt = attempt.saturating_add(1);
        info!(
            "connector: {label} повтор через {}с (попытка {attempt})",
            delay.as_secs()
        );
        tokio::time::sleep(delay).await;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn computes_exponential_then_30_min_backoff() {
        assert_eq!(next_reconnect_delay(0, 5, 1800), Duration::from_secs(5));
        assert_eq!(next_reconnect_delay(1, 5, 1800), Duration::from_secs(10));
        assert_eq!(next_reconnect_delay(2, 5, 1800), Duration::from_secs(20));
        assert_eq!(next_reconnect_delay(5, 5, 1800), Duration::from_secs(1800));
        assert_eq!(next_reconnect_delay(12, 5, 1800), Duration::from_secs(1800));
    }
}
