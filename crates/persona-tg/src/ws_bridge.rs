// SPDX-FileCopyrightText: 2026 Valeria Fadeeva <valeria.fadeeva.me+melawy@gmail.com>
// SPDX-License-Identifier: AGPL-3.0-or-later
// This file is part of persona-chat-platform; the full license text is in the LICENSE
// file and at <https://gnu.org>.

//! Встроенный локальный SOCKS5 -> TG WS Proxy мост (`127.0.0.1:0` -> `wss://kws{1..5}.web.telegram.org/apiws`).
//! Перехватывает подключения к IP-подсетям дата-центров Telegram и оборачивает MTProto-поток
//! в стандартный TLS WebSocket на порту 443.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};
use tracing::{debug, warn};

/// Определить номер дата-центра Telegram (`1..=5`) по IP-адресу назначения.
/// Возвращает `None`, если адрес не принадлежит известным подсетям DC Telegram.
pub fn resolve_telegram_dc(ip: IpAddr) -> Option<u8> {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            // 149.154.160.0/20 (149.154.160.0 .. 149.154.175.255)
            if oct[0] == 149 && oct[1] == 154 && (160..=175).contains(&oct[2]) {
                return Some(match (oct[2], oct[3]) {
                    // Известные адреса DC1/DC3 и DC2/DC4 лежат в одной /20-сети,
                    // поэтому для 167 и 175 важен последний октет.
                    (175, 100) => 3,
                    (175, _) => 1,
                    (167, 91) => 4,
                    (167, _) => 2,
                    (160..=163, _) => 1,
                    (164..=166, _) => 2,
                    (168..=171, _) => 3,
                    (172..=174, _) => 4,
                    _ => 2,
                });
            }
            // 91.108.4.0/22, 91.108.8.0/22, 91.108.12.0/22, 91.108.16.0/22, 91.108.20.0/22, 91.108.56.0/22
            if oct[0] == 91 && oct[1] == 108 {
                return Some(match oct[2] {
                    4..=7 => 5,
                    8..=11 => 3,
                    12..=15 => 1,
                    16..=19 => 4,
                    20..=23 => 2,
                    56..=59 => 2,
                    _ => 2,
                });
            }
            // 185.76.151.0/24
            if oct[0] == 185 && oct[1] == 76 && oct[2] == 151 {
                return Some(2);
            }
            None
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            // 2001:b28:f23d::/48, 2001:b28:f23f::/48, 2001:67c:4e8::/48
            if seg[0] == 0x2001 && seg[1] == 0x0b28 {
                return Some(match seg[2] {
                    0xf23d => 2,
                    0xf23f => 4,
                    _ => 2,
                });
            }
            if seg[0] == 0x2001 && seg[1] == 0x067c && seg[2] == 0x04e8 {
                return Some(2);
            }
            None
        }
    }
}

/// Запущенный локальный SOCKS5-мост в Telegram WebSocket.
pub struct WsBridgeHandle {
    pub local_addr: SocketAddr,
    task: JoinHandle<()>,
}

impl WsBridgeHandle {
    pub fn socks5_uri(&self) -> String {
        format!("socks5://{}", self.local_addr)
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

/// Поднять локальный SOCKS5-сервер на `127.0.0.1:0`, транслирующий подключения к DC Telegram
/// в `wss://kws{dc}.web.telegram.org{endpoint}`.
pub async fn start_local_ws_bridge(endpoint: String) -> anyhow::Result<WsBridgeHandle> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .context("не удалось привязать локальный порт для TG WS Bridge")?;
    let local_addr = listener.local_addr()?;
    let ep = Arc::new(if endpoint.starts_with('/') {
        endpoint
    } else {
        format!("/{endpoint}")
    });

    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _peer)) = listener.accept().await else {
                continue;
            };
            let ep_clone = Arc::clone(&ep);
            tokio::spawn(async move {
                if let Err(err) = handle_socks5_client(stream, &ep_clone).await {
                    debug!("ws_bridge: соединение завершено: {err:#}");
                }
            });
        }
    });

    Ok(WsBridgeHandle { local_addr, task })
}

enum TargetEndpoint {
    Ip(SocketAddr),
    Domain(String, u16),
}

async fn handle_socks5_client(mut client: TcpStream, endpoint: &str) -> anyhow::Result<()> {
    // 1. SOCKS5 Greeting: [VER=5, NMETHODS, METHODS...]
    let mut header = [0u8; 2];
    client.read_exact(&mut header).await?;
    if header[0] != 0x05 {
        bail!("неподдерживаемая версия SOCKS: {}", header[0]);
    }
    let nmethods = usize::from(header[1]);
    let mut methods = vec![0u8; nmethods];
    client.read_exact(&mut methods).await?;
    // Отвечаем: метод 0x00 (No Authentication Required)
    client.write_all(&[0x05, 0x00]).await?;

    // 2. SOCKS5 Request: [VER=5, CMD=1(CONNECT), RSV=0, ATYP, DST.ADDR, DST.PORT]
    let mut req = [0u8; 4];
    client.read_exact(&mut req).await?;
    if req[0] != 0x05 || req[1] != 0x01 {
        let _ = client
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        bail!("поддерживается только команда SOCKS5 CONNECT");
    }

    let target = match req[3] {
        0x01 => {
            // IPv4
            let mut addr = [0u8; 4];
            client.read_exact(&mut addr).await?;
            let port = client.read_u16().await?;
            TargetEndpoint::Ip(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(addr)), port))
        }
        0x03 => {
            // Domain name
            let len = usize::from(client.read_u8().await?);
            let mut domain_bytes = vec![0u8; len];
            client.read_exact(&mut domain_bytes).await?;
            let port = client.read_u16().await?;
            let domain =
                String::from_utf8(domain_bytes).context("некорректное доменное имя в SOCKS5")?;
            TargetEndpoint::Domain(domain, port)
        }
        0x04 => {
            // IPv6
            let mut addr = [0u8; 16];
            client.read_exact(&mut addr).await?;
            let port = client.read_u16().await?;
            TargetEndpoint::Ip(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(addr)), port))
        }
        other => {
            let _ = client
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            bail!("неизвестный тип адреса SOCKS5: {other}");
        }
    };

    // Если адрес принадлежит DC Telegram -> заворачиваем в wss://kws{dc}.web.telegram.org{endpoint}
    if let TargetEndpoint::Ip(sock_addr) = &target
        && let Some(dc) = resolve_telegram_dc(sock_addr.ip())
    {
        let ws_url = format!("wss://kws{dc}.web.telegram.org{endpoint}");
        let mut request = ws_url
            .as_str()
            .into_client_request()
            .context("ошибка формирования WS-запроса")?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("binary"));

        let (ws_stream, _) = match connect_async(request).await {
            Ok(conn) => conn,
            Err(err) => {
                let _ = client
                    .write_all(&[0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
                return Err(err).with_context(|| format!("не удалось подключиться к {ws_url}"));
            }
        };

        // Подтверждаем успешное SOCKS5-соединение
        client
            .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await?;

        let (mut tcp_read, mut tcp_write) = client.into_split();
        let (mut ws_write, mut ws_read) = ws_stream.split();

        let to_ws = tokio::spawn(async move {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let n = match tcp_read.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                if ws_write
                    .send(Message::Binary(buf[..n].to_vec().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            let _ = ws_write.close().await;
        });

        let from_ws = tokio::spawn(async move {
            while let Some(Ok(msg)) = ws_read.next().await {
                match msg {
                    Message::Binary(data) => {
                        if tcp_write.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            let _ = tcp_write.shutdown().await;
        });

        let _ = tokio::join!(to_ws, from_ws);
        return Ok(());
    }

    // Для остальных адресов (например, api.telegram.org) — прямое TCP-проксирование
    let mut remote = match target {
        TargetEndpoint::Ip(addr) => TcpStream::connect(addr).await,
        TargetEndpoint::Domain(host, port) => TcpStream::connect((host.as_str(), port)).await,
    }
    .map_err(|err| {
        warn!("ws_bridge: ошибка прямого подключения к цели: {err}");
        err
    })?;

    client
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_telegram_dc_subnets_accurately() {
        assert_eq!(
            resolve_telegram_dc(IpAddr::V4(Ipv4Addr::new(149, 154, 175, 50))),
            Some(1)
        );
        assert_eq!(
            resolve_telegram_dc(IpAddr::V4(Ipv4Addr::new(149, 154, 167, 51))),
            Some(2)
        );
        assert_eq!(
            resolve_telegram_dc(IpAddr::V4(Ipv4Addr::new(91, 108, 56, 130))),
            Some(2)
        );
        assert_eq!(
            resolve_telegram_dc(IpAddr::V4(Ipv4Addr::new(91, 108, 4, 200))),
            Some(5)
        );
        assert_eq!(
            resolve_telegram_dc(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))),
            None
        );
    }
}
