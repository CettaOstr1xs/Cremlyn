use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::net::IpAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::{Request, Uri, header};

use super::{
    AiReply, HTTP_TIMEOUT, default_config_cremlyn_dir, parse_openai_response, redact_secrets,
};
use crate::error::CremlynError;

const CONFIG_VERSION: u32 = 1;
const FILE_NAME: &str = "custom-ai-providers.json";
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProtocol {
    #[default]
    ChatCompletions,
    Responses,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointKind {
    ApiBase,
    #[default]
    FullEndpoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRoute {
    pub kind: EndpointKind,
    pub protocol: ProviderProtocol,
    #[serde(default)]
    pub images: bool,
    #[serde(default = "streaming_default")]
    pub streaming: bool,
}

impl Default for ProviderRoute {
    fn default() -> Self {
        Self {
            kind: EndpointKind::default(),
            protocol: ProviderProtocol::default(),
            images: false,
            streaming: true,
        }
    }
}

const fn streaming_default() -> bool {
    true
}

#[derive(Debug, PartialEq, Eq)]
pub struct ResolvedProviderRoute {
    pub request_url: String,
    pub models_url: Option<String>,
}

pub struct CustomProviderDraft<'a> {
    pub id: Option<&'a str>,
    pub name: &'a str,
    pub endpoint: &'a str,
    pub model: &'a str,
    pub key: Option<&'a str>,
    pub route: ProviderRoute,
}

#[derive(Debug)]
pub enum ProviderProbeResult {
    Connected,
    Models(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomAiProvider {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub has_key: bool,
    pub route: ProviderRoute,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CustomProviderConfig {
    version: u32,
    next_id: u64,
    selected: Option<String>,
    profiles: Vec<CustomProfile>,
}

impl Default for CustomProviderConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            next_id: 1,
            selected: None,
            profiles: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct CustomProfile {
    id: String,
    name: String,
    endpoint: String,
    model: String,
    key: Option<String>,
    #[serde(default)]
    route: ProviderRoute,
}

impl CustomProviderConfig {
    pub(super) fn read(path: &Path) -> Result<Self, CremlynError> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err.into()),
        };
        let config: Self = serde_json::from_reader(file)
            .map_err(|_| ai_error("cannot read custom AI provider configuration"))?;
        if config.version != CONFIG_VERSION {
            return Err(ai_error(
                "unsupported custom AI provider configuration version",
            ));
        }
        Ok(config)
    }

    pub(super) fn write(&self, path: &Path) -> Result<(), CremlynError> {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), sequence));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            serde_json::to_writer(&mut file, self)
                .map_err(|_| ai_error("cannot write custom AI provider configuration"))?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    pub(super) fn profile(&self, id: &str) -> Result<&CustomProfile, CremlynError> {
        self.profiles
            .iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| ai_error("custom provider no longer exists"))
    }

    pub(super) fn profile_for_chat(
        &self,
        displayed: &CustomAiProvider,
    ) -> Result<&CustomProfile, CremlynError> {
        let profile = self.profile(&displayed.id)?;
        if profile.summary() != *displayed {
            return Err(ai_error(
                "custom provider changed; select it again before sending",
            ));
        }
        Ok(profile)
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub(super) fn select(&mut self, id: Option<&str>) -> Result<(), CremlynError> {
        if let Some(id) = id {
            self.profile(id)?;
        }
        self.selected = id.map(str::to_owned);
        Ok(())
    }

    pub(super) fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.profiles.iter().position(|profile| profile.id == id) else {
            return false;
        };
        self.profiles.remove(index);
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
        }
        true
    }

    #[cfg(test)]
    pub(super) fn save(
        &mut self,
        id: Option<&str>,
        name: &str,
        endpoint: &str,
        model: &str,
        key: Option<&str>,
    ) -> Result<CustomAiProvider, CremlynError> {
        self.prepare(CustomProviderDraft {
            id,
            name,
            endpoint,
            model,
            key,
            route: ProviderRoute::default(),
        })
    }

    fn prepare(
        &mut self,
        draft: CustomProviderDraft<'_>,
    ) -> Result<CustomAiProvider, CremlynError> {
        let CustomProviderDraft {
            id,
            name,
            endpoint,
            model,
            key,
            route,
        } = draft;
        let name = name.trim();
        let model = model.trim();
        let endpoint = endpoint.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(ai_error("enter a valid provider name"));
        }
        if model.is_empty() || model.chars().any(char::is_control) {
            return Err(ai_error("enter a valid model ID"));
        }
        let resolved = resolve_custom_provider_route(endpoint, route)?;
        let uri = validate_endpoint(&resolved.request_url)?;
        let index = id
            .map(|id| {
                self.profiles
                    .iter()
                    .position(|profile| profile.id == id)
                    .ok_or_else(|| ai_error("custom provider no longer exists"))
            })
            .transpose()?;
        let key = match key.map(str::trim) {
            Some("") => None,
            Some(key) => {
                header::HeaderValue::from_str(key)
                    .map_err(|_| ai_error("API key contains invalid characters"))?;
                Some(key.to_owned())
            }
            None => {
                if let Some(previous) = index.map(|index| &self.profiles[index])
                    && previous.key.is_some()
                    && (previous.endpoint != endpoint
                        || previous.route.kind != route.kind
                        || previous.route.protocol != route.protocol)
                {
                    return Err(ai_error("re-enter the API key after changing the endpoint"));
                }
                index.and_then(|index| self.profiles[index].key.clone())
            }
        };
        if key.is_none() && !is_loopback(&uri) {
            return Err(ai_error("enter an API key for this endpoint"));
        }
        let profile = CustomProfile {
            id: id.map_or_else(|| format!("custom-{}", self.next_id), str::to_owned),
            name: name.to_owned(),
            endpoint: endpoint.to_owned(),
            model: model.to_owned(),
            key,
            route,
        };
        let summary = profile.summary();
        if let Some(index) = index {
            self.profiles[index] = profile;
        } else {
            self.next_id = self
                .next_id
                .checked_add(1)
                .ok_or_else(|| ai_error("too many custom providers"))?;
            self.profiles.push(profile);
        }
        Ok(summary)
    }
}

impl CustomProfile {
    pub(super) fn summary(&self) -> CustomAiProvider {
        CustomAiProvider {
            id: self.id.clone(),
            name: self.name.clone(),
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            has_key: self.key.is_some(),
            route: self.route,
        }
    }

    #[cfg(test)]
    pub(super) fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    fn clean_text(&self, text: &str) -> super::RedactionResult {
        if let Some(key) = &self.key {
            let count = text.matches(key).count();
            if count > 0 {
                let mut result = redact_secrets(&text.replace(key, "[REDACTED]"));
                result.redactions += count;
                return result;
            }
        }
        redact_secrets(text)
    }

    pub(super) fn chat_payload(
        &self,
        messages: &[(String, String)],
    ) -> Result<(Value, usize), CremlynError> {
        let mut redactions = 0;
        let messages = messages
            .iter()
            .map(|(role, text)| {
                if !matches!(role.as_str(), "user" | "assistant") {
                    return Err(ai_error("unsupported custom chat message role"));
                }
                let clean = self.clean_text(text);
                redactions += clean.redactions;
                Ok(json!({ "role": role, "content": clean.text }))
            })
            .collect::<Result<Vec<_>, CremlynError>>()?;
        let payload = match self.route.protocol {
            ProviderProtocol::ChatCompletions => {
                json!({ "model": self.model, "messages": messages })
            }
            ProviderProtocol::Responses => {
                super::responses::response_payload(&self.model, &messages, None)
            }
        };
        Ok((payload, redactions))
    }

    pub(super) fn chat_request(&self, payload: &Value) -> Result<Request<Vec<u8>>, CremlynError> {
        let route = resolve_custom_provider_route(&self.endpoint, self.route)?;
        let endpoint = validate_endpoint(&route.request_url)?;
        let request = self
            .with_auth(Request::post(endpoint).header(header::CONTENT_TYPE, "application/json"))?;
        let body =
            serde_json::to_vec(payload).map_err(|_| ai_error("cannot encode chat request"))?;
        request
            .body(body)
            .map_err(|_| ai_error("cannot construct chat request"))
    }

    fn with_auth(
        &self,
        mut request: ureq::http::request::Builder,
    ) -> Result<ureq::http::request::Builder, CremlynError> {
        if let Some(key) = &self.key {
            let mut value = header::HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| ai_error("API key contains invalid characters"))?;
            value.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, value);
        }
        Ok(request)
    }

    pub(super) fn chat_reply(
        &self,
        status: u16,
        body: &str,
        redactions: usize,
    ) -> Result<AiReply, CremlynError> {
        if !(200..300).contains(&status) {
            return Err(custom_http_error(status));
        }
        let text = match self.route.protocol {
            ProviderProtocol::ChatCompletions => {
                parse_openai_response(body)
                    .map_err(|_| {
                        ai_error("custom provider returned an invalid Chat Completions response")
                    })?
                    .text
            }
            ProviderProtocol::Responses => super::responses::parse_response_items(body)?.text,
        };
        if text.is_empty() {
            return Err(ai_error("custom provider returned no assistant text"));
        }
        Ok(AiReply {
            text: self.clean_text(&text).text,
            interaction_id: None,
            model: self.model.clone(),
            redactions_applied: redactions,
            tools_used: Vec::new(),
        })
    }
}

pub(super) fn custom_http_error(status: u16) -> CremlynError {
    let hint = match status {
        301..=308 => " (redirect blocked; check the endpoint URL)",
        400 => " (check the API protocol, model, and tool compatibility)",
        401 | 403 => " (check the API key and model permissions)",
        404 => " (check the endpoint path and exact model ID)",
        429 => " (rate limit reached)",
        _ => "",
    };
    ai_error(format!("custom provider HTTP {status}{hint}"))
}

pub(super) fn load_custom_gateway(
    displayed: &CustomAiProvider,
) -> Result<(String, Option<String>), CremlynError> {
    let config = CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))?;
    let profile = config.profile_for_chat(displayed)?;
    let url = resolve_custom_provider_route(&profile.endpoint, profile.route)?.request_url;
    Ok((url, profile.key.clone()))
}

pub(super) fn send_custom_payload(
    endpoint: &str,
    key: &str,
    payload: &Value,
) -> Result<(u16, String), CremlynError> {
    let endpoint = validate_endpoint(endpoint)?;
    let mut builder = Request::post(endpoint).header(header::CONTENT_TYPE, "application/json");
    if !key.is_empty() {
        let mut value = header::HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| ai_error("API key contains invalid characters"))?;
        value.set_sensitive(true);
        builder = builder.header(header::AUTHORIZATION, value);
    }
    let body = serde_json::to_vec(payload).map_err(|_| ai_error("cannot encode chat request"))?;
    let request = builder
        .body(body)
        .map_err(|_| ai_error("cannot construct chat request"))?;
    send_provider_request(request, HTTP_TIMEOUT)
}

fn ai_error(message: impl Into<String>) -> CremlynError {
    CremlynError::Ai(message.into())
}

fn is_loopback(uri: &Uri) -> bool {
    uri.host().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_ok_and(|addr| addr.is_loopback())
    })
}

fn validate_endpoint(endpoint: &str) -> Result<Uri, CremlynError> {
    let uri: Uri = endpoint
        .parse()
        .map_err(|_| ai_error("enter a full Chat Completions endpoint URL"))?;
    if uri
        .authority()
        .is_none_or(|authority| authority.as_str().contains('@'))
        || endpoint.contains(['?', '#'])
    {
        return Err(ai_error(
            "enter an endpoint URL without credentials, a query, or a fragment",
        ));
    }
    if !matches!(uri.scheme_str(), Some("https"))
        && !(uri.scheme_str() == Some("http") && is_loopback(&uri))
    {
        return Err(ai_error("use HTTPS or a loopback HTTP endpoint"));
    }
    Ok(uri)
}

pub fn resolve_custom_provider_route(
    entered: &str,
    route: ProviderRoute,
) -> Result<ResolvedProviderRoute, CremlynError> {
    let entered = entered.trim();
    let uri = validate_endpoint(entered)?;
    let path = uri.path().trim_end_matches('/');
    let (suffix, other) = match route.protocol {
        ProviderProtocol::ChatCompletions => ("/chat/completions", "/responses"),
        ProviderProtocol::Responses => ("/responses", "/chat/completions"),
    };
    if path.ends_with(other) {
        return Err(ai_error(
            "endpoint does not match the selected API protocol",
        ));
    }
    let (request_url, model_prefix) = if let Some(prefix) = path.strip_suffix(suffix) {
        (entered.to_owned(), Some(prefix))
    } else if route.kind == EndpointKind::ApiBase {
        let suffix = format!("{path}{suffix}");
        (with_path(&uri, &suffix)?, Some(path))
    } else {
        (entered.to_owned(), None)
    };
    let models_url = model_prefix
        .map(|prefix| with_path(&uri, &format!("{prefix}/models")))
        .transpose()?;
    Ok(ResolvedProviderRoute {
        request_url,
        models_url,
    })
}

fn with_path(uri: &Uri, path: &str) -> Result<String, CremlynError> {
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path.parse().map_err(|_| ai_error("invalid API path"))?);
    Uri::from_parts(parts)
        .map(|new| new.to_string())
        .map_err(|_| ai_error("invalid API URL"))
}

pub fn probe_custom_ai_provider(
    mut draft: CustomProviderDraft<'_>,
    list_models: bool,
) -> Result<ProviderProbeResult, CremlynError> {
    if draft.name.trim().is_empty() {
        draft.name = "Provider probe";
    }
    if list_models && draft.model.trim().is_empty() {
        draft.model = "provider-catalog";
    }
    let mut config = CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))?;
    let displayed = config.prepare(draft)?;
    let profile = config.profile(&displayed.id)?;
    if !list_models {
        send_custom_chat(profile, &[("user".to_owned(), "Reply with OK.".to_owned())])?;
        return Ok(ProviderProbeResult::Connected);
    }
    let url = resolve_custom_provider_route(&profile.endpoint, profile.route)?
        .models_url
        .ok_or_else(|| {
            ai_error("this full endpoint does not advertise a model catalog; enter an ID manually")
        })?;
    let request = profile
        .with_auth(Request::get(url))?
        .body(Vec::<u8>::new())
        .map_err(|_| ai_error("cannot construct model catalog request"))?;
    let (status, body) = send_provider_request(request, Duration::from_secs(15))?;
    if status == 404 || status == 405 {
        return Err(ai_error(
            "model catalog unavailable; enter a model ID manually",
        ));
    }
    if !(200..300).contains(&status) {
        profile.chat_reply(status, "", 0)?;
    }
    let json: Value = serde_json::from_str(&body).map_err(|_| ai_error("invalid model catalog"))?;
    let data = json
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ai_error("invalid model catalog"))?;
    let mut ids: Vec<_> = data
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
        .take(1000)
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err(ai_error("no models returned; enter a model ID manually"));
    }
    Ok(ProviderProbeResult::Models(ids))
}

fn update_config<T>(
    apply: impl FnOnce(&mut CustomProviderConfig) -> Result<T, CremlynError>,
) -> Result<T, CremlynError> {
    let dir = default_config_cremlyn_dir();
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join(".custom-ai-providers.lock"))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).map_err(io::Error::from)?;
    let path = dir.join(FILE_NAME);
    let mut config = CustomProviderConfig::read(&path)?;
    let result = apply(&mut config)?;
    config.write(&path)?;
    Ok(result)
}

pub(super) fn configured_keys() -> Vec<String> {
    CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))
        .map(|config| {
            config
                .profiles
                .into_iter()
                .filter_map(|profile| profile.key)
                .filter(|key| !key.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn list_custom_ai_providers() -> Result<Vec<CustomAiProvider>, CremlynError> {
    let config = CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))?;
    Ok(config.profiles.iter().map(CustomProfile::summary).collect())
}

/// Saves and selects a custom profile in a single config update.
pub fn save_custom_ai_provider(
    id: Option<&str>,
    name: &str,
    endpoint: &str,
    model: &str,
    api_key: Option<&str>,
) -> Result<CustomAiProvider, CremlynError> {
    save_custom_ai_provider_with_route(CustomProviderDraft {
        id,
        name,
        endpoint,
        model,
        key: api_key,
        route: ProviderRoute::default(),
    })
}

/// Saves and selects a custom profile with its explicit URL type and protocol.
pub fn save_custom_ai_provider_with_route(
    draft: CustomProviderDraft<'_>,
) -> Result<CustomAiProvider, CremlynError> {
    update_config(|config| {
        let saved = config.prepare(draft)?;
        config.select(Some(&saved.id))?;
        Ok(saved)
    })
}

pub fn remove_custom_ai_provider(id: &str) -> Result<bool, CremlynError> {
    update_config(|config| Ok(config.remove(id)))
}

pub fn selected_custom_ai_provider() -> Result<Option<String>, CremlynError> {
    let config = CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))?;
    Ok(config.selected().map(str::to_owned))
}

pub fn select_custom_ai_provider(id: Option<&str>) -> Result<(), CremlynError> {
    update_config(|config| config.select(id))
}

pub fn redact_custom_ai_message(
    displayed: &CustomAiProvider,
    message: &str,
) -> Result<String, CremlynError> {
    let config = CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))?;
    Ok(config.profile_for_chat(displayed)?.clean_text(message).text)
}

pub fn ask_custom_ai_provider(
    displayed: &CustomAiProvider,
    messages: &[(String, String)],
) -> Result<AiReply, CremlynError> {
    let config = CustomProviderConfig::read(&default_config_cremlyn_dir().join(FILE_NAME))?;
    send_custom_chat(config.profile_for_chat(displayed)?, messages)
}

pub(super) fn send_custom_chat(
    profile: &CustomProfile,
    messages: &[(String, String)],
) -> Result<AiReply, CremlynError> {
    let (payload, redactions) = profile.chat_payload(messages)?;
    let request = profile.chat_request(&payload)?;
    let (status, body) = send_provider_request(request, HTTP_TIMEOUT)?;
    profile.chat_reply(status, &body, redactions)
}

fn send_provider_request(
    request: Request<Vec<u8>>,
    timeout: Duration,
) -> Result<(u16, String), CremlynError> {
    let mut settings = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false);
    if is_loopback(request.uri()) {
        settings = settings.proxy(None);
    }
    let agent: ureq::Agent = settings.build().into();
    let mut response = agent
        .run(request)
        .map_err(|_| ai_error("could not reach the custom provider"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Ok((status, String::new()));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(|_| ai_error("could not read the custom provider response"))?;
    Ok((status, body))
}
