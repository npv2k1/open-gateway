use super::*;

#[test]
fn prompt_cache_usage_is_normalized_across_provider_formats() {
    use crate::config::PromptCachePricing;

    let openai = extract_openai_usage(&json!({"usage": {
        "prompt_tokens": 900, "completion_tokens": 50,
        "prompt_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 200}
    }}));
    let openai_cache = openai.prompt_cache.unwrap();
    assert_eq!(openai_cache.uncached_input_tokens, 100);
    assert_eq!(openai_cache.cache_read_input_tokens, 600);
    assert_eq!(openai_cache.cache_write_input_tokens, 200);

    let deepseek = extract_openai_usage(&json!({"usage": {
        "prompt_tokens": 900, "completion_tokens": 20,
        "prompt_tokens_details": {"cached_tokens": 600},
        "prompt_cache_hit_tokens": 600, "prompt_cache_miss_tokens": 300
    }}));
    let deepseek_cache = deepseek.prompt_cache.unwrap();
    assert_eq!(deepseek_cache.cache_read_input_tokens, 600);
    assert_eq!(deepseek_cache.uncached_input_tokens, 300);

    let start = anthropic_usage(
        &json!({
            "input_tokens": 100, "cache_read_input_tokens": 600,
            "cache_creation_input_tokens": 200,
            "cache_creation": {"ephemeral_5m_input_tokens": 150, "ephemeral_1h_input_tokens": 50}
        }),
        UsageInfo::default(),
    );
    let end = anthropic_usage(&json!({"output_tokens": 50}), start);
    assert_eq!(
        end.prompt_tokens, 100,
        "retain the wallet's legacy input count"
    );
    assert_eq!(end.prompt_cache.unwrap().uncached_input_tokens, 100);
    assert_eq!(
        end.prompt_cache.unwrap().cache_write_long_input_tokens,
        Some(50)
    );
    let pricing = PromptCachePricing {
        input_per_million: 1.0,
        cache_read_per_million: 0.1,
        cache_write_per_million: Some(1.25),
        cache_write_long_per_million: Some(2.0),
        output_per_million: 3.0,
    };
    let priced = end.cache_accounting(Some(pricing)).unwrap();
    assert!((priced.upstream_cost_estimate_usd.unwrap() - 0.0005975).abs() < 1e-10);
    assert!((priced.cache_savings_estimate_usd.unwrap() - 0.0004525).abs() < 1e-10);
    assert!(start
        .cache_accounting(Some(pricing))
        .unwrap()
        .upstream_cost_estimate_usd
        .is_none());
    assert!(openai
        .cache_accounting(Some(pricing))
        .unwrap()
        .upstream_cost_estimate_usd
        .is_none());

    let no_cache_usage = extract_openai_usage(&json!({"usage": {
        "prompt_tokens": 900, "completion_tokens": 50
    }}));
    assert!(no_cache_usage.prompt_cache.is_none());
    assert!(openai_usage(&Value::Null, UsageInfo::default())
        .prompt_cache
        .is_none());
    let cold = openai_usage(
        &json!({
            "prompt_tokens": 900, "completion_tokens": 50,
            "prompt_tokens_details": {"cached_tokens": 0}
        }),
        UsageInfo::default(),
    );
    assert_eq!(cold.prompt_cache.unwrap().cache_read_input_tokens, 0);
}

#[test]
fn test_openai_to_anthropic_roundtrip() {
    let req = json!({
        "model": "smart-coding",
        "messages": [
            {"role": "system", "content": "Be concise."},
            {"role": "user", "content": "Write hello world"}
        ],
        "temperature": 0.2,
        "max_tokens": 512,
        "stream": false
    });

    let ant_req = openai_req_to_anthropic(&req, "claude-3-5-sonnet-latest").unwrap();
    assert_eq!(ant_req["model"], "claude-3-5-sonnet-latest");
    assert_eq!(ant_req["system"], "Be concise.");
    assert_eq!(ant_req["max_tokens"], 512);
    assert_eq!(ant_req["messages"][0]["role"], "user");

    let ant_resp = json!({
        "id": "msg_123",
        "type": "message",
        "role": "assistant",
        "content": [{"type": "text", "text": "print('hello')"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 12, "output_tokens": 8}
    });

    let (oa_resp, usage) = anthropic_resp_to_openai(&ant_resp, "smart-coding");
    assert_eq!(oa_resp["model"], "smart-coding");
    assert_eq!(
        oa_resp["choices"][0]["message"]["content"],
        "print('hello')"
    );
    assert_eq!(oa_resp["choices"][0]["finish_reason"], "stop");
    assert_eq!(usage.prompt_tokens, 12);
    assert_eq!(usage.completion_tokens, 8);
    assert_eq!(usage.total_tokens, 20);
}

#[test]
fn test_anthropic_to_openai_with_tools() {
    let ant_req = json!({
        "model": "claude-sonnet",
        "system": "You help with files.",
        "max_tokens": 1024,
        "tools": [{
            "name": "read_file",
            "description": "Read a file",
            "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
        }],
        "messages": [
            {"role": "user", "content": "Read Cargo.toml"}
        ]
    });

    let oa_req = anthropic_req_to_openai(&ant_req, "gpt-4o").unwrap();
    assert_eq!(oa_req["model"], "gpt-4o");
    assert_eq!(oa_req["messages"][0]["role"], "system");
    assert_eq!(oa_req["tools"][0]["function"]["name"], "read_file");

    let oa_resp = json!({
        "id": "chatcmpl-1",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {"name": "read_file", "arguments": "{\"path\":\"Cargo.toml\"}"}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 25, "completion_tokens": 15, "total_tokens": 40}
    });

    let (ant_resp, usage) = openai_resp_to_anthropic(&oa_resp, "claude-sonnet");
    assert_eq!(ant_resp["stop_reason"], "tool_use");
    assert_eq!(ant_resp["content"][0]["type"], "tool_use");
    assert_eq!(ant_resp["content"][0]["name"], "read_file");
    assert_eq!(ant_resp["content"][0]["input"]["path"], "Cargo.toml");
    assert_eq!(usage.total_tokens, 40);
}

#[test]
fn test_openai_gemini_translation() {
    let req = json!({
        "model": "gemini-pro",
        "messages": [
            {"role": "system", "content": "System prompt"},
            {"role": "user", "content": "Hi"}
        ],
            "max_tokens": 256,
            "response_format": {"type":"json_schema","json_schema":{"schema":{
                "type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]
            }}}
    });
    let gem_req = openai_req_to_gemini(&req).unwrap();
    assert_eq!(
        gem_req["systemInstruction"]["parts"][0]["text"],
        "System prompt"
    );
    assert_eq!(gem_req["contents"][0]["role"], "user");
    assert_eq!(gem_req["generationConfig"]["maxOutputTokens"], 256);

    assert_eq!(
        gem_req["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(
        gem_req["generationConfig"]["responseJsonSchema"],
        req["response_format"]["json_schema"]["schema"]
    );

    let gem_resp = json!({
        "candidates": [{
            "content": {"role": "model", "parts": [{"text": "Hello from Gemini"}]},
            "finishReason": "STOP"
        }],
        "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 4, "totalTokenCount": 11}
    });

    let (oa_resp, usage) = gemini_resp_to_openai(&gem_resp, "gemini-pro");
    assert_eq!(
        oa_resp["choices"][0]["message"]["content"],
        "Hello from Gemini"
    );
    assert_eq!(usage.prompt_tokens, 7);
    assert_eq!(usage.completion_tokens, 4);
    assert_eq!(usage.total_tokens, 11);
}

#[test]
fn test_count_embedding_input_tokens_and_gemini_usage() {
    assert_eq!(count_embedding_input_tokens(&json!({})), 0);
    assert_eq!(count_embedding_input_tokens(&json!({"input": ""})), 0);
    assert_eq!(count_embedding_input_tokens(&json!({"input": "abcd"})), 1);
    assert_eq!(count_embedding_input_tokens(&json!({"input": "abcde"})), 2);
    assert_eq!(
        count_embedding_input_tokens(&json!({"input": ["first doc", "second doc"]})),
        3 + 3
    );
    // Vietnamese UTF-8 text: 12+ bytes -> ceil(bytes / 4)
    let vi = "Xin chào thế giới";
    assert_eq!(
        count_embedding_input_tokens(&json!({"input": vi})),
        (vi.len() as u64).div_ceil(4)
    );
    // Token-ID arrays and nested token-ID arrays
    assert_eq!(
        count_embedding_input_tokens(&json!({"input": [1, 2, 3]})),
        3
    );
    assert_eq!(
        count_embedding_input_tokens(&json!({"input": [[1, 2], [3, 4, 5]]})),
        5
    );

    // Fallback when upstream omits usage
    let (out_fallback, u_fallback) = gemini_embedding_to_openai(
        &json!({"embedding": {"values": [0.1, 0.2]}}),
        "gemini-embedding-2",
        None,
        42,
    );
    assert_eq!(u_fallback.prompt_tokens, 42);
    assert_eq!(u_fallback.total_tokens, 42);
    assert_eq!(out_fallback["usage"]["prompt_tokens"], 42);
    assert_eq!(out_fallback["usage"]["total_tokens"], 42);

    // Prefer upstream usageMetadata
    let (out_meta, u_meta) = gemini_embedding_to_openai(
        &json!({
            "embedding": {"values": [0.1, 0.2]},
            "usageMetadata": {"promptTokenCount": 77}
        }),
        "gemini-embedding-2",
        None,
        42,
    );
    assert_eq!(u_meta.prompt_tokens, 77);
    assert_eq!(out_meta["usage"]["prompt_tokens"], 77);

    // Prefer batch statistics.tokenCount sum when present
    let (out_stats, u_stats) = gemini_embedding_to_openai(
        &json!({
            "embeddings": [
                {"values": [0.1], "statistics": {"tokenCount": 12}},
                {"values": [0.2], "statistics": {"token_count": 18}}
            ]
        }),
        "gemini-embedding-2",
        None,
        5,
    );
    assert_eq!(u_stats.prompt_tokens, 30);
    assert_eq!(out_stats["usage"]["total_tokens"], 30);
}

#[test]
fn test_gemini_unique_ids_and_thought_signature_roundtrip() {
    let storage = Storage::open_in_memory().unwrap();
    let gem_resp = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "text": "Checking files.", "thoughtSignature": "sig_text_abc" },
                    {
                        "functionCall": { "name": "read_file", "args": {"path": "Cargo.toml"} },
                        "thoughtSignature": "sig_fc_0"
                    },
                    {
                        "functionCall": { "name": "list_dir", "args": {"path": "."} }
                    }
                ]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 8, "totalTokenCount": 18}
    });

    let (oa_1, _) = gemini_resp_to_openai_with_store(&gem_resp, "gemini-3-flash", Some(&storage));
    let (oa_2, _) = gemini_resp_to_openai_with_store(&gem_resp, "gemini-3-flash", Some(&storage));

    let id1 = oa_1["choices"][0]["message"]["tool_calls"][0]["id"]
        .as_str()
        .unwrap();
    let id2 = oa_2["choices"][0]["message"]["tool_calls"][0]["id"]
        .as_str()
        .unwrap();
    assert!(id1.starts_with("call_"));
    assert_ne!(id1, id2);
    assert_eq!(
        oa_1["choices"][0]["message"]["tool_calls"][0]["extra_content"]["google"]
            ["thought_signature"],
        "sig_fc_0"
    );
    assert_eq!(
        oa_1["choices"][0]["message"]["extra_content"]["google"]["thought_signature"],
        "sig_text_abc"
    );

    // Turn 2 with stripped extra_content recovers thoughtSignature from SQLite storage
    let mut tc0 = oa_1["choices"][0]["message"]["tool_calls"][0].clone();
    tc0.as_object_mut().unwrap().remove("extra_content");
    let tc1 = oa_1["choices"][0]["message"]["tool_calls"][1].clone();

    let turn2_req = json!({
        "model": "gemini-3-flash",
        "messages": [
            {"role": "user", "content": "Inspect workspace"},
            {
                "role": "assistant",
                "content": "Checking files.",
                "extra_content": oa_1["choices"][0]["message"]["extra_content"],
                "tool_calls": [tc0, tc1]
            },
            {"role": "tool", "tool_call_id": tc1["id"].as_str().unwrap(), "content": "[\"src\"]"},
            {"role": "tool", "tool_call_id": id1, "content": "{\"ok\":true}"}
        ]
    });

    let gem_req =
        openai_req_to_gemini_with_context(&turn2_req, Some("gemini-3-flash"), Some(&storage))
            .unwrap();

    let model_parts = gem_req["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(model_parts[0]["thoughtSignature"], "sig_text_abc");
    assert_eq!(model_parts[1]["thoughtSignature"], "sig_fc_0");
    assert!(model_parts[2].get("thoughtSignature").is_none());

    // Consecutive tool results coalesced into one user turn in call order
    assert_eq!(gem_req["contents"].as_array().unwrap().len(), 3);
    let tool_user_parts = gem_req["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(gem_req["contents"][2]["role"], "user");
    assert_eq!(tool_user_parts.len(), 2);
    assert_eq!(tool_user_parts[0]["functionResponse"]["name"], "read_file");
    assert_eq!(tool_user_parts[1]["functionResponse"]["name"], "list_dir");
}

#[test]
fn test_gemini3_missing_signature_fallback_only_for_gem3() {
    let req = json!({
        "model": "gemini",
        "messages": [
            {"role": "user", "content": "Go"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "call_unknown_1", "type": "function", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "call_unknown_2", "type": "function", "function": {"name": "b", "arguments": "{}"}}
                ]
            }
        ]
    });

    let gem3_payload =
        openai_req_to_gemini_with_context(&req, Some("gemini-3.5-flash"), None).unwrap();
    let gem3_parts = gem3_payload["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(
        gem3_parts[0]["thoughtSignature"],
        GEMINI_SKIP_THOUGHT_SIGNATURE
    );
    assert!(gem3_parts[1].get("thoughtSignature").is_none());

    let gem2_payload =
        openai_req_to_gemini_with_context(&req, Some("gemini-2.5-flash"), None).unwrap();
    let gem2_parts = gem2_payload["contents"][1]["parts"].as_array().unwrap();
    assert!(gem2_parts[0].get("thoughtSignature").is_none());

    assert!(is_gemini_3_model("models/gemini-3.8-flash"));
    assert!(is_gemini_3_model("gemini-4-pro"));
    assert!(!is_gemini_3_model("gemini-flash-latest"));
}

#[test]
fn test_gemini_schema_normalization_and_tool_choice() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/tool.json",
        "$comment": "generated by zod",
        "$defs": {
            "PathArg": {
                "type": "string",
                "description": "Relative file path"
            },
            "CycleA": {
                "$ref": "#/$defs/CycleB"
            },
            "CycleB": {
                "$ref": "#/$defs/CycleA"
            }
        },
        "type": "object",
        "properties": {
            "path": { "$ref": "#/$defs/PathArg" },
            "mode": { "const": "readonly" },
            "tag": { "type": ["string", "null"] }
        },
        "required": ["path"],
        "additionalProperties": false
    });

    let norm = normalize_gemini_tool_schema(&schema);
    assert!(norm.get("$schema").is_none());
    assert!(norm.get("$id").is_none());
    assert!(norm.get("$comment").is_none());
    assert!(norm.get("$defs").is_none());
    assert_eq!(norm["properties"]["path"]["type"], "string");
    assert_eq!(norm["properties"]["mode"]["enum"], json!(["readonly"]));
    assert!(norm["properties"]["mode"].get("const").is_none());
    assert_eq!(norm["additionalProperties"], false);

    // Cyclic $ref must not stack overflow
    let cyclic = normalize_gemini_tool_schema(&json!({
        "$defs": {
            "Node": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Node" } } }
        },
        "$ref": "#/$defs/Node"
    }));
    assert_eq!(cyclic["type"], "object");

    // Shared refs must not expand exponentially
    let mut defs = Map::new();
    for i in 0..40 {
        let next = format!("#/$defs/N{}", i + 1);
        defs.insert(
            format!("N{i}"),
            json!({"type": "object", "properties": {"a": {"$ref": next}, "b": {"$ref": next}}}),
        );
    }
    defs.insert("N40".into(), json!({"type": "string"}));
    let wide = normalize_gemini_tool_schema(&json!({"$defs": defs, "$ref": "#/$defs/N0"}));
    assert!(wide.get("$defs").is_some());
    assert!(wide.to_string().len() < 200_000);

    // tool_choice mappings
    for (oa_choice, expected_mode, expected_allowed) in [
        (json!("auto"), "AUTO", None),
        (json!("none"), "NONE", None),
        (json!("required"), "ANY", None),
        (
            json!({"type": "function", "function": {"name": "search"}}),
            "ANY",
            Some(json!(["search"])),
        ),
    ] {
        let req = json!({
            "model": "gemini-3-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "search", "parameters": schema}
            }],
            "tool_choice": oa_choice
        });
        let gem = openai_req_to_gemini(&req).unwrap();
        assert_eq!(
            gem["toolConfig"]["functionCallingConfig"]["mode"],
            expected_mode
        );
        if let Some(allowed) = expected_allowed {
            assert_eq!(
                gem["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
                allowed
            );
        }
        let decl = &gem["tools"][0]["functionDeclarations"][0];
        assert!(decl.get("parameters").is_none());
        assert!(decl.get("parametersJsonSchema").is_some());
    }

    // Anthropic ingress tool_choice: none & tool
    let ant_req = json!({
        "model": "claude-sonnet",
        "max_tokens": 128,
        "messages": [{"role": "user", "content": "check"}],
        "tools": [{"name": "ping", "input_schema": {"type": "object", "properties": {}}}],
        "tool_choice": {"type": "none"}
    });
    let gem_from_ant = translate_chat_request(
        IngressFormat::Anthropic,
        ProviderFormat::Gemini,
        &ant_req,
        "gemini-3-flash",
    )
    .unwrap();
    assert_eq!(
        gem_from_ant["toolConfig"]["functionCallingConfig"]["mode"],
        "NONE"
    );
}

#[test]
fn anthropic_max_tokens_defaults_to_model_max_when_absent() {
    let req = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
    let ant = openai_req_to_anthropic(&req, "claude-sonnet-4-5").unwrap();
    assert_eq!(ant["max_tokens"], 32_000);
    let ant = openai_req_to_anthropic(&req, "claude-3-5-haiku-latest").unwrap();
    assert_eq!(ant["max_tokens"], 8192);
    let ant = openai_req_to_anthropic(&req, "claude-3-haiku-20240307").unwrap();
    assert_eq!(ant["max_tokens"], 4096);
    let explicit = json!({"model": "m", "max_tokens": 100, "messages": []});
    assert_eq!(
        openai_req_to_anthropic(&explicit, "claude-sonnet-4-5").unwrap()["max_tokens"],
        100
    );
}
