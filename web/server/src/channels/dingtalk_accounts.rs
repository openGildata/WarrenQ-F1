//! 钉钉账号存储：`web-dingtalk-accounts.json`（与 `channels_file` 同目录）。
//!
//! 源 `extensions/dingtalk/src/config/accounts.ts` 的 Rust 平替（仅落盘/索引语义）。
//! `client_secret` 只存服务端文件，公开列表自动剥离，API 永不回显。

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::types::now_ms;

/// 落盘账号（服务端内部用，含 secret）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredDingtalkAccount {
    pub account_id: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// 公开账号（`GET /api/channels/dingtalk/accounts` 用，无 secret）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DingtalkAccountPublic {
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    pub connected: bool,
}

impl From<&StoredDingtalkAccount> for DingtalkAccountPublic {
    fn from(s: &StoredDingtalkAccount) -> Self {
        Self {
            account_id: s.account_id.clone(),
            client_id: if s.client_id.trim().is_empty() {
                None
            } else {
                Some(mask_client_id(&s.client_id))
            },
            connected: s
                .client_secret
                .as_deref()
                .map(|t| !t.trim().is_empty())
                .unwrap_or(false),
        }
    }
}

/// clientId 脱敏：按**字符**取前 4 位，避免多字节字符被 `&t[..4]` 切在字符中间 panic。
fn mask_client_id(raw: &str) -> String {
    let t = raw.trim();
    if t.chars().count() <= 8 {
        return "***".to_string();
    }
    let head: String = t.chars().take(4).collect();
    format!("{head}***")
}

/// JSON 文件存储，常驻内存，写操作同步落盘（沿用 `binding_store.rs` 模式）。
pub struct DingtalkAccountStore {
    file: PathBuf,
    inner: tokio::sync::RwLock<HashMap<String, StoredDingtalkAccount>>,
}

impl DingtalkAccountStore {
    pub fn new(file: PathBuf) -> Self {
        let mut map = HashMap::new();
        for a in load_accounts(&file) {
            map.insert(a.account_id.clone(), a);
        }
        tracing::info!(
            "loaded {} dingtalk accounts from {}",
            map.len(),
            file.display()
        );
        Self {
            file,
            inner: tokio::sync::RwLock::new(map),
        }
    }

    pub async fn list_public(&self) -> Vec<DingtalkAccountPublic> {
        let mut out: Vec<DingtalkAccountPublic> = self
            .inner
            .read()
            .await
            .values()
            .map(DingtalkAccountPublic::from)
            .collect();
        out.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        out
    }

    pub async fn get(&self, account_id: &str) -> Option<StoredDingtalkAccount> {
        self.inner.read().await.get(account_id).cloned()
    }

    pub async fn upsert(&self, mut acc: StoredDingtalkAccount) {
        if acc.created_at.is_none() {
            acc.created_at = Some(now_ms().to_string());
        }
        let mut map = self.inner.write().await;
        map.insert(acc.account_id.clone(), acc);
        save_accounts(&self.file, &map);
    }

    pub async fn remove(&self, account_id: &str) -> bool {
        let mut map = self.inner.write().await;
        let existed = map.remove(account_id).is_some();
        if existed {
            save_accounts(&self.file, &map);
        }
        existed
    }
}

fn load_accounts(path: &std::path::Path) -> Vec<StoredDingtalkAccount> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    if let Ok(list) = serde_json::from_slice::<Vec<StoredDingtalkAccount>>(&bytes) {
        return list;
    }
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| {
            v.get("accounts")
                .cloned()
                .and_then(|b| serde_json::from_value::<Vec<StoredDingtalkAccount>>(b).ok())
        })
        .unwrap_or_default()
}

fn save_accounts(path: &std::path::Path, map: &HashMap<String, StoredDingtalkAccount>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut list: Vec<&StoredDingtalkAccount> = map.values().collect();
    list.sort_by(|a, b| a.account_id.cmp(&b.account_id));
    let text = match serde_json::to_string_pretty(&list) {
        Ok(t) => t,
        Err(err) => {
            tracing::error!("dingtalk accounts 序列化失败（未写盘）：{err}");
            return;
        }
    };
    // 写盘失败必须留日志：静默吞掉会让「注册成功」与「重启后账号消失」同时成立。
    if let Err(err) = std::fs::write(path, text) {
        tracing::error!("dingtalk accounts 写盘失败 {}：{err}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：多字节 clientId 曾用 `&t[..4]` 直接 panic（char boundary）。
    #[test]
    fn mask_client_id_handles_multibyte() {
        assert_eq!(mask_client_id("dingabcdef"), "ding***");
        // 中文字符不得 panic（按字符计长，不按字节）
        assert_eq!(mask_client_id("钉钉应用标识一二三四"), "钉钉应用***");
        // 长度不足（按字符）走全掩码
        assert_eq!(mask_client_id("短标识"), "***");
    }
}
