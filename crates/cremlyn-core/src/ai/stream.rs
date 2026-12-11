//! Cancellable HTTP transport and decoding for provider event streams.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{self, Read as _, Write as _};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};

use crate::error::CremlynError;

use super::{HTTP_TIMEOUT, turn::TurnContext};

const POLL_INTERVAL: Duration = Duration::from_millis(15);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum StreamProtocol {
    OpenAi,
    Responses,
    Anthropic,
    GeminiInteractions,
}

pub(super) struct HttpReply {
    pub(super) status: u16,
    pub(super) body: String,
    pub(super) streamed: bool,
}

pub(super) fn post_json(
    endpoint: &str,
    headers: &[(&str, &str)],
    payload: &Value,
    protocol: StreamProtocol,
    turn: &mut TurnContext,
) -> Result<HttpReply, CremlynError> {
    turn.check_cancelled()?;
    let config = curl_config(endpoint, headers, payload)?;
    run_http(&mut curl_command(), &config, protocol, turn)
}

fn curl_command() -> Command {
    let mut command = Command::new("/usr/bin/curl");
    command.args([
        "--disable",
        "--silent",
        "--include",
        "--suppress-connect-headers",
        "--no-buffer",
        "--globoff",
        "--proto",
        "=http,https",
        "--max-time",
        &HTTP_TIMEOUT.as_secs().to_string(),
        "--config",
        "-",
    ]);
    command
}

fn run_http(
    command: &mut Command,
    config: &str,
    protocol: StreamProtocol,
    turn: &mut TurnContext,
) -> Result<HttpReply, CremlynError> {
    turn.check_cancelled()?;
    let mut process = CurlProcess(Some(
        command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|err| protocol_error(format!("could not start curl: {err}")))?,
    ));
    let child = process
        .0
        .as_mut()
        .ok_or_else(|| protocol_error("curl process is unavailable"))?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| protocol_error("curl input is unavailable"))?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| protocol_error("curl output is unavailable"))?;
    set_nonblocking(&input)?;
    set_nonblocking(&output)?;

    let mut request = config.as_bytes();
    while !request.is_empty() {
        turn.check_cancelled()?;
        match input.write(request) {
            Ok(0) => return Err(protocol_error("curl closed its input early")),
            Ok(written) => request = &request[written..],
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL_INTERVAL),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    drop(input);

    let mut response = HttpResponse::new(protocol);
    let mut scratch = [0; 8192];
    loop {
        turn.check_cancelled()?;
        match output.read(&mut scratch) {
            Ok(0) => break,
            Ok(count) => {
                if let Some(reply) = response.push(&scratch[..count], &mut |text| {
                    turn.text_delta(text);
                })? {
                    turn.finish_text();
                    return Ok(reply);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL_INTERVAL),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    // curl closes stdout when it exits. Poll instead of waiting on a live process.
    loop {
        turn.check_cancelled()?;
        if let Some(status) = child.try_wait()? {
            process.0 = None;
            if !status.success() {
                return Err(protocol_error(format!(
                    "provider request failed ({status})"
                )));
            }
            break;
        }
        thread::sleep(POLL_INTERVAL);
    }
    response.finish().inspect(|reply| {
        if reply.streamed {
            turn.finish_text();
        }
    })
}

struct CurlProcess(Option<Child>);

impl Drop for CurlProcess {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = kill_process_group(Pid::from_child(child), Signal::Kill);
            let _ = child.wait();
        }
    }
}

fn set_nonblocking(fd: impl AsFd) -> io::Result<()> {
    let flags = fcntl_getfl(&fd)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK)?;
    Ok(())
}

fn curl_config(
    endpoint: &str,
    headers: &[(&str, &str)],
    payload: &Value,
) -> Result<String, CremlynError> {
    if headers.iter().any(|(name, value)| {
        ureq::http::header::HeaderName::from_bytes(name.as_bytes()).is_err()
            || ureq::http::header::HeaderValue::from_str(value).is_err()
    }) {
        return Err(protocol_error("invalid provider request header"));
    }
    let mut config = String::new();
    curl_option(&mut config, "url", endpoint);
    curl_option(&mut config, "header", "Content-Type: application/json");
    for (name, value) in headers {
        curl_option(&mut config, "header", &format!("{name}: {value}"));
    }
    curl_option(&mut config, "data-raw", &payload.to_string());
    Ok(config)
}

fn curl_option(config: &mut String, name: &str, value: &str) {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    let _ = writeln!(config, "{name} = \"{escaped}\"");
}

struct HttpResponse {
    status: Option<u16>,
    unframed: Vec<u8>,
    stream: Option<EventStream>,
    protocol: StreamProtocol,
    received: usize,
}

impl HttpResponse {
    fn new(protocol: StreamProtocol) -> Self {
        Self {
            status: None,
            unframed: Vec::new(),
            stream: None,
            protocol,
            received: 0,
        }
    }

    fn push(
        &mut self,
        chunk: &[u8],
        emit: &mut impl FnMut(&str),
    ) -> Result<Option<HttpReply>, CremlynError> {
        self.received += chunk.len();
        if self.received > MAX_REPLY_BYTES {
            return Err(protocol_error("provider reply exceeded the size limit"));
        }
        if let Some(status) = self.status {
            if let Some(stream) = self.stream.as_mut() {
                return stream.push(chunk, emit).and_then(|reply| {
                    reply
                        .map(|reply| stream_reply(self.protocol, status, reply))
                        .transpose()
                });
            }
            self.unframed.extend_from_slice(chunk);
        } else {
            self.unframed.extend_from_slice(chunk);
            while let Some(end) = self
                .unframed
                .windows(4)
                .position(|bytes| bytes == b"\r\n\r\n")
            {
                if end > MAX_HEADER_BYTES {
                    return Err(protocol_error(
                        "provider response headers exceeded the size limit",
                    ));
                }
                let head = std::str::from_utf8(&self.unframed[..end])
                    .map_err(|_| protocol_error("invalid provider response headers"))?;
                let mut lines = head.split("\r\n");
                let status = lines
                    .next()
                    .and_then(|line| line.split_ascii_whitespace().nth(1))
                    .and_then(|code| code.parse::<u16>().ok())
                    .filter(|status| (100..600).contains(status))
                    .ok_or_else(|| protocol_error("invalid provider HTTP status"))?;
                let sse = (200..300).contains(&status)
                    && lines.any(|line| {
                        line.split_once(':').is_some_and(|(name, value)| {
                            name.eq_ignore_ascii_case("content-type")
                                && value.split(';').next().is_some_and(|value| {
                                    value.trim().eq_ignore_ascii_case("text/event-stream")
                                })
                        })
                    });
                self.unframed.drain(..end + 4);
                if status < 200 {
                    continue;
                }
                self.status = Some(status);
                if sse {
                    let body = std::mem::take(&mut self.unframed);
                    let stream = self.stream.insert(EventStream::new(self.protocol));
                    return stream.push(&body, emit).and_then(|reply| {
                        reply
                            .map(|reply| stream_reply(self.protocol, status, reply))
                            .transpose()
                    });
                }
                return Ok(None);
            }
            if self.unframed.len() > MAX_HEADER_BYTES {
                return Err(protocol_error(
                    "provider response headers exceeded the size limit",
                ));
            }
        }
        Ok(None)
    }

    fn finish(self) -> Result<HttpReply, CremlynError> {
        let status = self
            .status
            .ok_or_else(|| protocol_error("provider returned no HTTP response"))?;
        if let Some(stream) = self.stream {
            return stream
                .finish()
                .and_then(|reply| stream_reply(self.protocol, status, reply));
        }
        let body = String::from_utf8(self.unframed)
            .map_err(|_| protocol_error("provider returned invalid UTF-8"))?;
        if (200..300).contains(&status) {
            let parsed = serde_json::from_str(&body)
                .map_err(|_| protocol_error("provider sent invalid response JSON"))?;
            validate_full_calls(self.protocol, &parsed)?;
        }
        Ok(HttpReply {
            status,
            body,
            streamed: false,
        })
    }
}

fn stream_reply(
    protocol: StreamProtocol,
    status: u16,
    body: Value,
) -> Result<HttpReply, CremlynError> {
    validate_full_calls(protocol, &body)?;
    Ok(HttpReply {
        status,
        body: body.to_string(),
        streamed: true,
    })
}

struct EventStream {
    line: Vec<u8>,
    after_cr: bool,
    event: String,
    data: String,
    decoder: Decoder,
}

impl EventStream {
    fn new(protocol: StreamProtocol) -> Self {
        Self {
            line: Vec::new(),
            after_cr: false,
            event: String::new(),
            data: String::new(),
            decoder: Decoder::new(protocol),
        }
    }

    fn push(
        &mut self,
        bytes: &[u8],
        emit: &mut impl FnMut(&str),
    ) -> Result<Option<Value>, CremlynError> {
        for &byte in bytes {
            if self.after_cr && byte == b'\n' {
                self.after_cr = false;
                continue;
            }
            self.after_cr = byte == b'\r';
            if self.after_cr || byte == b'\n' {
                if let Some(reply) = self.line_finished(emit)? {
                    return Ok(Some(reply));
                }
            } else {
                self.line.push(byte);
            }
        }
        Ok(None)
    }

    fn line_finished(
        &mut self,
        emit: &mut impl FnMut(&str),
    ) -> Result<Option<Value>, CremlynError> {
        let line = std::str::from_utf8(&self.line)
            .map_err(|_| protocol_error("event stream contained invalid UTF-8"))?;
        if line.is_empty() {
            let data = std::mem::take(&mut self.data);
            let event = std::mem::take(&mut self.event);
            if data.is_empty() {
                return Ok(None);
            }
            return self
                .decoder
                .event(&event, data.trim_end_matches('\n'), emit);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = value.to_owned(),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            _ => {}
        }
        self.line.clear();
        Ok(None)
    }

    fn finish(self) -> Result<Value, CremlynError> {
        if !self.line.is_empty() || !self.data.is_empty() {
            return Err(protocol_error("provider stream ended in a partial event"));
        }
        self.decoder.at_eof()
    }
}

#[derive(Default)]
struct OpenAiStream {
    text: String,
    calls: BTreeMap<u64, OpenAiCall>,
    finished: bool,
}

#[derive(Default)]
struct OpenAiCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct BlockStream {
    blocks: BTreeMap<u64, ContentBlock>,
    id: Option<String>,
    stop_reason: Option<String>,
}

struct ContentBlock {
    value: Value,
    text: String,
    arguments: String,
    closed: bool,
}

enum Decoder {
    OpenAi(OpenAiStream),
    Responses,
    Anthropic(BlockStream),
    Gemini(BlockStream),
}

impl Decoder {
    fn new(protocol: StreamProtocol) -> Self {
        match protocol {
            StreamProtocol::OpenAi => Self::OpenAi(OpenAiStream::default()),
            StreamProtocol::Responses => Self::Responses,
            StreamProtocol::Anthropic => Self::Anthropic(BlockStream::default()),
            StreamProtocol::GeminiInteractions => Self::Gemini(BlockStream::default()),
        }
    }

    fn event(
        &mut self,
        name: &str,
        data: &str,
        emit: &mut impl FnMut(&str),
    ) -> Result<Option<Value>, CremlynError> {
        if data.trim() == "[DONE]" {
            return self.at_eof().map(Some);
        }
        let value = serde_json::from_str::<Value>(data)
            .map_err(|_| protocol_error("provider sent invalid event JSON"))?;
        let kind = value
            .get("type")
            .or_else(|| value.get("event_type"))
            .and_then(Value::as_str)
            .unwrap_or(name);
        if kind == "error" || value.get("error").is_some_and(|error| !error.is_null()) {
            return Err(protocol_error("provider returned an error event"));
        }
        match self {
            Self::OpenAi(state) => state.event(&value, emit).map(|()| None),
            Self::Responses => responses_event(kind, &value, emit),
            Self::Anthropic(state) => state.anthropic_event(kind, &value, emit),
            Self::Gemini(state) => state.gemini_event(kind, &value, emit),
        }
    }

    fn at_eof(&self) -> Result<Value, CremlynError> {
        match self {
            Self::OpenAi(state) if state.finished => state.reply(),
            _ => Err(protocol_error(
                "provider stream ended before its final event",
            )),
        }
    }
}

impl OpenAiStream {
    fn event(&mut self, value: &Value, emit: &mut impl FnMut(&str)) -> Result<(), CremlynError> {
        let Some(choice) = value["choices"].as_array().and_then(|choices| {
            choices
                .iter()
                .find(|choice| choice["index"].as_u64().unwrap_or(0) == 0)
        }) else {
            return Ok(());
        };
        if self.finished {
            return Err(protocol_error(
                "provider sent a delta after the final choice",
            ));
        }
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str() {
            self.text.push_str(text);
            emit(text);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = block_index(call)?;
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str() {
                    entry.id.push_str(id);
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    entry.name.push_str(name);
                }
                if let Some(arguments) = call["function"]["arguments"].as_str() {
                    entry.arguments.push_str(arguments);
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            if !self.calls.is_empty() && reason != "tool_calls" {
                return Err(protocol_error("provider did not finish its tool calls"));
            }
            self.finished = true;
        }
        Ok(())
    }

    fn reply(&self) -> Result<Value, CremlynError> {
        let mut messages = Vec::new();
        for call in self.calls.values() {
            validate_call(&call.id, &call.name, &argument_object(&call.arguments)?)?;
            messages.push(json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments},
            }));
        }
        Ok(json!({"choices": [{"message": {
            "role": "assistant",
            "content": self.text,
            "tool_calls": messages,
        }}]}))
    }
}

fn responses_event(
    kind: &str,
    value: &Value,
    emit: &mut impl FnMut(&str),
) -> Result<Option<Value>, CremlynError> {
    match kind {
        "response.output_text.delta" => {
            if let Some(text) = value["delta"].as_str() {
                emit(text);
            }
        }
        "response.completed" => {
            let response = &value["response"];
            if !response.is_object() {
                return Err(protocol_error("provider completed without a response"));
            }
            if let Some(output) = response["output"].as_array() {
                for call in output.iter().filter(|item| item["type"] == "function_call") {
                    let arguments = call["arguments"]
                        .as_str()
                        .ok_or_else(|| protocol_error("missing tool arguments"))?;
                    validate_call(
                        string_field(call, "call_id"),
                        string_field(call, "name"),
                        &argument_object(arguments)?,
                    )?;
                }
            }
            return Ok(Some(response.clone()));
        }
        "response.failed" | "response.incomplete" => {
            return Err(protocol_error("provider did not complete the response"));
        }
        _ => {}
    }
    Ok(None)
}

impl BlockStream {
    fn anthropic_event(
        &mut self,
        kind: &str,
        value: &Value,
        emit: &mut impl FnMut(&str),
    ) -> Result<Option<Value>, CremlynError> {
        match kind {
            "content_block_start" => {
                let block = self.start(value, "content_block")?;
                if block.value["type"] == "text"
                    && let Some(text) = block.value["text"].as_str()
                {
                    block.text.push_str(text);
                    emit(text);
                }
            }
            "content_block_delta" => {
                let block = self.active(value)?;
                let delta = &value["delta"];
                match (
                    string_field(&block.value, "type"),
                    string_field(delta, "type"),
                ) {
                    ("text", "text_delta") => block.add_text(string_field(delta, "text"), emit),
                    ("tool_use", "input_json_delta") => block
                        .arguments
                        .push_str(string_field(delta, "partial_json")),
                    _ => {}
                }
            }
            "content_block_stop" => self.active(value)?.closed = true,
            "message_delta" => {
                self.stop_reason = value["delta"]["stop_reason"].as_str().map(str::to_owned)
            }
            "message_stop" => {
                let blocks = self.reply_blocks("text", "tool_use", "input")?;
                if blocks.iter().any(|block| block["type"] == "tool_use")
                    && self.stop_reason.as_deref() != Some("tool_use")
                {
                    return Err(protocol_error("provider did not finish its tool calls"));
                }
                return Ok(Some(json!({"content": blocks})));
            }
            _ => {}
        }
        Ok(None)
    }

    fn gemini_event(
        &mut self,
        kind: &str,
        value: &Value,
        emit: &mut impl FnMut(&str),
    ) -> Result<Option<Value>, CremlynError> {
        match kind {
            "interaction.created" => {
                self.id = value["interaction"]["id"].as_str().map(str::to_owned)
            }
            "step.start" => {
                self.start(value, "step")?;
            }
            "step.delta" => {
                let block = self.active(value)?;
                let delta = &value["delta"];
                match (
                    string_field(&block.value, "type"),
                    string_field(delta, "type"),
                ) {
                    ("model_output", "text") => block.add_text(string_field(delta, "text"), emit),
                    ("function_call", "arguments_delta") => {
                        block.arguments.push_str(string_field(delta, "arguments"))
                    }
                    ("function_call", "function_call") if delta["arguments"].is_object() => {
                        block.value["arguments"] = delta["arguments"].clone();
                    }
                    _ => {}
                }
            }
            "step.stop" => self.active(value)?.closed = true,
            "interaction.completed" => {
                let interaction = &value["interaction"];
                let status = string_field(interaction, "status");
                let steps = self.reply_blocks("model_output", "function_call", "arguments")?;
                let has_calls = steps.iter().any(|step| step["type"] == "function_call");
                if !matches!(
                    (has_calls, status),
                    (true, "requires_action") | (false, "completed")
                ) {
                    return Err(protocol_error("provider did not complete the interaction"));
                }
                let id = interaction["id"].as_str().or(self.id.as_deref());
                return Ok(Some(json!({"id": id, "steps": steps})));
            }
            "interaction.failed" | "interaction.cancelled" => {
                return Err(protocol_error("provider did not complete the interaction"));
            }
            _ => {}
        }
        Ok(None)
    }

    fn start(&mut self, value: &Value, field: &str) -> Result<&mut ContentBlock, CremlynError> {
        let index = block_index(value)?;
        let data = &value[field];
        if !data.is_object() || self.blocks.contains_key(&index) {
            return Err(protocol_error("invalid content block start"));
        }
        Ok(self.blocks.entry(index).or_insert_with(|| ContentBlock {
            value: data.clone(),
            text: String::new(),
            arguments: String::new(),
            closed: false,
        }))
    }

    fn active(&mut self, value: &Value) -> Result<&mut ContentBlock, CremlynError> {
        self.blocks
            .get_mut(&block_index(value)?)
            .filter(|block| !block.closed)
            .ok_or_else(|| protocol_error("provider updated an inactive content block"))
    }

    fn reply_blocks(
        &self,
        text_kind: &str,
        call_kind: &str,
        arguments_field: &str,
    ) -> Result<Vec<Value>, CremlynError> {
        let mut blocks = Vec::new();
        for block in self.blocks.values() {
            if !block.closed {
                return Err(protocol_error("provider did not finish a content block"));
            }
            let mut value = block.value.clone();
            let kind = string_field(&value, "type");
            if kind == text_kind {
                if kind == "model_output" {
                    value["content"] = json!([{"type":"text", "text":block.text}]);
                } else {
                    value["text"] = json!(block.text);
                }
            } else if kind == call_kind {
                let arguments = if block.arguments.is_empty() {
                    value[arguments_field].clone()
                } else {
                    argument_object(&block.arguments)?
                };
                validate_call(
                    string_field(&value, "id"),
                    string_field(&value, "name"),
                    &arguments,
                )?;
                value[arguments_field] = arguments;
            }
            blocks.push(value);
        }
        Ok(blocks)
    }
}

impl ContentBlock {
    fn add_text(&mut self, text: &str, emit: &mut impl FnMut(&str)) {
        self.text.push_str(text);
        emit(text);
    }
}

fn block_index(value: &Value) -> Result<u64, CremlynError> {
    value["index"]
        .as_u64()
        .ok_or_else(|| protocol_error("missing provider content block index"))
}

fn string_field<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn argument_object(raw: &str) -> Result<Value, CremlynError> {
    serde_json::from_str(raw)
        .map_err(|_| protocol_error("provider sent incomplete or invalid tool arguments"))
}

fn validate_full_calls(protocol: StreamProtocol, reply: &Value) -> Result<(), CremlynError> {
    let (calls, kind) = match protocol {
        StreamProtocol::OpenAi => (&reply["choices"][0]["message"]["tool_calls"], None),
        StreamProtocol::Responses => (&reply["output"], Some("function_call")),
        StreamProtocol::Anthropic => (&reply["content"], Some("tool_use")),
        StreamProtocol::GeminiInteractions => (&reply["steps"], Some("function_call")),
    };
    if calls.is_null() {
        return Ok(());
    }
    let calls = calls
        .as_array()
        .ok_or_else(|| protocol_error("provider sent invalid tool calls"))?;
    let mut ids = BTreeSet::new();
    for call in calls {
        if kind.is_some_and(|kind| call["type"] != kind) {
            continue;
        }
        let (id, name, arguments) = match protocol {
            StreamProtocol::OpenAi => (
                string_field(call, "id"),
                string_field(&call["function"], "name"),
                argument_object(string_field(&call["function"], "arguments"))?,
            ),
            StreamProtocol::Responses => (
                string_field(call, "call_id"),
                string_field(call, "name"),
                argument_object(string_field(call, "arguments"))?,
            ),
            StreamProtocol::Anthropic => (
                string_field(call, "id"),
                string_field(call, "name"),
                call["input"].clone(),
            ),
            StreamProtocol::GeminiInteractions => (
                call["id"]
                    .as_str()
                    .unwrap_or_else(|| string_field(call, "call_id")),
                string_field(call, "name"),
                call["arguments"].clone(),
            ),
        };
        validate_call(id, name, &arguments)?;
        if !ids.insert(id) {
            return Err(protocol_error("provider repeated a tool call identifier"));
        }
    }
    Ok(())
}

fn validate_call(id: &str, name: &str, arguments: &Value) -> Result<(), CremlynError> {
    if id.trim().is_empty() || name.trim().is_empty() || !arguments.is_object() {
        return Err(protocol_error("provider sent an invalid tool call"));
    }
    Ok(())
}

fn protocol_error(message: impl Into<String>) -> CremlynError {
    CremlynError::Ai(message.into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::{AgentEventKind, AiReply, turn::spawn_turn};
    use super::*;
    use std::fs;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicU64, Ordering};

    const EVENT_HEAD: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

    fn decode(protocol: StreamProtocol, events: &[Value]) -> Result<(Value, String), CremlynError> {
        let mut stream = EventStream::new(protocol);
        let mut text = String::new();
        let mut emit = |delta: &str| text.push_str(delta);
        for event in events {
            let frame = format!("data: {event}\r\n\r\n");
            // One-byte chunks split the UTF-8 and every CRLF boundary.
            for byte in frame.as_bytes() {
                if let Some(reply) = stream.push(&[*byte], &mut emit)? {
                    return Ok((reply, text));
                }
            }
        }
        Ok((stream.finish()?, text))
    }

    #[test]
    fn chat_completions_assembles_utf8_and_tool_arguments_only_on_finish() {
        let events = [
            json!({"choices":[{"index":0,"delta":{"content":"café — "}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[
                {"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":\""}}
            ]}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":"src/lib.rs\"}"}}
            ]}}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
        ];
        let (reply, text) = decode(StreamProtocol::OpenAi, &events).unwrap();
        assert_eq!(text, "café — ");
        assert_eq!(
            reply
                .pointer("/choices/0/message/tool_calls/0/function/arguments")
                .unwrap(),
            "{\"path\":\"src/lib.rs\"}"
        );
        assert!(decode(StreamProtocol::OpenAi, &events[..3]).is_err());
        assert!(
            decode(
                StreamProtocol::OpenAi,
                &[events[1].clone(), events[3].clone()]
            )
            .is_err()
        );
    }

    #[test]
    fn anthropic_requires_closed_tool_block_and_message_stop() {
        let events = [
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"read_file","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"src/lib.rs\"}"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ];
        let (reply, _) = decode(StreamProtocol::Anthropic, &events).unwrap();
        assert_eq!(
            reply.pointer("/content/0/input/path").unwrap(),
            "src/lib.rs"
        );
        assert!(decode(StreamProtocol::Anthropic, &events[..5]).is_err());
        assert!(
            decode(
                StreamProtocol::Anthropic,
                &[events[0].clone(), events[5].clone()]
            )
            .is_err()
        );
    }

    #[test]
    fn gemini_requires_step_stop_and_final_interaction() {
        let events = [
            json!({"event_type":"interaction.created","interaction":{"id":"session_1"}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"café"}}),
            json!({"event_type":"step.stop","index":0}),
            json!({"event_type":"step.start","index":1,"step":{"type":"function_call","id":"call_1","name":"read_file","arguments":{}}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"arguments_delta","arguments":"{\"path\":"}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"arguments_delta","arguments":"\"src/lib.rs\"}"}}),
            json!({"event_type":"step.stop","index":1}),
            json!({"event_type":"interaction.completed","interaction":{"status":"requires_action"}}),
        ];
        let (reply, text) = decode(StreamProtocol::GeminiInteractions, &events).unwrap();
        assert_eq!(text, "café");
        assert_eq!(reply["id"], "session_1");
        assert_eq!(
            reply.pointer("/steps/1/arguments/path").unwrap(),
            "src/lib.rs"
        );
        assert!(decode(StreamProtocol::GeminiInteractions, &events[..8]).is_err());
    }

    #[test]
    fn responses_emits_text_and_accepts_only_completed_snapshot() {
        let delta = json!({"type":"response.output_text.delta","delta":"café"});
        let done = json!({"type":"response.completed","response":{"output":[{"type":"message"}]}});
        let (reply, text) = decode(StreamProtocol::Responses, &[delta.clone(), done]).unwrap();
        assert_eq!(text, "café");
        assert_eq!(reply.pointer("/output/0/type").unwrap(), "message");
        assert!(decode(StreamProtocol::Responses, &[delta]).is_err());
    }

    #[test]
    fn nonstreaming_json_accepts_split_http_headers_and_body() {
        let mut response = HttpResponse::new(StreamProtocol::OpenAi);
        let mut emit = |_text: &str| panic!("plain JSON is interpreted by the adapter");
        for byte in b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"reply\":true}" {
            assert!(response.push(&[*byte], &mut emit).unwrap().is_none());
        }
        let reply = response.finish().unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, r#"{"reply":true}"#);
        assert!(!reply.streamed);
    }

    struct FixtureSocket {
        path: std::path::PathBuf,
        listener: UnixListener,
    }

    impl FixtureSocket {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let name = format!(
                "cremlyn-{}-{}.sock",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            let listener = UnixListener::bind(&path).unwrap();
            listener.set_nonblocking(true).unwrap();
            Self { path, listener }
        }

        fn accept(&self) -> UnixStream {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                match self.listener.accept() {
                    Ok((socket, _)) => {
                        socket
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        return socket;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "curl did not connect");
                        thread::sleep(POLL_INTERVAL);
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        }
    }

    impl Drop for FixtureSocket {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn assert_curl_cancellation(send_chunk: bool) {
        let fixture = FixtureSocket::new();
        let path = fixture.path.clone();
        let handle = spawn_turn(String::from("fixture-1"), move |turn| {
            let mut curl = curl_command();
            curl.arg("--unix-socket").arg(path);
            let payload = json!({"text":"quote\" and path \\ and line\n"});
            let config = curl_config(
                "http://fixture.local/stream",
                &[("Authorization", "Bearer credential-fixture")],
                &payload,
            )?;
            run_http(&mut curl, &config, StreamProtocol::OpenAi, turn)?;
            Ok(AiReply {
                text: String::from("unexpected completion"),
                interaction_id: None,
                model: String::from("fixture"),
                redactions_applied: 0,
                tools_used: Vec::new(),
            })
        })
        .unwrap();
        let started = handle.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(started.kind, AgentEventKind::Started));
        let mut socket = fixture.accept();
        let mut request = Vec::new();
        while !request.ends_with(br#"{"text":"quote\" and path \\ and line\n"}"#) {
            let mut scratch = [0; 256];
            let read = socket.read(&mut scratch).unwrap();
            assert!(read > 0);
            request.extend_from_slice(&scratch[..read]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.contains("POST /stream HTTP/1.1\r\n"));
        assert!(request.contains("Authorization: Bearer credential-fixture\r\n"));
        if send_chunk {
            socket.write_all(EVENT_HEAD).unwrap();
            socket
                .write_all(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"partial draft \"}}]}\r\n\r\n",
                )
                .unwrap();
            let event = handle.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(
                matches!(event.kind, AgentEventKind::TextDelta(text) if text == "partial draft ")
            );
        }
        handle.cancel();
        let terminal = handle.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(terminal.kind, AgentEventKind::Cancelled));
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        assert!(matches!(
            handle.recv_timeout(Duration::from_secs(3)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn cancelling_the_process_guard_reaps_the_child() {
        let child = Command::new("/usr/bin/sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = Pid::from_child(&child);
        assert!(rustix::process::test_kill_process(pid).is_ok());
        drop(CurlProcess(Some(child)));
        assert_eq!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        );
    }

    #[test]
    #[ignore = "requires permission to bind a Unix domain socket"]
    fn curl_closes_the_socket_when_cancelled_before_first_byte() {
        assert_curl_cancellation(false);
    }

    #[test]
    #[ignore = "requires permission to bind a Unix domain socket"]
    fn curl_closes_the_socket_when_cancelled_between_chunks() {
        assert_curl_cancellation(true);
    }
    fn assert_pipe_cancellation(send_chunk: bool) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let marker = std::env::temp_dir().join(format!(
            "cremlyn-transport-ready-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let worker_marker = marker.clone();
        let handle = spawn_turn(String::from("fixture-pipe"), move |turn| {
            let mut command = Command::new("/usr/bin/sh");
            command.args([
                "-c",
                r#"cat >/dev/null
                printf '%s' ready >"$1"
                if [ "$2" = chunk ]; then
                    printf '%s\r\n' 'HTTP/1.1 200 OK' 'Content-Type: text/event-stream' ''
                    printf '%s\r\n\r\n' 'data: {"choices":[{"delta":{"content":"partial draft"}}]}'
                fi
                exec sleep 60"#,
                "fixture-http",
            ]);
            command
                .arg(worker_marker)
                .arg(if send_chunk { "chunk" } else { "empty" });
            run_http(
                &mut command,
                "fixture request",
                StreamProtocol::OpenAi,
                turn,
            )?;
            Err(protocol_error(
                "fixture should only terminate by cancellation",
            ))
        })
        .unwrap();
        assert!(matches!(
            handle.recv_timeout(Duration::from_secs(3)).unwrap().kind,
            AgentEventKind::Started
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "fixture child did not read the request"
            );
            thread::sleep(POLL_INTERVAL);
        }
        fs::remove_file(marker).unwrap();
        if send_chunk {
            let event = handle.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(matches!(event.kind, AgentEventKind::TextDelta(text) if text == "partial "));
        }
        handle.cancel();
        if send_chunk {
            let event = handle.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(matches!(event.kind, AgentEventKind::TextDelta(text) if text == "draft"));
        }
        let terminal = handle.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(terminal.kind, AgentEventKind::Cancelled));
        assert!(matches!(
            handle.recv_timeout(Duration::from_secs(3)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn pipe_transport_cancels_before_first_byte() {
        assert_pipe_cancellation(false);
    }

    #[test]
    fn pipe_transport_cancels_between_chunks() {
        assert_pipe_cancellation(true);
    }
}
