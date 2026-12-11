use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::net::IpAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomAiProvider {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub has_key: bool,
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

    pub(super) fn save(
        &mut self,
        id: Option<&str>,
        name: &str,
        endpoint: &str,
        model: &str,
        key: Option<&str>,
    ) -> Result<CustomAiProvider, CremlynError> {
        let name = name.trim();
        let model = model.trim();
        let endpoint = endpoint.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(ai_error("enter a valid provider name"));
        }
        if model.is_empty() || model.chars().any(char::is_control) {
            return Err(ai_error("enter a valid model ID"));
        }
        let uri = validate_endpoint(endpoint)?;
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
                    && previous.endpoint != endpoint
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
        Ok((
            json!({ "model": self.model, "messages": messages }),
            redactions,
        ))
    }

    pub(super) fn chat_request(&self, payload: &Value) -> Result<Request<Vec<u8>>, CremlynError> {
        let endpoint = validate_endpoint(&self.endpoint)?;
        let mut request = Request::post(endpoint).header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = &self.key {
            let mut value = header::HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| ai_error("API key contains invalid characters"))?;
            value.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, value);
        }
        let body =
            serde_json::to_vec(payload).map_err(|_| ai_error("cannot encode chat request"))?;
        request
            .body(body)
            .map_err(|_| ai_error("cannot construct chat request"))
    }

    pub(super) fn chat_reply(
        &self,
        status: u16,
        body: &str,
        redactions: usize,
    ) -> Result<AiReply, CremlynError> {
        if !(200..300).contains(&status) {
            return Err(ai_error(format!(
                "custom provider HTTP {status}{}",
                match status {
                    301..=308 => " (check the endpoint URL)",
                    401 | 403 => " (check the API key and model permissions)",
                    429 => " (rate limit reached)",
                    _ => "",
                }
            )));
        }
        let turn = parse_openai_response(body).map_err(|_| {
            ai_error("custom provider returned an invalid Chat Completions response")
        })?;
        if turn.text.is_empty() {
            return Err(ai_error("custom provider returned no assistant text"));
        }
        Ok(AiReply {
            text: self.clean_text(&turn.text).text,
            interaction_id: None,
            model: self.model.clone(),
            redactions_applied: redactions,
            tools_used: Vec::new(),
        })
    }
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
    update_config(|config| {
        let saved = config.save(id, name, endpoint, model, api_key)?;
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
    let mut settings = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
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
        return profile.chat_reply(status, "", redactions);
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(|_| ai_error("could not read the custom provider response"))?;
    profile.chat_reply(status, &body, redactions)
}
