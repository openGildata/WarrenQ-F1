use std::time::Duration;

use aws_lc_rs::cipher::{EncryptionContext, PaddedBlockEncryptingKey, UnboundCipherKey, AES_128};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{redirect::Policy, Client, Url};
use rsa::{
    pkcs8::DecodePublicKey,
    rand_core::{OsRng, RngCore},
    Pkcs1v15Encrypt, RsaPublicKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::infra::state::AppState;

const TEST_ORIGIN: &str = "http://10.106.0.94:8000";
const PRODUCTION_ORIGIN: &str = "https://ft.gildata.com";
const AUTH_USER_PATH: &str = "/usercenter/authuser";
const PRODUCT_CODE: &str = "WarrenQ_API";
const PLATFORM_TYPE: &str = "XFPC";
const CLIENT_VERSION: &str = "1.0.0";
const TEST_SERVER_NUM: &str = "ServerList_Test1";
const PRODUCTION_SERVER_NUM: &str = "ServerList_Test0";
const AES_IV: [u8; 16] = *br"L+\~f4,Ir)b$=pkf";

#[derive(Clone)]
pub struct ZdLoginService {
    origin: String,
    server_num: &'static str,
    client: Client,
}

impl ZdLoginService {
    pub fn from_env() -> Result<Self, String> {
        // 双开关成对：未显式配时按 BASE 猜，避免测试签发打生产校验跨对 401。
        // 壳/单窗启动器已同源透传显式值，这里只是防漏兜底（直起 web-server 场景）。
        let login_env = match std::env::var("GILDATA_LOGIN_ENV") {
            Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
            _ => {
                let base = std::env::var("GILDATA_BASE_URL").unwrap_or_default();
                if base.contains("pure.warrenq.com") || base.contains("api.gildata.com") {
                    "production".to_string()
                } else {
                    "test".to_string()
                }
            }
        };
        let (origin, server_num) = match login_env.as_str() {
            "production" => (PRODUCTION_ORIGIN, PRODUCTION_SERVER_NUM),
            "test" => (TEST_ORIGIN, TEST_SERVER_NUM),
            _ => return Err("GILDATA_LOGIN_ENV must be test or production".into()),
        };
        Self::new(origin, server_num)
            .map_err(|error| format!("failed to build Gildata login client: {error}"))
    }

    fn new(origin: &str, server_num: &'static str) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            origin: origin.to_owned(),
            server_num,
            client,
        })
    }

    async fn login(&self, request: LoginRequest) -> Result<LoginResult, LoginError> {
        let login_name = request.login_name.trim();
        let valid = match (&request.password, &request.check_code) {
            (Some(password), None) => !login_name.is_empty() && !password.is_empty(),
            (None, Some(code)) => is_mobile(login_name) && is_digits(code, 6),
            _ => false,
        };
        if !valid {
            return Err(LoginError::bad_request(
                "请填写账号密码或正确的手机号和验证码",
            ));
        }

        let url = format!("{}{AUTH_USER_PATH}/zd/serverlist", self.origin);
        let server_list = read_response(
            self.client.post(url).json(&json!({
                "ServerNum": self.server_num,
                "ProductCode": PRODUCT_CODE,
                "PlatformType": PLATFORM_TYPE,
            })),
            "获取登录服务器列表失败",
        )
        .await?;
        if server_list.code() != Some(200) {
            return Err(LoginError::upstream("获取登录服务器列表失败"));
        }
        let rsa_key = server_list.data["rsakey"]
            .as_str()
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| LoginError::upstream("登录服务器未返回有效的 RSA 公钥"))?;
        let target = server_list.data["serverlist"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|server| matches!(server["name"].as_str(), Some("Login" | "登录")))
            .filter_map(|server| server["value"].as_str())
            .find_map(|base| login_target(base, self.origin.starts_with("https://")))
            .unwrap_or_else(|| format!("{}{AUTH_USER_PATH}/zd/login", self.origin));

        let payload = LoginPayload {
            login_name,
            password: request.password.as_deref(),
            check_code: request.check_code.as_deref(),
            product_code: PRODUCT_CODE,
            platform_type: PLATFORM_TYPE,
            client_version: CLIENT_VERSION,
        };
        let encrypted = encrypt_login(&payload, rsa_key)
            .map_err(|_| LoginError::upstream("无法加密登录请求，请稍后重试"))?;
        let response = read_response(
            self.client.post(target).json(&encrypted),
            "登录服务暂不可用",
        )
        .await?;
        let code = response.code();
        let notice = match code {
            Some(200 | 201) => None,
            Some(50011) => Some("登录成功，请完善用户信息"),
            _ => {
                let message = match code {
                    Some(401 | 402) => "用户名或密码错误",
                    Some(403) => "用户无该产品权限",
                    Some(404) => "用户产品权限已过期",
                    Some(405) => "绑定机器数超过限制",
                    Some(50048) => "验证码错误",
                    _ => response.message("登录失败，请稍后重试"),
                };
                return Err(LoginError::bad_request(message));
            }
        };
        let access_token = response.data["access_token"]
            .as_str()
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| LoginError::upstream("登录服务未返回访问令牌"))?;
        Ok(LoginResult {
            access_token: access_token.to_owned(),
            notice,
        })
    }

    async fn send_sms(&self, request: SmsRequest) -> Result<(), LoginError> {
        let mobile = request.mobile.trim();
        if !is_mobile(mobile) {
            return Err(LoginError::bad_request("请输入正确的手机号"));
        }
        let url = format!("{}{AUTH_USER_PATH}/checkcodeget", self.origin);
        let response = read_response(
            self.client
                .post(url)
                .header(reqwest::header::ACCEPT, "*/*")
                .header(reqwest::header::ORIGIN, &self.origin)
                .header(
                    reqwest::header::REFERER,
                    format!("{}/web/web/", self.origin),
                )
                .json(&json!({
                    "checkWay": "1",
                    "messageType": "0",
                    "mobile": mobile,
                    "checkCode": "",
                    "productCode": "GFT3",
                    "clientVersion": null,
                })),
            "验证码发送失败，请稍后重试",
        )
        .await?;
        let success = response
            .code()
            .map_or(response.success == Some(true), |code| {
                matches!(code, 0 | 200)
            });
        if success {
            Ok(())
        } else {
            Err(LoginError::bad_request(
                response.message("验证码发送失败，请稍后重试"),
            ))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    login_name: String,
    password: Option<String>,
    check_code: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoginPayload<'a> {
    login_name: &'a str,
    password: Option<&'a str>,
    check_code: Option<&'a str>,
    product_code: &'static str,
    platform_type: &'static str,
    client_version: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResult {
    access_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<&'static str>,
}

#[derive(Deserialize)]
pub struct SmsRequest {
    mobile: String,
}

#[derive(Deserialize)]
struct UpstreamResponse {
    #[serde(default)]
    code: Value,
    success: Option<bool>,
    msg: Option<String>,
    message: Option<String>,
    #[serde(default)]
    data: Value,
}

impl UpstreamResponse {
    fn code(&self) -> Option<i64> {
        self.code
            .as_i64()
            .or_else(|| self.code.as_str()?.parse().ok())
    }

    fn message<'a>(&'a self, fallback: &'a str) -> &'a str {
        self.msg
            .as_deref()
            .or(self.message.as_deref())
            .filter(|message| !message.trim().is_empty())
            .unwrap_or(fallback)
    }
}

pub struct LoginError(StatusCode, String);

impl LoginError {
    fn bad_request(message: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, message.to_owned())
    }

    fn upstream(message: &str) -> Self {
        Self(StatusCode::BAD_GATEWAY, message.to_owned())
    }
}

impl axum::response::IntoResponse for LoginError {
    fn into_response(self) -> axum::response::Response {
        (self.0, Json(json!({ "message": self.1 }))).into_response()
    }
}

async fn read_response(
    request: reqwest::RequestBuilder,
    fallback: &str,
) -> Result<UpstreamResponse, LoginError> {
    let response = request
        .send()
        .await
        .map_err(|_| LoginError::upstream(fallback))?;
    let status = response.status();
    let body: UpstreamResponse = response
        .json()
        .await
        .map_err(|_| LoginError::upstream(fallback))?;
    if status.is_success() {
        Ok(body)
    } else if status.is_client_error() {
        Err(LoginError::bad_request(body.message(fallback)))
    } else {
        Err(LoginError::upstream(fallback))
    }
}

fn login_target(base: &str, https_only: bool) -> Option<String> {
    let mut url = Url::parse(base.trim().trim_end_matches('/')).ok()?;
    let supported_scheme = url.scheme() == "https" || (!https_only && url.scheme() == "http");
    if !supported_scheme
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["zd", "login"]);
    Some(url.into())
}

fn is_digits(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_mobile(value: &str) -> bool {
    value.starts_with('1') && is_digits(value, 11)
}

fn encrypt_login(
    payload: &LoginPayload<'_>,
    rsa_key: &str,
) -> Result<Value, aws_lc_rs::error::Unspecified> {
    let public_key = STANDARD
        .decode(rsa_key.trim())
        .map_err(|_| aws_lc_rs::error::Unspecified)?;
    let public_key = RsaPublicKey::from_public_key_der(&public_key)
        .map_err(|_| aws_lc_rs::error::Unspecified)?;

    let mut rng = OsRng;
    let mut aes_key = [0u8; 16];
    let mut random = [0u8; 16];
    let mut count = 0;
    while count < aes_key.len() {
        rng.try_fill_bytes(&mut random)
            .map_err(|_| aws_lc_rs::error::Unspecified)?;
        // 234 is divisible by 26, so each uppercase letter is equally likely.
        for byte in random.into_iter().filter(|byte| *byte < 234) {
            aes_key[count] = b'A' + byte % 26;
            count += 1;
            if count == aes_key.len() {
                break;
            }
        }
    }

    let key = UnboundCipherKey::new(&AES_128, &aes_key)?;
    let cipher = PaddedBlockEncryptingKey::cbc_pkcs7(key)?;
    let mut ciphertext = serde_json::to_vec(payload).map_err(|_| aws_lc_rs::error::Unspecified)?;
    cipher.less_safe_encrypt(&mut ciphertext, EncryptionContext::Iv128(AES_IV.into()))?;
    let encrypted_key = public_key
        .encrypt(&mut rng, Pkcs1v15Encrypt, &aes_key)
        .map_err(|_| aws_lc_rs::error::Unspecified)?;
    Ok(json!({
        "ReqBody": STANDARD.encode(ciphertext),
        "Key": STANDARD.encode(encrypted_key),
    }))
}

pub async fn zd_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginResult>, LoginError> {
    state
        .auth
        .check(&headers)
        .map_err(|status| LoginError(status, "未授权".into()))?;
    state.zd_login.login(request).await.map(Json)
}

pub async fn send_zd_login_sms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SmsRequest>,
) -> Result<StatusCode, LoginError> {
    state
        .auth
        .check(&headers)
        .map_err(|status| LoginError(status, "未授权".into()))?;
    state.zd_login.send_sms(request).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use aws_lc_rs::cipher::{DecryptionContext, PaddedBlockDecryptingKey};
    use axum::{routing::post, Router};
    use rsa::{pkcs8::EncodePublicKey, RsaPrivateKey};

    use super::*;

    #[tokio::test]
    async fn login_and_sms_follow_the_terminal_wire_contract(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let login_base = format!("{origin}/dynamic///");
        let rsa = Arc::new(RsaPrivateKey::new(&mut OsRng, 1024)?);
        let public_der = rsa.to_public_key().to_public_key_der()?;
        let public_key = STANDARD.encode(public_der.as_bytes());
        let list_calls = Arc::new(AtomicUsize::new(0));
        let mock = Router::new()
            .route(
                "/usercenter/authuser/zd/serverlist",
                post(move |Json(body): Json<Value>| async move {
                    assert_eq!(
                        body,
                        json!({
                            "ServerNum": "ServerList_Test1",
                            "ProductCode": "WarrenQ_API",
                            "PlatformType": "XFPC",
                        })
                    );
                    let serverlist = if list_calls.fetch_add(1, Ordering::Relaxed) == 0 {
                        json!([{"name": "登录", "value": login_base}])
                    } else {
                        json!([{"name": "Login", "value": "invalid URL"}])
                    };
                    Json(json!({
                        "code": 200,
                        "data": {"rsakey": public_key, "serverlist": serverlist}
                    }))
                }),
            )
            .route(
                "/dynamic/zd/login",
                post({
                    let rsa = rsa.clone();
                    move |Json(body): Json<Value>| async move {
                        let payload = decrypt(&rsa, body).ok();
                        assert_eq!(
                            payload,
                            Some(json!({
                                "loginName": "测试账号",
                                "password": "本地测试密码",
                                "checkCode": null,
                                "productCode": "WarrenQ_API",
                                "platformType": "XFPC",
                                "clientVersion": "1.0.0",
                            }))
                        );
                        Json(json!({"code": 201, "data": {"access_token": "password-token"}}))
                    }
                }),
            )
            .route(
                "/usercenter/authuser/zd/login",
                post(move |Json(body): Json<Value>| async move {
                    let payload = decrypt(&rsa, body).ok();
                    assert_eq!(
                        payload,
                        Some(json!({
                            "loginName": "13000000000",
                            "password": null,
                            "checkCode": "012345",
                            "productCode": "WarrenQ_API",
                            "platformType": "XFPC",
                            "clientVersion": "1.0.0",
                        }))
                    );
                    Json(json!({"code": 50011, "data": {"access_token": "sms-token"}}))
                }),
            )
            .route(
                "/usercenter/authuser/checkcodeget",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(
                        body,
                        json!({
                            "checkWay": "1",
                            "messageType": "0",
                            "mobile": "13000000000",
                            "checkCode": "",
                            "productCode": "GFT3",
                            "clientVersion": null,
                        })
                    );
                    Json(json!({"code": 200}))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, mock).await });
        let service = ZdLoginService::new(&origin, TEST_SERVER_NUM)?;
        let login = service
            .login(LoginRequest {
                login_name: " 测试账号 ".into(),
                password: Some("本地测试密码".into()),
                check_code: None,
            })
            .await
            .map_err(test_error)?;
        assert_eq!(login.access_token, "password-token");
        assert_eq!(login.notice, None);
        service
            .send_sms(SmsRequest {
                mobile: "13000000000".into(),
            })
            .await
            .map_err(test_error)?;
        let login = service
            .login(LoginRequest {
                login_name: "13000000000".into(),
                password: None,
                check_code: Some("012345".into()),
            })
            .await
            .map_err(test_error)?;
        assert_eq!(login.access_token, "sms-token");
        assert_eq!(login.notice, Some("登录成功，请完善用户信息"));
        server.abort();
        Ok(())
    }

    fn decrypt(rsa: &RsaPrivateKey, body: Value) -> Result<Value, Box<dyn std::error::Error>> {
        assert_eq!(body.as_object().map(|body| body.len()), Some(2));
        let encrypted_key = STANDARD.decode(body["Key"].as_str().ok_or("missing Key")?)?;
        let key = rsa.decrypt(Pkcs1v15Encrypt, &encrypted_key)?;
        assert_eq!(key.len(), 16);
        assert!(key.iter().all(u8::is_ascii_uppercase));
        let key = UnboundCipherKey::new(&AES_128, &key)?;
        let cipher = PaddedBlockDecryptingKey::cbc_pkcs7(key)?;
        let mut ciphertext = STANDARD.decode(body["ReqBody"].as_str().ok_or("missing ReqBody")?)?;
        let iv = [
            76, 43, 92, 126, 102, 52, 44, 73, 114, 41, 98, 36, 61, 112, 107, 102,
        ];
        let plaintext = cipher.decrypt(&mut ciphertext, DecryptionContext::Iv128(iv.into()))?;
        Ok(serde_json::from_slice(plaintext)?)
    }

    fn test_error(error: LoginError) -> std::io::Error {
        std::io::Error::other(error.1)
    }
}
