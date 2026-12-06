//! Multimodal detection, capability routing, and modality fallback bridge helpers
//!
//! Enables text-only or vision-only primary models to process image and audio inputs
//! by delegating modality extraction/transcription to configured sidecar/fallback models.

use crate::llm::types::IngressFormat;
use serde_json::{json, Value};

/// Summary of non-text media present in a chat completion request
#[derive(Debug, Clone, Default)]
pub struct RequestModalities {
    pub has_image: bool,
    pub has_audio: bool,
    pub images: Vec<Value>,
    pub audios: Vec<Value>,
    pub text_summary: String,
}

/// Inspect messages in an OpenAI or Anthropic chat request to find image and audio parts
pub fn detect_modalities(ingress: IngressFormat, req: &Value) -> RequestModalities {
    let mut out = RequestModalities::default();
    let mut texts: Vec<String> = Vec::new();

    if let Some(messages) = req.get("messages").and_then(Value::as_array) {
        for msg in messages {
            match msg.get("content") {
                Some(Value::String(s)) => {
                    let t = s.trim();
                    if !t.is_empty() {
                        texts.push(t.to_string());
                    }
                }
                Some(Value::Array(parts)) => {
                    for part in parts {
                        let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                        match (ingress, ptype) {
                            (IngressFormat::OpenAi, "image_url") => {
                                out.has_image = true;
                                out.images.push(part.clone());
                            }
                            (IngressFormat::Anthropic, "image") => {
                                out.has_image = true;
                                if let Some(src) = part.get("source") {
                                    if src.get("type").and_then(Value::as_str) == Some("base64") {
                                        let mime = src
                                            .get("media_type")
                                            .and_then(Value::as_str)
                                            .unwrap_or("image/png");
                                        let data =
                                            src.get("data").and_then(Value::as_str).unwrap_or("");
                                        out.images.push(json!({
                                            "type": "image_url",
                                            "image_url": {"url": format!("data:{};base64,{}", mime, data)}
                                        }));
                                    } else if let Some(url) = src.get("url").and_then(Value::as_str)
                                    {
                                        out.images.push(json!({
                                            "type": "image_url",
                                            "image_url": {"url": url}
                                        }));
                                    }
                                }
                            }
                            (_, "input_audio") => {
                                out.has_audio = true;
                                out.audios.push(part.clone());
                            }
                            (_, "audio") => {
                                out.has_audio = true;
                                if let Some(src) = part.get("source") {
                                    let mime = src
                                        .get("media_type")
                                        .and_then(Value::as_str)
                                        .unwrap_or("audio/wav");
                                    let fmt = mime.split('/').nth(1).unwrap_or("wav");
                                    let data =
                                        src.get("data").and_then(Value::as_str).unwrap_or("");
                                    out.audios.push(json!({
                                        "type": "input_audio",
                                        "input_audio": {"data": data, "format": fmt}
                                    }));
                                } else {
                                    out.audios.push(part.clone());
                                }
                            }
                            (_, "text") => {
                                if let Some(t) = part.get("text").and_then(Value::as_str) {
                                    let trimmed = t.trim();
                                    if !trimmed.is_empty() {
                                        texts.push(trimmed.to_string());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    out.text_summary = texts.join("\n");
    out
}

/// Build an OpenAI-format helper request to extract visual understanding from images
pub fn build_vision_bridge_request(
    helper_model: &str,
    images: &[Value],
    user_text_context: &str,
    custom_prompt: Option<&str>,
) -> Value {
    let sys_prompt = custom_prompt.unwrap_or(
        "You are a vision preprocessing assistant for a downstream text model. Describe every uploaded image in high detail, transcribe all visible text/OCR/code/numbers verbatim, and highlight anything relevant to the user's question.",
    );

    let mut content_parts = Vec::with_capacity(images.len() + 1);
    let instruction = if user_text_context.trim().is_empty() {
        "Analyze the attached image(s) thoroughly and transcribe any visible text.".to_string()
    } else {
        format!(
            "Analyze the attached image(s) so a downstream model can answer the user's request.\nUser request context: {}",
            user_text_context
        )
    };
    content_parts.push(json!({ "type": "text", "text": instruction }));
    content_parts.extend(images.iter().cloned());

    json!({
        "model": helper_model,
        "stream": false,
        "messages": [
            { "role": "system", "content": sys_prompt },
            { "role": "user", "content": content_parts }
        ]
    })
}

/// Build an OpenAI-format helper request to transcribe/analyze audio clips
pub fn build_audio_bridge_request(
    helper_model: &str,
    audios: &[Value],
    user_text_context: &str,
    custom_prompt: Option<&str>,
) -> Value {
    let sys_prompt = custom_prompt.unwrap_or(
        "You are an audio transcription and understanding assistant for a downstream text model. Transcribe speech verbatim (preserving language), note tone/non-speech cues if relevant, and summarize key points for the downstream model.",
    );

    let mut content_parts = Vec::with_capacity(audios.len() + 1);
    let instruction = if user_text_context.trim().is_empty() {
        "Transcribe and summarize all attached audio clip(s) accurately.".to_string()
    } else {
        format!(
            "Transcribe and analyze the attached audio so a downstream model can respond to the user.\nUser request context: {}",
            user_text_context
        )
    };
    content_parts.push(json!({ "type": "text", "text": instruction }));
    content_parts.extend(audios.iter().cloned());

    json!({
        "model": helper_model,
        "stream": false,
        "messages": [
            { "role": "system", "content": sys_prompt },
            { "role": "user", "content": content_parts }
        ]
    })
}

/// Extract the assistant text returned by an internal non-streaming OpenAI chat response
pub fn extract_assistant_text_from_openai_resp(resp: &Value) -> String {
    resp.get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Strip unsupported binary parts from `req` and inject bridged context text
pub fn rewrite_request_with_bridge_context(
    ingress: IngressFormat,
    req: &Value,
    strip_images: bool,
    vision_context: Option<&str>,
    strip_audio: bool,
    audio_context: Option<&str>,
) -> Value {
    let mut out = req.clone();
    let Some(messages) = out.get_mut("messages").and_then(Value::as_array_mut) else {
        return out;
    };

    for msg in messages.iter_mut() {
        let Some(content_arr) = msg.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        content_arr.retain(|part| {
            let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
            match (ingress, ptype) {
                (IngressFormat::OpenAi, "image_url") => !strip_images,
                (IngressFormat::Anthropic, "image") => !strip_images,
                (_, "input_audio") | (_, "audio") => !strip_audio,
                _ => true,
            }
        });
    }

    let mut bridge_sections: Vec<String> = Vec::new();
    if let Some(vc) = vision_context.filter(|s| !s.trim().is_empty()) {
        bridge_sections.push(format!(
            "[Vision Analysis from Fallback Model]:\n{}",
            vc.trim()
        ));
    }
    if let Some(ac) = audio_context.filter(|s| !s.trim().is_empty()) {
        bridge_sections.push(format!(
            "[Audio Transcript from Fallback Model]:\n{}",
            ac.trim()
        ));
    }

    if !bridge_sections.is_empty() {
        let combined = bridge_sections.join("\n\n");
        if let Some(last_user) = messages
            .iter_mut()
            .rev()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        {
            match last_user.get_mut("content") {
                Some(Value::String(s)) => {
                    *s = format!("{}\n\n{}", s, combined);
                }
                Some(Value::Array(arr)) => {
                    arr.push(json!({ "type": "text", "text": combined }));
                }
                _ => {
                    last_user["content"] = json!(combined);
                }
            }
        } else {
            messages.push(json!({ "role": "user", "content": combined }));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_and_rewrite_multimodal_request() {
        let req = json!({
            "model": "text-only-combo",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": "What is in this image and audio?" },
                        { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw==" } },
                        { "type": "input_audio", "input_audio": { "data": "UklGRg==", "format": "wav" } }
                    ]
                }
            ]
        });

        let mods = detect_modalities(IngressFormat::OpenAi, &req);
        assert!(mods.has_image);
        assert!(mods.has_audio);
        assert_eq!(mods.images.len(), 1);
        assert_eq!(mods.audios.len(), 1);
        assert_eq!(mods.text_summary, "What is in this image and audio?");

        let rewritten = rewrite_request_with_bridge_context(
            IngressFormat::OpenAi,
            &req,
            true,
            Some("A red stop sign"),
            true,
            Some("Speaker says: turn left."),
        );

        let parts = rewritten["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .contains("[Vision Analysis from Fallback Model]:\nA red stop sign"));
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .contains("[Audio Transcript from Fallback Model]:\nSpeaker says: turn left."));
    }
}
