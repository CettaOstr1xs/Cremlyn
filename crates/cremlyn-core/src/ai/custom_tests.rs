use std::os::unix::fs::PermissionsExt;

use super::custom::*;
use super::*;

#[test]
fn custom_providers_are_private_and_update_by_id() -> Result<(), Box<dyn std::error::Error>> {
    let dir = env::temp_dir().join(format!("cremlyn-custom-ai-test-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut config = CustomProviderConfig::default();
        let first = config.save(
            None,
            "OpenAI",
            "https://one.example/v1/chat/completions",
            "gpt-4.1-mini",
            Some("first-test-key"),
        )?;
        let second = config.save(
            None,
            "Other",
            "http://127.0.0.1:8000/v1/chat/completions",
            &first.model,
            None,
        )?;
        assert_ne!(first.id, second.id);
        config.select(Some(&first.id))?;
        let path = dir.join("profiles.json");
        config.write(&path)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        let mut loaded = CustomProviderConfig::read(&path)?;
        assert_eq!(loaded.selected(), Some(first.id.as_str()));
        let edited = loaded.save(
            Some(&first.id),
            "New name",
            &first.endpoint,
            &first.model,
            None,
        )?;
        assert!(edited.has_key);
        assert_eq!(loaded.profile(&first.id)?.key(), Some("first-test-key"));
        assert!(
            loaded
                .save(
                    Some(&first.id),
                    "Invalid",
                    "http://example.com/chat",
                    &first.model,
                    None
                )
                .is_err()
        );
        assert_eq!(loaded.profile(&first.id)?.summary().name, "New name");
        loaded.write(&path)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert!(
            loaded
                .write(&dir.join("missing").join("profiles.json"))
                .is_err()
        );
        assert_eq!(
            CustomProviderConfig::read(&path)?.selected(),
            Some(first.id.as_str())
        );
        assert!(loaded.remove(&first.id));
        assert_eq!(loaded.selected(), None);
        Ok(())
    })();
    fs::remove_dir_all(&dir)?;
    result
}

#[test]
fn custom_chat_request_and_response_keep_keys_private() -> Result<(), CremlynError> {
    let mut config = CustomProviderConfig::default();
    let summary = config.save(
        None,
        "Local",
        "http://[::1]:8000/v1/chat/completions",
        "custom/Model",
        Some("only-the-selected-key"),
    )?;
    let profile = config.profile(&summary.id)?;
    let (body, _) = profile.chat_payload(&[(
        String::from("user"),
        String::from("say only-the-selected-key"),
    )])?;
    assert_eq!(body["model"], "custom/Model");
    assert_eq!(body["messages"][0]["content"], "say [REDACTED]");
    assert!(body.get("tools").is_none());
    let request = profile.chat_request(&body)?;
    assert_eq!(request.uri().to_string(), summary.endpoint);
    assert_eq!(
        request.headers()["authorization"],
        "Bearer only-the-selected-key"
    );
    let reply = profile.chat_reply(
        200,
        r#"{"choices":[{"message":{"content":"hello only-the-selected-key"}}]}"#,
        1,
    )?;
    assert_eq!(reply.text, "hello [REDACTED]");
    for status in [302, 401, 403, 429, 500] {
        let Err(error) = profile.chat_reply(status, "only-the-selected-key", 0) else {
            panic!("expected HTTP {status} to fail");
        };
        assert!(error.to_string().contains(&status.to_string()));
        assert!(!error.to_string().contains("only-the-selected-key"));
    }
    assert!(profile.chat_reply(200, "malformed", 0).is_err());
    let keyless = config.save(
        Some(&summary.id),
        &summary.name,
        &summary.endpoint,
        &summary.model,
        Some(""),
    )?;
    let request = config.profile(&keyless.id)?.chat_request(&body)?;
    assert!(!request.headers().contains_key("authorization"));
    Ok(())
}

#[test]
fn custom_endpoint_requires_https_or_loopback_and_no_embedded_secrets() {
    let mut config = CustomProviderConfig::default();
    for bad in [
        "http://example.com/chat",
        "https://secret@example.com/chat",
        "https://example.com/chat?token=secret",
        "https://example.com/chat#secret",
        "/chat",
        "ftp://example.com/chat",
    ] {
        assert!(
            config
                .save(None, "Provider", bad, "model", Some("key"))
                .is_err(),
            "{bad}"
        );
    }
    assert!(
        config
            .save(None, "Provider", "https://example.com/chat", "model", None)
            .is_err()
    );
}

#[test]
fn custom_chat_rejects_endpoint_changes_from_another_session() -> Result<(), CremlynError> {
    let mut config = CustomProviderConfig::default();
    let displayed = config.save(
        None,
        "Provider",
        "https://one.example/v1/chat/completions",
        "model",
        Some("first-key"),
    )?;
    assert!(config.profile_for_chat(&displayed).is_ok());
    assert!(
        config
            .save(
                Some(&displayed.id),
                &displayed.name,
                "https://another.example/v1/chat/completions",
                &displayed.model,
                None
            )
            .is_err()
    );
    let edited = config.save(
        Some(&displayed.id),
        &displayed.name,
        "https://another.example/v1/chat/completions",
        &displayed.model,
        Some("second-key"),
    )?;
    assert!(config.profile_for_chat(&displayed).is_err());
    assert!(config.profile_for_chat(&edited).is_ok());
    Ok(())
}

#[test]
#[ignore = "requires permission to bind a loopback TCP port"]
fn custom_chat_round_trips_with_a_local_mock() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = std::thread::spawn(move || -> Result<(), String> {
        let (mut stream, _) = listener.accept().map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        assert_eq!(line.trim_end(), "POST /v1/chat/completions HTTP/1.1");
        let mut authorized = false;
        let mut length = None;
        loop {
            line.clear();
            if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.trim_end().split_once(':') {
                if name.eq_ignore_ascii_case("authorization") {
                    authorized = value.trim() == "Bearer fixture-private-token";
                }
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse::<usize>().ok();
                }
            }
        }
        assert!(authorized);
        let mut body = vec![0; length.ok_or("missing Content-Length")?];
        reader.read_exact(&mut body).map_err(|e| e.to_string())?;
        let body: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(body["messages"][0]["content"], "hello [REDACTED]");
        assert!(body.get("tools").is_none());
        let reply = r#"{"choices":[{"message":{"content":"reply fixture-private-token"}}]}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).map_err(|e| e.to_string())
    });
    let mut config = CustomProviderConfig::default();
    let saved = config.save(
        None,
        "Mock",
        &endpoint,
        "fixture-model",
        Some("fixture-private-token"),
    )?;
    let result = send_custom_chat(
        config.profile_for_chat(&saved)?,
        &[(
            String::from("user"),
            String::from("hello fixture-private-token"),
        )],
    )?;
    assert_eq!(result.text, "reply [REDACTED]");
    server.join().map_err(|_| "server panicked")??;
    Ok(())
}

#[test]
fn custom_base_urls_keep_the_gateway_prefix_and_protocol() -> Result<(), CremlynError> {
    let base = EndpointKind::ApiBase;
    let full = EndpointKind::FullEndpoint;
    let chat = ProviderProtocol::ChatCompletions;
    let route = |kind, protocol| ProviderRoute {
        kind,
        protocol,
        ..ProviderRoute::default()
    };
    for input in [
        "https://example.com/gateway/v1",
        "https://example.com/gateway/v1/",
    ] {
        let resolved = resolve_custom_provider_route(input, route(base, chat))?;
        assert_eq!(
            resolved.request_url,
            "https://example.com/gateway/v1/chat/completions"
        );
        assert_eq!(
            resolved.models_url.as_deref(),
            Some("https://example.com/gateway/v1/models")
        );
    }
    let complete = "https://example.com/v1/chat/completions";
    for kind in [base, full] {
        assert_eq!(
            resolve_custom_provider_route(complete, route(kind, chat))?.request_url,
            complete
        );
    }
    let responses = ProviderProtocol::Responses;
    assert!(resolve_custom_provider_route(complete, route(full, responses)).is_err());
    assert_eq!(
        resolve_custom_provider_route("https://example.com/v1", route(base, responses))?
            .request_url,
        "https://example.com/v1/responses"
    );
    assert!(
        resolve_custom_provider_route("https://user:pass@example.com/v1", route(base, chat))
            .is_err()
    );
    Ok(())
}
