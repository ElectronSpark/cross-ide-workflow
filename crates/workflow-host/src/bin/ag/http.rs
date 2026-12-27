//! 只向固定回环地址发送一次 POST。禁止重定向、分块、编码及原始错误回显。
use super::{Binding, INVALID, LIMIT, OFFLINE, Outcome, REJECTED, Value};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const HEADER: usize = 16 * 1024;
const RESPONSE: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(4);

fn response_frame(bytes: &[u8]) -> Option<(usize, bool)> {
    let mut headers = std::str::from_utf8(bytes).ok()?.split("\r\n");
    let status = headers.next()?;
    let rejected = status.starts_with("HTTP/1.1 409 ");
    if !rejected && !status.starts_with("HTTP/1.1 200 ") {
        return None;
    }
    let mut length = None;
    let mut mime = None;
    for h in headers {
        let (k, v) = h.split_once(':')?;
        if k.is_empty() || k.trim() != k {
            return None;
        }
        match k.to_ascii_lowercase().as_str() {
            "content-length"
                if length.is_none() && v.trim().bytes().all(|c| c.is_ascii_digit()) =>
            {
                length = Some(v.trim().parse::<usize>().ok()?);
            }
            "content-type" if mime.is_none() => mime = Some(v.split(';').next()?.trim()),
            "content-type" | "content-length" | "content-encoding" | "transfer-encoding" => {
                return None;
            }
            _ => {}
        }
    }
    length
        .filter(|&n| {
            n <= RESPONSE && mime.is_some_and(|s| s.eq_ignore_ascii_case("application/json"))
        })
        .map(|n| (n, rejected))
}

fn exchange(b: &Binding, body: &str) -> Option<Outcome> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, b.port));
    let start = Instant::now();
    let mut socket = TcpStream::connect_timeout(&addr, TIMEOUT).ok()?;
    let request = format!(
        "POST /api/team HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\n\
        X-Workflow-Seat: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
        Connection: close\r\n\r\n{body}",
        b.seat,
        body.len()
    );
    let mut remaining = request.as_bytes();
    while !remaining.is_empty() {
        socket
            .set_write_timeout(Some(TIMEOUT.checked_sub(start.elapsed())?))
            .ok()?;
        let n = socket.write(remaining).ok()?;
        if n == 0 {
            return None;
        }
        remaining = &remaining[n..];
    }
    let mut buffer = [0u8; 8192];
    let mut bytes = Vec::new();
    let mut frame = None;
    loop {
        socket
            .set_read_timeout(Some(TIMEOUT.checked_sub(start.elapsed())?))
            .ok()?;
        let n = socket.read(&mut buffer).ok()?;
        if n == 0 {
            return None;
        }
        let scan = bytes.len().saturating_sub(3);
        bytes.extend_from_slice(&buffer[..n]);
        if frame.is_none() {
            let Some(index) = bytes[scan..].windows(4).position(|w| w == b"\r\n\r\n") else {
                if bytes.len() > HEADER {
                    return None;
                }
                continue;
            };
            let end = scan + index;
            if end > HEADER {
                return None;
            }
            let (length, rejected) = response_frame(&bytes[..end])?;
            frame = Some((end + 4, length, rejected));
        }
        let (offset, length, rejected) = frame?;
        if bytes.len() > offset + length {
            return None;
        }
        if bytes.len() == offset + length {
            if rejected {
                return Some(Err(REJECTED));
            }
            let mut reply: Value = serde_json::from_slice(&bytes[offset..]).ok()?;
            return (reply["ok"] == true && reply["result"].is_object())
                .then(|| Ok(reply["result"].take()));
        }
    }
}

pub(super) fn post(b: &Binding, request: Value) -> Outcome {
    let body = request.to_string();
    if body.len() > LIMIT {
        return Err(INVALID);
    }
    let value = exchange(b, &body).ok_or(OFFLINE)??;
    if value.to_string().contains(&b.seat) {
        return Err(OFFLINE);
    }
    Ok(value)
}

#[cfg(test)]
#[test]
fn only_single_bounded_json_frame() {
    let h =
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 23";
    assert_eq!(response_frame(h.as_bytes()), Some((23, false)));
    assert_eq!(
        response_frame(h.replace("200 OK", "409 Conflict").as_bytes()),
        Some((23, true))
    );
    for bad in [
        h.replace("200", "302"),
        h.replace("json", "html"),
        h.replace("23", "2097153"),
        format!("{h}\r\nContent-Length: 23"),
        format!("{h}\r\nTransfer-Encoding: chunked"),
        format!("{h}\r\nContent-Encoding: gzip"),
    ] {
        assert_eq!(response_frame(bad.as_bytes()), None);
    }
}
