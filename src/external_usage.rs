//! Explicit, read-only quota sources. No automatic reuse of subscription tokens.
use crate::usage::{Error, ProviderId, UsageWindows, Window};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Security::Credentials::*;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    #[serde(alias = "auto")]
    Subscription,
    ExternalApi,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ApiConfig {
    pub source: Source,
    pub url: String,
    pub used_pointer: String,
    pub limit_pointer: String,
    pub reset_pointer: String,
    pub period_secs: u64,
    pub units: String,
    pub header: String,
}
impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            source: Source::Subscription,
            url: String::new(),
            used_pointer: String::new(),
            limit_pointer: String::new(),
            reset_pointer: String::new(),
            period_secs: 0,
            units: "tokens".into(),
            header: "bearer".into(),
        }
    }
}
pub fn config(s: &crate::settings::Settings, id: ProviderId) -> &ApiConfig {
    if id == ProviderId::Claude {
        &s.claude_api
    } else {
        &s.codex_api
    }
}
pub fn validate(c: &ApiConfig) -> Result<(), String> {
    if c.source != Source::ExternalApi {
        return Ok(());
    }
    validate_url(&c.url)?;
    for p in [&c.used_pointer, &c.limit_pointer] {
        if !p.starts_with('/') || p.len() < 2 || p.len() > 256 {
            return Err("Informe os caminhos JSON de consumo e limite, começando com /.".into());
        }
    }
    if c.used_pointer == c.limit_pointer {
        return Err("Consumo e limite precisam ser campos diferentes.".into());
    }
    if !c.reset_pointer.is_empty() && !c.reset_pointer.starts_with('/') {
        return Err("O caminho da renovação deve começar com /.".into());
    }
    if !["bearer", "x-api-key", "none"].contains(&c.header.as_str()) {
        return Err("Autenticação inválida.".into());
    }
    if !["tokens", "créditos", "requisições"].contains(&c.units.as_str()) {
        return Err("Unidade inválida.".into());
    }
    if ![0, 86400, 604800, 2592000].contains(&c.period_secs) {
        return Err("Período inválido.".into());
    }
    Ok(())
}
pub fn validate_url(url: &str) -> Result<(), String> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("Use uma URL HTTPS de consulta de consumo.".into());
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty()
        || host.contains('@')
        || url.contains(['?', '#', '\r', '\n'])
        || url.chars().any(char::is_whitespace)
        || url.len() > 2048
    {
        return Err("URL inválida. Não coloque chave, usuário, senha ou parâmetros na URL.".into());
    }
    Ok(())
}
fn target(id: ProviderId, c: &ApiConfig) -> String {
    let hash = Sha256::digest(c.url.as_bytes());
    format!("CodexClaudeWidget/External/{}/{:x}", id.slug(), hash)
}
pub fn validate_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.len() > 2560 || key.chars().any(char::is_whitespace) {
        return Err("Chave vazia, grande demais ou inválida.".into());
    }
    Ok(())
}
pub fn save_key(id: ProviderId, c: &ApiConfig, key: &str) -> Result<(), String> {
    validate_url(&c.url)?;
    validate_key(key)?;
    let mut name = crate::os::to_utf16_nul(&target(id, c));
    let mut bytes = key.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        CredentialBlobSize: bytes.len() as u32,
        CredentialBlob: bytes.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    let result = unsafe { CredWriteW(&credential, 0) };
    bytes.fill(0);
    result.map_err(|_| "Não foi possível guardar a chave nas credenciais do Windows.".into())
}
pub fn has_key(id:ProviderId,c:&ApiConfig)->bool { key(id,c).is_some() }
fn key(id: ProviderId, c: &ApiConfig) -> Option<String> {
    let name = crate::os::to_utf16_nul(&target(id, c));
    let mut ptr = std::ptr::null_mut();
    unsafe {
        CredReadW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, 0, &mut ptr).ok()?;
        if ptr.is_null() {
            return None;
        }
        let v = &*ptr;
        let result = if v.CredentialBlobSize > 0
            && v.CredentialBlobSize <= 2560
            && !v.CredentialBlob.is_null()
        {
            String::from_utf8(
                std::slice::from_raw_parts(v.CredentialBlob, v.CredentialBlobSize as usize)
                    .to_vec(),
            )
            .ok()
        } else {
            None
        };
        CredFree(ptr.cast());
        result
    }
}
#[derive(Clone, Default)]
pub struct Reading {
    pub used: f64,
    pub units: String,
    pub valid: bool,
}
#[derive(Default)]
struct State {
    external: [bool; 2],
    readings: [Reading; 2],
}
fn cell() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default()))
}
fn index(id: ProviderId) -> usize {
    if id == ProviderId::Claude {
        1
    } else {
        0
    }
}
pub fn is_external(id: ProviderId) -> bool {
    cell().lock().unwrap_or_else(|e| e.into_inner()).external[index(id)]
}
pub fn latest(id: ProviderId) -> Reading {
    cell().lock().unwrap_or_else(|e| e.into_inner()).readings[index(id)].clone()
}
pub fn configure(s: &crate::settings::Settings) {
    let flags = [
        s.codex_api.source == Source::ExternalApi,
        s.claude_api.source == Source::ExternalApi,
    ];
    let mut state = cell().lock().unwrap_or_else(|e| e.into_inner());
    state.external = flags;
}
pub fn poll(
    http: &crate::net::Client,
    id: ProviderId,
    c: &ApiConfig,
) -> Result<UsageWindows, Error> {
    let i = index(id);
    cell().lock().unwrap_or_else(|e| e.into_inner()).readings[i] = Reading::default();
    if c.source != Source::ExternalApi {
        return Err(Error::BadResponse("Selecione a fonte API em Contas.".into()));
    }
    validate(c).map_err(Error::BadResponse)?;
    let mut request = http
        .get(&c.url)
        .no_redirects()
        .header("Accept", "application/json");
    if c.header != "none" {
        let k = key(id, c).ok_or_else(|| {
            Error::BadResponse("Cadastre a chave desta URL em Contas.".into())
        })?;
        if k.contains(['\r', '\n']) {
            return Err(Error::BadResponse("Chave inválida.".into()));
        }
        request = if c.header == "x-api-key" {
            request.header("x-api-key", &k)
        } else {
            request.header("Authorization", &format!("Bearer {k}"))
        };
    }
    let response = request
        .send()
        .map_err(|_| Error::BadResponse("Falha de conexão com a API de consumo.".into()))?;
    if !(200..300).contains(&response.status()) {
        return Err(Error::BadResponse(format!(
            "API de consumo retornou HTTP {}. Confira URL e chave.",
            response.status()
        )));
    }
    if response.body().len() > 1024 * 1024 {
        return Err(Error::BadResponse(
            "Resposta de consumo grande demais.".into(),
        ));
    }
    let v: Value = response
        .json()
        .map_err(|_| Error::BadResponse("A consulta não retornou JSON válido.".into()))?;
    let (windows, reading) = parse(&v, c).map_err(Error::BadResponse)?;
    cell().lock().unwrap_or_else(|e| e.into_inner()).readings[i] = reading;
    Ok(windows)
}
fn parse(v: &Value, c: &ApiConfig) -> Result<(UsageWindows, Reading), String> {
    let number = |p: &str| {
        v.pointer(p)
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let used = number(&c.used_pointer).ok_or("Campo de consumo ausente ou não numérico.")?;
    let limit = number(&c.limit_pointer)
        .filter(|n| *n > 0.0)
        .ok_or("Limite ausente, ilimitado ou inválido; não é possível calcular percentual.")?;
    let reset = if c.reset_pointer.is_empty() {
        None
    } else {
        v.pointer(&c.reset_pointer).and_then(|v| {
            if let Some(seconds) = v.as_u64().filter(|n| *n <= 253402300799) {
                UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
            } else {
                v.as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .and_then(|t| u64::try_from(t.timestamp()).ok())
                    .and_then(|n| UNIX_EPOCH.checked_add(Duration::from_secs(n)))
            }
        })
    };
    Ok((
        UsageWindows {
            primary: Window {
                utilization: (used / limit * 100.0).clamp(0.0, 100.0),
                resets_at: reset,
                duration_secs: if c.period_secs == 0 {
                    None
                } else {
                    Some(c.period_secs)
                },
                reported: true,
            },
            secondary: Window::default(),
        },
        Reading {
            used,
            units: c.units.clone(),
            valid: true,
        },
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn percentage_requires_explicit_same_scope_fields() {
        let c = ApiConfig {
            used_pointer: "/used".into(),
            limit_pointer: "/limit".into(),
            ..Default::default()
        };
        let (w, _) = parse(&serde_json::json!({"used":25,"limit":100}), &c).unwrap();
        assert_eq!(w.primary.utilization, 25.0);
        for v in [
            serde_json::json!({"used":25}),
            serde_json::json!({"used":-1,"limit":100}),
            serde_json::json!({"used":1,"limit":0}),
        ] {
            assert!(parse(&v, &c).is_err())
        }
    }
    #[test]
    fn secrets_are_bound_to_provider_and_exact_url() {
        let c = ApiConfig {
            url: "https://example.com/usage".into(),
            ..Default::default()
        };
        let other = ApiConfig {
            url: "https://other.example/usage".into(),
            ..c.clone()
        };
        assert_ne!(
            target(ProviderId::ChatGpt, &c),
            target(ProviderId::ChatGpt, &other)
        );
        assert_ne!(
            target(ProviderId::ChatGpt, &c),
            target(ProviderId::Claude, &c)
        );
    }
    #[test]
    fn rejects_credentials_in_urls_and_non_https() {
        for u in [
            "http://localhost/usage",
            "https://user:pass@example.com/usage",
            "https://example.com/usage?key=secret",
            "https:///usage",
            "https://example.com/#secret",
        ] {
            assert!(validate_url(u).is_err())
        }
        assert!(validate_url("https://clipoos.online/usage").is_ok());
    }
    #[test]
    fn official_is_the_default_and_reads_legacy_automatic_settings() {
        let legacy: ApiConfig = serde_json::from_value(serde_json::json!({
            "source": "auto",
            "url": "https://gateway.example/usage",
        }))
        .unwrap();
        assert_eq!(legacy.source, Source::Subscription);
        assert_eq!(legacy.url, "https://gateway.example/usage");
        assert_eq!(serde_json::to_value(legacy).unwrap()["source"], "subscription");

        let external: ApiConfig = serde_json::from_value(serde_json::json!({
            "source": "external_api",
        }))
        .unwrap();
        assert_eq!(external.source, Source::ExternalApi);
        assert_eq!(ApiConfig::default().source, Source::Subscription);
    }
}
