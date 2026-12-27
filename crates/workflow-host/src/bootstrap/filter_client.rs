//! The CLI never opens the live ledger. Send the exact query to the authenticated
//! loopback endpoint and return only its filter result, never the status snapshot.
use super::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const MAX: usize = 32 * 1024 * 1024;
const INVALID: &str = "本机查询响应无效或未授权";
fn valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn call(port: u16, identity: &str, post: Option<&str>) -> R<Value> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let timeout = Duration::from_secs(12);
    let mut stream = TcpStream::connect_timeout(&address, timeout).map_err(|_| "本机宿主未连接")?;
    stream.set_read_timeout(Some(timeout)).map_err(err)?;
    stream.set_write_timeout(Some(timeout)).map_err(err)?;
    let path = if post.is_some() {
        "POST /api/team"
    } else {
        "GET /api/status"
    };
    let body = post.unwrap_or_default();
    write!(stream,"{path} HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\n{identity}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).map_err(err)?;
    let mut response = Vec::new();
    stream
        .take(MAX as u64 + 1)
        .read_to_end(&mut response)
        .map_err(err)?;
    let (header, body) = std::str::from_utf8(&response)
        .ok()
        .filter(|s| s.len() <= MAX)
        .and_then(|s| s.split_once("\r\n\r\n"))
        .ok_or(INVALID)?;
    let mut lines = header.lines();
    let status = lines.next().ok_or(INVALID)?;
    if status.starts_with("HTTP/1.1 409 ") {
        return Err("查询范围、条件或游标已失效，请核对后重新查询".into());
    }
    if !status.starts_with("HTTP/1.1 200 ") {
        return Err(INVALID.into());
    }
    let mut length = None;
    let mut json = false;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(INVALID)?;
        match key.to_ascii_lowercase().as_str() {
            "content-length" if length.is_none() => {
                length = Some(value.trim().parse::<usize>().map_err(|_| INVALID)?)
            }
            "content-type"
                if !json && value.trim().split(';').next() == Some("application/json") =>
            {
                json = true
            }
            "content-type" | "content-length" | "transfer-encoding" | "content-encoding" => {
                return Err(INVALID.into());
            }
            _ => {}
        }
    }
    if !json || length != Some(body.len()) {
        return Err(INVALID.into());
    }
    serde_json::from_str(body).map_err(|_| INVALID.into())
}

pub(super) fn run(source: &str) -> R<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() > 65536 {
        return Err("查询内容过长".into());
    }
    team::filter::strict(&bytes)?;
    let query: Value = serde_json::from_slice(&bytes).map_err(|_| "请从标准输入提供查询对象")?;
    if !query.is_object() {
        return Err("请从标准输入提供查询对象".into());
    }
    let (port, headers) = if source == "--seat" {
        let port = std::env::var("WORKFLOW_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .ok_or("请核对岗位端口")?;
        let seat = std::env::var("WORKFLOW_SEAT")
            .ok()
            .filter(|s| valid(s))
            .ok_or("请核对岗位凭据")?;
        (port, format!("X-Workflow-Seat: {seat}"))
    } else {
        if !Path::new(source).is_absolute() || std::env::var_os("WORKFLOW_SEAT").is_some() {
            return Err("主控使用绝对运行路径，岗位查询请使用 --seat".into());
        }
        let cfg = Config::load(Path::new(source))?;
        if !valid(&cfg.access) {
            return Err(INVALID.into());
        }
        let key = format!("X-Workflow-Access: {}", cfg.access);
        let status = call(cfg.port, &key, None)?;
        if status["project"] != PROJECT || status["root"] != cfg.root || status["mode"] != cfg.mode
        {
            return Err(INVALID.into());
        }
        let token = status["token"]
            .as_str()
            .filter(|s| valid(s))
            .ok_or(INVALID)?;
        (cfg.port, format!("{key}\r\nX-Workflow-Token: {token}"))
    };
    let payload = json!({"area":"filter","body":query}).to_string();
    let reply = call(port, &headers, Some(&payload))?;
    let page = &reply["result"];
    if reply["ok"] != true
        || page["schema"] != 1
        || page["kind"] != query["kind"]
        || !page["rows"].is_array()
    {
        return Err(INVALID.into());
    }
    println!("{page}");
    Ok(())
}
