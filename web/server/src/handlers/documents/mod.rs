//! 对话产物通道。每条连接只绑定一个工作区和一段对话。
mod files;
mod frame;
mod office;

use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, State, WebSocketUpgrade,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use files::{Catalog, FileKind, Result, TextVersion};
use office::Office;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path as FilePath, PathBuf},
};
use tokio::sync::Semaphore;

use super::cron_artifacts::reveal_artifact;
use crate::infra::state::AppState;

const DISCONNECTED: &str = "文档预览出现异常，请重新打开文档。";

fn workbench_origin(headers: &HeaderMap, vite_url: &str) -> Option<String> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let url = reqwest::Url::parse(origin).ok()?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        || origin != url.origin().ascii_serialization()
    {
        return None;
    }
    // Vite 的 /rpc 代理改写 Host，保留浏览器的 Origin。
    (origin == format!("http://{host}")
        || (cfg!(debug_assertions) && origin == vite_url.trim_end_matches('/')))
    .then(|| origin.to_owned())
}

pub async fn connect(
    State(state): State<AppState>,
    Path((workspace, thread)): Path<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(status) = state.auth.check(&headers) {
        return status.into_response();
    }
    let Some(origin) = workbench_origin(&headers, &state.vite_url) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(entry) = state
        .store
        .list()
        .await
        .into_iter()
        .find(|w| w.id == workspace)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    static LIMIT: Semaphore = Semaphore::const_new(12);
    let Ok(permit) = LIMIT.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Ok(catalog) = Catalog::new(workspace, thread, entry.cwd.into()).await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let session = Session {
        catalog,
        origin,
        office: None,
        docs: HashMap::new(),
    };
    ws.max_message_size(25 * 1024 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            session.run(socket, state).await;
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Command {
    #[serde(rename = "type")]
    op: String,
    id: String,
    request: i64,
    path: Option<PathBuf>,
    read_only: Option<bool>,
    text: Option<String>,
    user: Option<String>,
}

struct Document {
    source: PathBuf,
    path: PathBuf,
    text: Option<TextVersion>,
}

struct Session {
    catalog: Catalog,
    origin: String,
    office: Option<Office>,
    docs: HashMap<String, Document>,
}

impl Session {
    async fn run(mut self, mut socket: WebSocket, state: AppState) {
        loop {
            let reply = tokio::select! {
                frame = socket.recv() => {
                    let Some(Ok(frame)) = frame else { break };
                    let data = match frame {
                        Message::Text(data) => data,
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    let Ok(mut cmd) = serde_json::from_str::<Command>(&data) else { break };
                    match self.dispatch(&state, &mut cmd).await {
                        Ok(Some(reply)) => reply,
                        Ok(None) => continue,
                        Err(message) => json!({"type":"error", "id":cmd.id, "request":cmd.request,
                                               "operation":cmd.op, "message":message}),
                    }
                }
                event = async { self.office.as_mut()?.next().await }, if self.office.is_some() => {
                    let Some(mut event) = event else { break };
                    if let Some(id) = event["id"].as_str() {
                        let Some(doc) = self.docs.get(id) else { continue };
                        if event["type"] == "opened" {
                            event["kind"] = json!(FileKind::of(&doc.path));
                        }
                        if let Some(copy) = event["copyPath"].as_str() {
                            if event["type"] != "saved" || !self.catalog.allow_copy(&doc.path, FilePath::new(copy)) {
                                break;
                            }
                        }
                    }
                    if event["type"] == "error" && event["operation"] == "save" {
                        event["message"] = json!("保存失败，已保留当前编辑内容。请检查原文件是否已被其他应用修改或占用。");
                    }
                    event
                }
            };
            if socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
        if let Some(office) = self.office.take() {
            office.shutdown().await;
        }
    }

    async fn dispatch(&mut self, state: &AppState, cmd: &mut Command) -> Result<Option<Value>> {
        let id = cmd.id.as_str();
        let req = cmd.request;
        if req <= 0
            || id.is_empty()
            || id.len() > 64
            || id.starts_with('_')
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("无效的文档编号。");
        }
        let mut message = json!({"type":cmd.op, "id":id, "request":req});
        let mut reply = None;
        match cmd.op.as_str() {
            "open" | "reveal" => {
                let source = cmd.path.take().ok_or("缺少文件路径。")?;
                let path = self.catalog.resolve(state, &source).await?;
                if cmd.op == "reveal" {
                    tokio::task::spawn_blocking(move || reveal_artifact(&path))
                        .await
                        .map_err(|_| "无法打开所在目录。")?
                        .map_err(|_| "无法打开所在目录。")?;
                    return Ok(Some(json!({"type":"revealed","id":id,"request":req})));
                }
                if self.docs.get(id).is_some_and(|doc| doc.path != path)
                    || (self.docs.len() >= 100 && !self.docs.contains_key(id))
                {
                    return Err("文档编号重复或打开的文档过多。");
                }
                let kind = FileKind::of(&path);
                if kind.is_text() {
                    let read_path = path.clone();
                    let (version, text) =
                        tokio::task::spawn_blocking(move || TextVersion::read(&read_path))
                            .await
                            .map_err(|_| "文本读取失败。")??;
                    self.docs.insert(
                        id.to_owned(),
                        Document {
                            source,
                            path,
                            text: Some(version),
                        },
                    );
                    return Ok(Some(
                        json!({"type":"opened","id":id,"request":req,"kind":kind,"text":text}),
                    ));
                }
                if !matches!(kind, FileKind::Office | FileKind::Csv) {
                    return Ok(Some(
                        json!({"type":"opened","id":id,"request":req,"kind":kind}),
                    ));
                }
                if self.office.is_none() {
                    let mut office = Office::launch(&self.origin)
                        .await
                        .map_err(|_| "暂时无法打开文档，请重启应用后再试。")?;
                    if let Some(user) = cmd
                        .user
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty() && u.len() <= 256)
                    {
                        office
                            .send(json!({"type":"user","user":user}))
                            .await
                            .map_err(|_| DISCONNECTED)?;
                    }
                    reply = Some(json!({"type":"listening","url":office.frame.url}));
                    self.office = Some(office);
                }
                message["path"] = json!(path);
                message["readOnly"] = json!(true);
                self.docs.insert(
                    id.to_owned(),
                    Document {
                        source,
                        path,
                        text: None,
                    },
                );
            }
            "close" => {
                if self.docs.remove(id).is_none_or(|doc| doc.text.is_some()) {
                    return Ok(None);
                }
            }
            "save" | "readonly" | "commit" | "cancel" => {
                let doc = self.docs.get_mut(id).ok_or("文档已关闭。")?;
                // 该版本转换器导出中文 CSV 会丢字，始终保持宿主只读，禁止授权写入。
                if FileKind::of(&doc.path) == FileKind::Csv {
                    return Err("CSV 仅支持预览。");
                }
                if cmd.op == "readonly" {
                    message["readOnly"] = json!(cmd.read_only.unwrap_or(true));
                }
                if cmd.op == "save" || (cmd.op == "readonly" && cmd.read_only == Some(false)) {
                    if self.catalog.resolve(state, &doc.source).await? != doc.path {
                        return Err("文件位置发生变化，未保存。");
                    }
                }
                if let Some(mut version) = doc.text.clone() {
                    if cmd.op != "save" {
                        return Err("无效的文本操作。");
                    }
                    let content = cmd.text.take().ok_or("缺少要保存的文本。")?;
                    let cwd = self.catalog.cwd.clone();
                    let path = doc.path.clone();
                    doc.text = Some(
                        tokio::task::spawn_blocking(move || {
                            version.write(&cwd, &path, content)?;
                            Result::Ok(version)
                        })
                        .await
                        .map_err(|_| "文本保存失败。")??,
                    );
                    return Ok(Some(json!({"type":"saved","id":id,"request":req})));
                }
            }
            _ => return Err("不支持的文档操作。"),
        }
        self.office
            .as_mut()
            .ok_or(DISCONNECTED)?
            .send(message)
            .await
            .map_err(|_| DISCONNECTED)?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_local_workbench_or_its_dev_server_may_connect() {
        let mut headers = HeaderMap::new();
        let vite = "http://127.0.0.1:5173";
        headers.insert(header::HOST, "127.0.0.1:21956".parse().unwrap());
        assert!(workbench_origin(&headers, vite).is_none());
        headers.insert(header::ORIGIN, vite.parse().unwrap());
        assert_eq!(
            workbench_origin(&headers, vite).is_some(),
            cfg!(debug_assertions)
        );
        let origin = "http://127.0.0.1:21956";
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        assert_eq!(workbench_origin(&headers, vite).as_deref(), Some(origin));
        for origin in [
            "null",
            "http://127.0.0.1:1234",
            "http://127.0.0.1:21956/path",
            "http://example.org",
        ] {
            headers.insert(header::ORIGIN, origin.parse().unwrap());
            assert!(workbench_origin(&headers, vite).is_none());
        }
    }
}
