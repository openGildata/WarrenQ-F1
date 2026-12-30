//! 为本机编辑器分配独立来源。只允许当前工作台嵌入入口页，保留宿主的会话校验。
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    response::Response,
    Router,
};
use std::{io, net::SocketAddrV4, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};

use crate::infra::auth::subtle_equal;

#[derive(Clone)]
struct Relay {
    client: reqwest::Client,
    local: String,
    host: String,
    secret: String,
    ancestors: HeaderValue,
}

pub(super) struct Frame {
    pub url: String,
    task: JoinHandle<()>,
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn parse_entry(url: &str) -> Option<(SocketAddrV4, &str)> {
    let (address, key) = url.strip_prefix("http://")?.split_once("/#")?;
    let addr = address.parse::<SocketAddrV4>().ok()?;
    (addr.ip().octets() == [127, 0, 0, 1]
        && addr.port() != 0
        && key.len() == 64
        && key.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some((addr, key))
}

impl Frame {
    pub async fn start(url: &str, parent: &str) -> io::Result<Self> {
        let (address, key) = parse_entry(url).ok_or(io::ErrorKind::InvalidData)?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local = listener.local_addr()?.to_string();
        let url = format!("http://{local}/#{key}");
        let relay = Relay {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(90))
                .build()
                .map_err(io::Error::other)?,
            local,
            host: format!("http://{address}"),
            secret: key.to_owned(),
            ancestors: HeaderValue::from_str(&format!("frame-ancestors {parent}"))
                .map_err(io::Error::other)?,
        };
        let app = Router::new().fallback(forward).with_state(relay);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { url, task })
    }
}

async fn forward(State(relay): State<Relay>, req: Request) -> Result<Response, StatusCode> {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    let api = parts.uri.path().starts_with("/api/");
    let entry = matches!(parts.uri.path(), "/" | "/index.html");
    if headers
        .get(header::HOST)
        .is_none_or(|v| v != relay.local.as_str())
        || headers
            .get(header::ORIGIN)
            .is_some_and(|v| v != format!("http://{}", relay.local).as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if !matches!(parts.method, Method::GET | Method::HEAD) && !(api && parts.method == Method::POST)
    {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }

    // 路径只拼到本次子进程的固定端口，不转发工作台的凭据、Cookie 或代理头。
    let path = parts
        .uri
        .path_and_query()
        .ok_or(StatusCode::BAD_REQUEST)?
        .as_str();
    let mut request = relay
        .client
        .request(parts.method, format!("{}{path}", relay.host));
    if api {
        let key = headers
            .get("x-office-session")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        if !subtle_equal(key, &relay.secret) {
            return Err(StatusCode::FORBIDDEN);
        }
        request = request
            .header("x-office-session", key)
            .header(header::ORIGIN, &relay.host);
        if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        request = request.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let upstream = request.send().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let mut result = Response::builder().status(upstream.status());
    let out = result.headers_mut().ok_or(StatusCode::BAD_GATEWAY)?;
    for (name, value) in upstream.headers() {
        if !matches!(*name, header::CONNECTION | header::TRANSFER_ENCODING) {
            out.insert(name, value.clone());
        }
    }
    if entry {
        // 宿主默认只允许同源框架。独立端口下改为精确匹配父页面的来源。
        out.remove(header::X_FRAME_OPTIONS);
        out.insert(header::CONTENT_SECURITY_POLICY, relay.ancestors);
    }
    result
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_accept_this_host_protocol() {
        let key = "A".repeat(64);
        assert!(parse_entry(&format!("http://127.0.0.1:31000/#{key}")).is_some());
        for bad in [
            "http://example.com:80/",
            "http://127.0.0.1:0/",
            "http://127.0.0.1:80/path/",
            "http://user@127.0.0.1:80/",
            "http://127.0.0.1:80/?x=1/",
        ] {
            assert!(parse_entry(&format!("{bad}#{key}")).is_none());
        }
        assert!(parse_entry("http://127.0.0.1:80/#1").is_none());
    }
}
