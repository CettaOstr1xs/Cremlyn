use serde_json::{Value, json};

use super::ParsedFunctionCall;
use crate::error::CremlynError;

pub(super) struct ResponseItems {
    pub text: String,
    pub calls: Vec<ParsedFunctionCall>,
    pub items: Vec<Value>,
}

pub(super) fn response_payload(model: &str, input: &[Value], tools: Option<&[Value]>) -> Value {
    let mut payload = json!({"model": model, "input": input, "store": false});
    if let Some(tools) = tools {
        payload["tools"] = json!(tools);
        payload["instructions"] = json!(super::SYSTEM_INSTRUCTION);
        payload["include"] = json!(["reasoning.encrypted_content"]);
    }
    payload
}

pub(super) fn function_schema(chat_tools: &Value) -> Vec<Value> {
    chat_tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            let mut function = tool.get("function")?.clone();
            function["type"] = json!("function");
            Some(function)
        })
        .collect()
}

pub(super) fn function_output(id: &str, output: &str) -> Value {
    json!({"type": "function_call_output", "call_id": id, "output": output})
}

pub(super) fn parse_response_items(body: &str) -> Result<ResponseItems, CremlynError> {
    let invalid = || CremlynError::Ai(String::from("invalid Responses API reply"));
    let reply: Value = serde_json::from_str(body).map_err(|_| invalid())?;
    if matches!(
        reply["status"].as_str(),
        Some("failed" | "incomplete" | "cancelled" | "in_progress")
    ) {
        return Err(CremlynError::Ai(String::from(
            "provider did not complete the Responses API request",
        )));
    }
    let output = reply["output"].as_array().ok_or_else(invalid)?;
    let mut result = ResponseItems {
        text: String::new(),
        calls: Vec::new(),
        items: Vec::new(),
    };
    for item in output {
        match item["type"].as_str() {
            Some("message") => {
                if let Some(content) = item["content"].as_array() {
                    for part in content {
                        let key = match part["type"].as_str() {
                            Some("output_text") => "text",
                            Some("refusal") => "refusal",
                            _ => continue,
                        };
                        if let Some(text) = part[key].as_str() {
                            result.text.push_str(text);
                        }
                    }
                }
                result.items.push(item.clone());
            }
            Some("function_call") => {
                let name = item["name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .ok_or_else(invalid)?;
                let id = item["call_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(invalid)?;
                let arguments: Value =
                    serde_json::from_str(item["arguments"].as_str().ok_or_else(invalid)?)
                        .map_err(|_| invalid())?;
                if !arguments.is_object() || result.calls.iter().any(|call| call.id == id) {
                    return Err(invalid());
                }
                result.calls.push(ParsedFunctionCall {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    arguments,
                });
                result.items.push(item.clone());
            }
            Some("reasoning") if item["encrypted_content"].is_string() => {
                result.items.push(item.clone())
            }
            _ => {}
        }
    }
    if result.text.is_empty() && result.calls.is_empty() {
        return Err(CremlynError::Ai(String::from(
            "provider returned no assistant text or function calls",
        )));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_items_preserve_calls_and_reject_malformed_or_incomplete_replies()
    -> Result<(), CremlynError> {
        let completed = parse_response_items(
            r#"{
          "status":"completed","output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"found it"}]},
            {"type":"function_call","call_id":"c1","name":"list_projects","arguments":"{}"}
          ]}"#,
        )?;
        assert_eq!(completed.text, "found it");
        assert_eq!(completed.calls[0].id, "c1");
        assert_eq!(function_output("c1", "ok")["call_id"], "c1");
        assert_eq!(
            response_payload("fixture", &completed.items, None)["store"],
            false
        );
        assert!(parse_response_items(r#"{"status":"incomplete","output":[{"type":"function_call","call_id":"c1","name":"list_projects","arguments":"{}"}]}"#).is_err());
        assert!(parse_response_items(r#"{"output":[{"type":"function_call","call_id":"c1","name":"list_projects","arguments":"{"}]}"#).is_err());
        Ok(())
    }
}
