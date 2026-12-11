//! Bounded, read-only language server queries for a selected workspace.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::policy::{WorkspaceAccess, WorkspacePolicy, denied};
use super::sandbox::{WorkspaceSandbox, stop};
use super::workspace::read_text;
use crate::error::CremlynError;

const MAX_MESSAGE: usize = 512 * 1024;
const MAX_SOURCE: u64 = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeQuery {
    Definitions(Position),
    References(Position),
    DocumentSymbols,
    Diagnostics,
}

#[derive(Debug)]
pub struct CodeIntelligence {
    executable: PathBuf,
    arguments: Vec<String>,
}

impl CodeIntelligence {
    /// Server executable and arguments come from explicit local configuration.
    pub fn new(executable: PathBuf, arguments: Vec<String>) -> Self {
        Self {
            executable,
            arguments,
        }
    }

    /// Each request opens one current document in a fresh read-only server.
    pub fn query(
        &self,
        policy: &WorkspacePolicy,
        path: &Path,
        query: CodeQuery,
    ) -> Result<Value, CremlynError> {
        if !self.executable.is_absolute() || !self.executable.is_file() {
            return Err(fallback("configured language server is missing"));
        }
        let path = policy.resolve(path, WorkspaceAccess::Read)?;
        let relative = path.strip_prefix(policy.root()).map_err(|_| denied())?;
        let text = read_text(policy.open(&path, OFlags::RDONLY)?, MAX_SOURCE)?;
        let uri = document_uri(relative);
        let sandbox = WorkspaceSandbox::discover()?;
        let (child, _snapshot) =
            sandbox.language_server(policy, &self.executable, &self.arguments)?;
        let mut server = Server(child);
        let writer = server
            .0
            .stdin
            .take()
            .ok_or_else(|| fallback("server input unavailable"))?;
        let stdout = server
            .0
            .stdout
            .take()
            .ok_or_else(|| fallback("server output unavailable"))?;
        let result = document_exchange(writer, stdout, &uri, &text, query)?;
        if read_text(policy.open(&path, OFlags::RDONLY)?, MAX_SOURCE)? != text {
            return Err(fallback(
                "document changed during the language-server query",
            ));
        }
        Ok(scope_locations(result))
    }
}

fn document_exchange(
    mut writer: impl Write + Send + 'static,
    stdout: impl Read + Send + 'static,
    uri: &str,
    text: &str,
    query: CodeQuery,
) -> Result<Value, CremlynError> {
    let receiver = messages(stdout);
    let deadline = Instant::now() + TIMEOUT;
    let configuration = json!({
        "cargo": { "buildScripts": { "enable": false } },
        "procMacro": { "enable": false },
        "checkOnSave": false,
    });
    // Bound writes independently so a server that never reads stdin cannot block cancellation.
    let (send, writes) = sync_channel::<Value>(8);
    thread::spawn(move || {
        for message in writes {
            if frame(&mut writer, &message).is_err() {
                break;
            }
        }
    });
    let notify = |method: &str, params: Value| -> Result<(), CremlynError> {
        send.try_send(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .map_err(|_| fallback("language-server input is unavailable"))
    };
    let request = |id: u64, method: &str, params: Value| -> Result<(), CremlynError> {
        send.try_send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .map_err(|_| fallback("language-server input is unavailable"))
    };
    let next = || -> Result<Value, CremlynError> {
        loop {
            let msg = receive(&receiver, deadline)?;
            if let (Some(id), Some(method)) =
                (msg.get("id"), msg.get("method").and_then(Value::as_str))
            {
                let reply = if method == "workspace/configuration" {
                    let count = msg
                        .pointer("/params/items")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    json!({"jsonrpc":"2.0","id":id,"result":vec![configuration.clone(); count.min(64)]})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported server request"}})
                };
                send.try_send(reply)
                    .map_err(|_| fallback("language-server input is unavailable"))?;
            } else {
                return Ok(msg);
            }
        }
    };
    request(
        1,
        "initialize",
        json!({
            "processId": null,
            "rootUri": "file:///workspace",
            "workspaceFolders": [{"uri":"file:///workspace","name":"workspace"}],
            "initializationOptions": configuration,
            "capabilities": {"general":{"positionEncodings":["utf-16"]}},
        }),
    )?;
    let capabilities = loop {
        let message = next()?;
        if message["id"] == 1 {
            if message.get("error").is_some() {
                return Err(fallback("language server rejected initialization"));
            }
            break message["result"]["capabilities"].clone();
        }
    };
    notify("initialized", json!({}))?;
    notify(
        "textDocument/didOpen",
        json!({
            "textDocument":{"uri":uri,"languageId":"rust","version":1,"text":text}
        }),
    )?;
    let result = if query == CodeQuery::Diagnostics
        && !supported(&capabilities, "diagnosticProvider")
    {
        loop {
            let message = next()?;
            if message["method"] == "textDocument/publishDiagnostics"
                && message["params"]["uri"] == uri
                && message["params"]
                    .get("version")
                    .is_none_or(|version| version.is_null() || version == 1)
            {
                break message["params"]["diagnostics"].clone();
            }
        }
    } else {
        let (method, capability, params) = match query {
            CodeQuery::Definitions(position) => (
                "textDocument/definition",
                "definitionProvider",
                json!({"textDocument":{"uri":uri},"position":position}),
            ),
            CodeQuery::References(position) => (
                "textDocument/references",
                "referencesProvider",
                json!({"textDocument":{"uri":uri},"position":position,"context":{"includeDeclaration":true}}),
            ),
            CodeQuery::DocumentSymbols => (
                "textDocument/documentSymbol",
                "documentSymbolProvider",
                json!({"textDocument":{"uri":uri}}),
            ),
            CodeQuery::Diagnostics => (
                "textDocument/diagnostic",
                "diagnosticProvider",
                json!({"textDocument":{"uri":uri}}),
            ),
        };
        if !supported(&capabilities, capability) {
            return Err(fallback("language server does not support this query"));
        }
        request(2, method, params)?;
        loop {
            let message = next()?;
            if message["id"] == 2 {
                if message.get("error").is_some() {
                    return Err(fallback("language-server query failed"));
                }
                break message["result"].clone();
            }
        }
    };
    Ok(result)
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        stop(&mut self.0);
    }
}

fn supported(capabilities: &Value, capability: &str) -> bool {
    capabilities
        .get(capability)
        .is_some_and(|value| !value.is_null() && value != false)
}

fn document_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    let mut result = String::from("file:///workspace/");
    for &v in path.as_os_str().as_encoded_bytes() {
        if v.is_ascii_alphanumeric() || matches!(v, b'/' | b'.' | b'-' | b'_' | b'~') {
            result.push(char::from(v));
        } else {
            let _ = write!(result, "%{v:02X}");
        }
    }
    result
}

fn scope_locations(value: Value) -> Value {
    match value {
        Value::Array(list) => Value::Array(
            list.into_iter()
                .map(scope_locations)
                .filter(|value| !value.is_null())
                .collect(),
        ),
        Value::Object(mut fields) => {
            if ["uri", "targetUri"]
                .iter()
                .filter_map(|name| fields.get(*name).and_then(Value::as_str))
                .any(|uri| {
                    !uri.strip_prefix("file:///workspace/").is_some_and(|path| {
                        !path.split('/').any(|part| matches!(part, "" | ".." | "."))
                            && !path.to_ascii_lowercase().contains("%2e")
                            && !path.to_ascii_lowercase().contains("%2f")
                    })
                })
            {
                Value::Null
            } else {
                for field in fields.values_mut() {
                    *field = scope_locations(std::mem::take(field));
                }
                Value::Object(fields)
            }
        }
        value => value,
    }
}

fn frame(write: &mut impl Write, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    write!(write, "Content-Length: {}\r\n\r\n", body.len())?;
    write.write_all(&body)?;
    write.flush()
}

fn parse(read: &mut impl BufRead) -> io::Result<Value> {
    let mut length = None;
    for _ in 0..8 {
        let mut header = Vec::new();
        let count = read.take(1024).read_until(b'\n', &mut header)?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "language server closed stdout",
            ));
        }
        if header == b"\r\n" {
            let length = length
                .filter(|length| *length <= MAX_MESSAGE)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid LSP content length")
                })?;
            let mut body = vec![0; length];
            read.read_exact(&mut body)?;
            return serde_json::from_slice(&body).map_err(io::Error::other);
        }
        let header = std::str::from_utf8(&header).map_err(io::Error::other)?;
        if let Some((key, value)) = header.split_once(':')
            && key.eq_ignore_ascii_case("Content-Length")
        {
            if length.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate LSP content length",
                ));
            }
            length = value.trim().parse().ok();
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "too many LSP headers",
    ))
}

fn messages(stdout: impl Read + Send + 'static) -> Receiver<io::Result<Value>> {
    let (sender, receiver) = sync_channel(16);
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let message = parse(&mut reader);
            let failed = message.is_err();
            if sender.send(message).is_err() || failed {
                break;
            }
        }
    });
    receiver
}

fn receive(
    receiver: &Receiver<io::Result<Value>>,
    deadline: Instant,
) -> Result<Value, CremlynError> {
    let timeout = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| fallback("language-server query timed out"))?;
    match receiver.recv_timeout(timeout) {
        Ok(Ok(message)) => Ok(message),
        Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
            Err(fallback("language server stopped or returned invalid data"))
        }
        Err(RecvTimeoutError::Timeout) => Err(fallback("language-server query timed out")),
    }
}

fn fallback(reason: &str) -> CremlynError {
    CremlynError::Ai(format!("{reason}; workspace text search remains available"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_one_lsp_frame_and_rejects_oversized_payload() -> io::Result<()> {
        let value = json!({"jsonrpc":"2.0","id":5,"result":[]});
        let mut bytes = Vec::new();
        frame(&mut bytes, &value)?;
        assert_eq!(parse(&mut bytes.as_slice())?, value);
        assert!(parse(&mut b"Content-Length: 99999999\r\n\r\n".as_slice()).is_err());
        Ok(())
    }

    #[test]
    fn ignores_diagnostics_for_another_document_or_stale_version() -> Result<(), CremlynError> {
        let uri = "file:///workspace/src/main.rs";
        let mut stdout = Vec::new();
        let initialized = json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}});
        frame(&mut stdout, &initialized)?;
        for (document, version, message) in [
            ("file:///workspace/other.rs", 1, "wrong document"),
            (uri, 0, "stale"),
            (uri, 1, "current"),
        ] {
            frame(
                &mut stdout,
                &json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
                    "params":{"uri":document,"version":version,"diagnostics":[{"message":message}]}
                }),
            )?;
        }
        let result = document_exchange(
            io::sink(),
            io::Cursor::new(stdout),
            uri,
            "fn main(){}",
            CodeQuery::Diagnostics,
        )?;
        assert_eq!(result, json!([{"message":"current"}]));
        Ok(())
    }

    #[test]
    fn absent_server_preserves_text_search_fallback() {
        use crate::ai::{policy::WorkspaceMode, sandbox::PrivateDirectory};
        let fixture = match PrivateDirectory::create(Path::new("/tmp"), "cremlyn-lsp-test") {
            Ok(fixture) => fixture,
            Err(error) => panic!("{error}"),
        };
        let result = WorkspacePolicy::new(fixture.path(), WorkspaceMode::Plan).and_then(|policy| {
            CodeIntelligence::new(fixture.path().join("missing"), Vec::new()).query(
                &policy,
                Path::new("main.rs"),
                CodeQuery::DocumentSymbols,
            )
        });
        assert!(
            matches!(result, Err(CremlynError::Ai(message)) if message.contains("workspace text search remains available"))
        );
    }

    #[test]
    fn limits_returned_locations_to_guest_workspace() {
        let value = json!([
            {"uri":"file:///workspace/src/main.rs"},
            {"uri":"file:///tmp/private"},
            {"uri":"file:///workspace/%2e%2e/private"}
        ]);
        assert_eq!(
            scope_locations(value),
            json!([{"uri":"file:///workspace/src/main.rs"}])
        );
        assert_eq!(
            document_uri(Path::new("space here.rs")),
            "file:///workspace/space%20here.rs"
        );
    }
}
