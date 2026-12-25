use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Online/max player counts returned by Minecraft Server List Ping (SLP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerCount {
    pub online: u32,
    pub max: u32,
}

#[derive(Debug, Deserialize)]
struct SlpResponse {
    players: Option<SlpPlayers>,
}

#[derive(Debug, Deserialize)]
struct SlpPlayers {
    online: u32,
    max: u32,
}

/// Perform a lightweight Minecraft 1.7+ Server List Ping against `127.0.0.1:<port>`.
pub async fn ping_localhost_players(port: u16, timeout: Duration) -> Option<PlayerCount> {
    tokio::time::timeout(timeout, ping_inner(port)).await.ok()?
}

async fn ping_inner(port: u16) -> Option<PlayerCount> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;

    // Handshake packet (ID 0x00)
    let mut handshake = Vec::new();
    write_varint(&mut handshake, 0x00); // Packet ID
    write_varint(&mut handshake, 767); // Protocol version
    write_string(&mut handshake, "127.0.0.1");
    handshake.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut handshake, 1); // Next state = Status

    send_packet(&mut stream, &handshake).await.ok()?;

    // Status request packet (ID 0x00, empty payload)
    send_packet(&mut stream, &[0x00]).await.ok()?;

    // Read status response packet
    let _packet_len = read_varint(&mut stream).await.ok()?;
    let packet_id = read_varint(&mut stream).await.ok()?;
    if packet_id != 0x00 {
        return None;
    }
    let json_len = read_varint(&mut stream).await.ok()?;
    if json_len <= 0 || json_len > 262_144 {
        return None;
    }
    let mut buf = vec![0u8; json_len as usize];
    stream.read_exact(&mut buf).await.ok()?;
    let parsed: SlpResponse = serde_json::from_slice(&buf).ok()?;
    let players = parsed.players?;
    Some(PlayerCount {
        online: players.online,
        max: players.max,
    })
}

async fn send_packet(stream: &mut TcpStream, payload: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(payload.len() + 5);
    write_varint(&mut frame, payload.len() as i32);
    frame.extend_from_slice(payload);
    stream.write_all(&frame).await?;
    stream.flush().await
}

fn write_string(buf: &mut Vec<u8>, s: &str) {
    write_varint(buf, s.len() as i32);
    buf.extend_from_slice(s.as_bytes());
}

fn write_varint(buf: &mut Vec<u8>, mut value: i32) {
    loop {
        let mut temp = (value & 0x7f) as u8;
        value = ((value as u32) >> 7) as i32;
        if value != 0 {
            temp |= 0x80;
        }
        buf.push(temp);
        if value == 0 {
            break;
        }
    }
}

async fn read_varint(stream: &mut TcpStream) -> std::io::Result<i32> {
    let mut num_read = 0u32;
    let mut result = 0i32;
    loop {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await?;
        let val = (byte[0] & 0x7f) as i32;
        result |= val << (7 * num_read);
        num_read += 1;
        if num_read > 5 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "VarInt too big",
            ));
        }
        if (byte[0] & 0x80) == 0 {
            break;
        }
    }
    Ok(result)
}
