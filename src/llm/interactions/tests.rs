use super::*;

#[test]
fn strips_unsupported_sampling_and_thinking_params() {
    let mut map = json!({
        "agent": "antigravity-preview-09-2026",
        "temperature": 0.7,
        "top_p": 0.9,
        "top_k": 40,
        "stop_sequences": ["END"],
        "max_output_tokens": 1024,
        "thinking_budget": 2048,
        "thinking_level": "HIGH",
        "background": true
    })
    .as_object()
    .unwrap()
    .clone();
    strip_unsupported_params(&mut map);
    assert!(map.contains_key("agent"));
    assert!(map.contains_key("background"));
    assert!(!map.contains_key("temperature"));
    assert!(!map.contains_key("top_p"));
    assert!(!map.contains_key("top_k"));
    assert!(!map.contains_key("stop_sequences"));
    assert!(!map.contains_key("max_output_tokens"));
    assert!(!map.contains_key("thinking_budget"));
    assert!(!map.contains_key("thinking_level"));
}

#[test]
fn converts_openai_chat_messages_images_tools_and_extension() {
    let req = json!({
        "model": "agent",
        "temperature": 0.5,
        "top_p": 0.95,
        "messages": [
            {"role": "system", "content": "You are concise."},
            {"role": "user", "content": [
                {"type": "text", "text": "Inspect repo"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBOR=="}}
            ]}
        ],
        "tools": [{
            "type": "function",
            "function": {
                "name": "read_log",
                "description": "Read a log file",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
            }
        }],
        "antigravity": {
            "environment": {"type": "remote", "network": {"allowlist": [{"domain": "github.com"}]}},
            "tools": [{"type": "google_search"}],
            "agent_config": {"type": "antigravity", "model": "gemini-4-hydrogen", "max_total_tokens": 200000}
        }
    });
    let out = openai_chat_to_interaction_create(&req, "antigravity-preview-09-2026").unwrap();
    assert_eq!(out["agent"], "antigravity-preview-09-2026");
    assert_eq!(out["background"], true);
    assert!(out.get("temperature").is_none());
    assert!(out.get("top_p").is_none());
    let inp = out["input"].as_array().unwrap();
    assert_eq!(inp[0]["type"], "text");
    assert!(inp[0]["text"]
        .as_str()
        .unwrap()
        .contains("You are concise."));
    assert_eq!(inp[1]["text"], "Inspect repo");
    assert_eq!(inp[2]["type"], "image");
    assert_eq!(inp[2]["mime_type"], "image/png");
    assert_eq!(inp[2]["data"], "iVBOR==");
    let tools = out["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], "read_log");
    assert_eq!(tools[1]["type"], "google_search");
    assert_eq!(out["environment"]["type"], "remote");
    assert_eq!(out["agent_config"]["model"], "gemini-4-hydrogen");
}

#[test]
fn converts_requires_action_and_follow_up_tool_results() {
    let upstream = json!({
        "id": "int_123",
        "status": "requires_action",
        "environment_id": "env_999",
        "steps": [{
            "type": "function_call",
            "id": "call_1",
            "name": "lookup_ticket",
            "arguments": {"ticket_id": "T-42"}
        }],
        "usage": {"total_tokens": 120, "total_input_tokens": 80, "total_output_tokens": 40}
    });
    let (chat, usage) = interaction_to_openai_chat(&upstream, "agent");
    assert_eq!(chat["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        chat["choices"][0]["message"]["tool_calls"][0]["id"],
        "call_1"
    );
    assert_eq!(
        chat["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "lookup_ticket"
    );
    assert_eq!(chat["antigravity"]["interaction_id"], "int_123");
    assert_eq!(chat["antigravity"]["environment_id"], "env_999");
    assert_eq!(usage.total_tokens, 120);

    let followup = json!({
        "model": "agent",
        "messages": [
            {"role": "user", "content": "Check ticket T-42"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "lookup_ticket", "arguments": "{\"ticket_id\":\"T-42\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "{\"status\":\"open\"}"}
        ],
        "antigravity": {"previous_interaction_id": "int_123"}
    });
    let follow_payload =
        openai_chat_to_interaction_create(&followup, "antigravity-preview-09-2026").unwrap();
    assert_eq!(follow_payload["previous_interaction_id"], "int_123");
    assert_eq!(follow_payload["input"].as_array().unwrap().len(), 1);
    assert_eq!(follow_payload["input"][0]["type"], "function_result");
    assert_eq!(follow_payload["input"][0]["name"], "lookup_ticket");
    assert_eq!(follow_payload["input"][0]["call_id"], "call_1");
    assert_eq!(follow_payload["input"][0]["result"]["status"], "open");
}

fn make_vk(id: &str, name: &str) -> crate::storage::VirtualKeyRecord {
    crate::storage::VirtualKeyRecord {
        id: id.to_string(),
        name: name.to_string(),
        key_prefix: "sk-og-test".to_string(),
        allowed_models: vec![],
        allowed_gateways: vec![],
        allowed_mcp_servers: Vec::new(),
        capture: "default".to_string(),
        max_budget_usd: None,
        spend_usd: 0.0,
        rpm_limit: None,
        tpm_limit: None,
        enabled: true,
        expires_at: None,
        metadata: json!({}),
        created_at: "2026-12-07T00:00:00Z".to_string(),
        last_used_at: None,
    }
}

fn make_record(caller: Option<&str>, caller_key_id: Option<&str>) -> AgentInteractionRecord {
    AgentInteractionRecord {
        id: "int_own_1".to_string(),
        gateway: "llm".to_string(),
        combo: "agent".to_string(),
        provider: "antigravity".to_string(),
        model: "antigravity-preview-09-2026".to_string(),
        key_id: "ag-k1".to_string(),
        key_index: Some(0),
        key_pool: None,
        status: "in_progress".to_string(),
        environment_id: None,
        previous_interaction_id: None,
        caller: caller.map(str::to_string),
        caller_key_id: caller_key_id.map(str::to_string),
        created_at: "2026-12-07T00:00:00Z".to_string(),
        updated_at: "2026-12-07T00:00:00Z".to_string(),
        duration_ms: 0.0,
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
        usage_logged: false,
        output_text: None,
        error_message: None,
        usage_json: None,
        last_response_json: None,
    }
}

#[test]
fn ownership_check_uses_immutable_key_id_and_allows_master() {
    let vk_a = AuthenticatedClient::VirtualKey(Box::new(make_vk("vk-id-a", "team-alpha")));
    let vk_b_same_name =
        AuthenticatedClient::VirtualKey(Box::new(make_vk("vk-id-b", "team-alpha")));
    let vk_spoof_master = AuthenticatedClient::VirtualKey(Box::new(make_vk("vk-id-c", "master")));

    let rec_a = make_record(Some("team-alpha"), Some("vk-id-a"));
    let rec_master = make_record(Some("master"), None);

    assert!(can_access_interaction(&vk_a, &rec_a));
    assert!(!can_access_interaction(&vk_b_same_name, &rec_a));
    assert!(!can_access_interaction(&vk_spoof_master, &rec_master));
    assert!(!can_access_interaction(
        &AuthenticatedClient::Anonymous,
        &rec_a
    ));
    assert!(can_access_interaction(&AuthenticatedClient::Master, &rec_a));
    assert!(can_access_interaction(
        &AuthenticatedClient::Master,
        &rec_master
    ));
}
