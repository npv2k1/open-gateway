use super::*;

/// Built-in canonical task schemas so clients only learn one contract per task
pub fn builtin_task_presets() -> Vec<TaskPreset> {
    vec![
        TaskPreset {
            task_type: TaskType::TextToAudio,
            suggested_id: "tts",
            label: "Text -> Audio (TTS)",
            description: "Convert text to speech audio using OpenAI TTS, ElevenLabs, Gemini Audio, or custom templates.",
            default_adapter: TaskAdapter::OpenaiTts,
            suggested_provider: None,
            suggested_model: Some("gpt-4o-mini-tts"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "voice": { "type": "string", "default": "alloy" },
                    "format": { "type": "string", "enum": ["mp3", "wav", "opus", "aac", "flac"], "default": "mp3" },
                    "speed": { "type": "number", "default": 1.0 }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "audio_base64": { "type": "string" },
                    "content_type": { "type": "string" },
                    "format": { "type": "string" },
                    "byte_length": { "type": "integer" }
                }
            }),
            sample_input: json!({
                "text": "Xin chào! Đây là phản hồi âm thanh từ Open Gateway.",
                "voice": "narrator",
                "format": "mp3",
                "speed": 1.0
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "stt",
            label: "Audio -> Text (STT)",
            description: "Transcribe audio bytes (base64 or multipart) across Whisper, Deepgram, Gemini, or custom templates.",
            default_adapter: TaskAdapter::OpenaiStt,
            suggested_provider: None,
            suggested_model: Some("whisper-1"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" },
                    "prompt": { "type": "string" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "language": { "type": "string" },
                    "duration_seconds": { "type": "number" }
                }
            }),
            sample_input: json!({
                "audio_base64": "",
                "format": "wav",
                "language": "vi"
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "groq-stt",
            label: "Groq Speech -> Text (Whisper)",
            description: "Dedicated Groq Whisper STT pipeline using provider 'groq-stt' (Free Tier: 20 RPM, 2,000 RPD, 7,200 audio sec/hr, 28,800 audio sec/day).",
            default_adapter: TaskAdapter::GroqStt,
            suggested_provider: Some("groq-stt"),
            suggested_model: Some("whisper-large-v3-turbo"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" },
                    "prompt": { "type": "string" },
                    "response_format": { "type": "string", "default": "verbose_json" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "language": { "type": "string" },
                    "duration_seconds": { "type": "number" }
                }
            }),
            sample_input: json!({
                "audio_base64": "",
                "format": "wav",
                "language": "vi",
                "response_format": "verbose_json"
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "asr-fallback",
            label: "ASR Fallback Combo (Groq -> Gemini)",
            description: "Priority ASR combo: Groq Whisper Free Tier first, automatic failover to Gemini audio transcription.",
            default_adapter: TaskAdapter::GroqStt,
            suggested_provider: Some("groq-stt"),
            suggested_model: Some("whisper-large-v3-turbo"),
            suggested_targets: vec![
                TaskPresetTarget {
                    provider: "groq-stt",
                    adapter: TaskAdapter::GroqStt,
                    model: "whisper-large-v3-turbo",
                    priority: 1,
                },
                TaskPresetTarget {
                    provider: "gemini",
                    adapter: TaskAdapter::GeminiStt,
                    model: "gemini-2.5-flash",
                    priority: 2,
                },
            ],
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" },
                    "prompt": { "type": "string" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "language": { "type": "string" },
                    "duration_seconds": { "type": "number" }
                }
            }),
            sample_input: json!({
                "audio_base64": "",
                "format": "wav",
                "language": "vi"
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "gcloud-stt",
            label: "Google Cloud Speech-to-Text",
            description: "Google Cloud Speech-to-Text (v1 API key or v2 Chirp 2/3 with OAuth2 Bearer + project_id).",
            default_adapter: TaskAdapter::GcloudStt,
            suggested_provider: Some("gcloud-stt"),
            suggested_model: Some("latest_long"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["audio_base64"],
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string", "default": "vi-VN" },
                    "prompt": { "type": "string" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "language": { "type": "string" },
                    "duration_seconds": { "type": "number" }
                }
            }),
            sample_input: json!({
                "audio_base64": "",
                "format": "wav",
                "language": "vi-VN"
            }),
        },
        TaskPreset {
            task_type: TaskType::AudioToText,
            suggested_id: "gemini-live-stt",
            label: "Gemini Live Realtime ASR (WebSocket)",
            description: "True realtime bidirectional WebSocket STT via Gemini Live API (WS /v1/tasks/gemini-live-stt/stream).",
            default_adapter: TaskAdapter::GeminiLiveStt,
            suggested_provider: Some("gemini"),
            suggested_model: Some("gemini-2.5-flash-native-audio-preview-12-2025"),
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "properties": {
                    "audio_base64": { "type": "string" },
                    "format": { "type": "string", "default": "wav" },
                    "language": { "type": "string" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" }
                }
            }),
            sample_input: json!({
                "language": "vi"
            }),
        },
        TaskPreset {
            task_type: TaskType::TextToImage,
            suggested_id: "text-to-image",
            label: "Text -> Image",
            description: "Generate images from a canonical prompt across OpenAI Images, Gemini Imagen, or custom providers.",
            default_adapter: TaskAdapter::OpenaiImage,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["prompt"],
                "properties": {
                    "prompt": { "type": "string" },
                    "size": { "type": "string", "default": "1024x1024" },
                    "n": { "type": "integer", "default": 1 }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "images": { "type": "array" }
                }
            }),
            sample_input: json!({
                "prompt": "Minimalist architectural gateway blueprint in isometric studio lighting",
                "size": "1024x1024",
                "n": 1
            }),
        },
        TaskPreset {
            task_type: TaskType::Embedding,
            suggested_id: "embed",
            label: "Text -> Embedding",
            description: "Normalize single or batch embeddings across OpenAI, Gemini, Jina, Voyage, or Ollama.",
            default_adapter: TaskAdapter::OpenaiEmbedding,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["input"],
                "properties": {
                    "input": { "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }] },
                    "dimensions": { "type": "integer" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "embeddings": { "type": "array" },
                    "dimensions": { "type": "integer" }
                }
            }),
            sample_input: json!({
                "input": ["Open Gateway routes multimodal requests.", "Vector search made simple."]
            }),
        },
        TaskPreset {
            task_type: TaskType::Rerank,
            suggested_id: "rerank",
            label: "Document Rerank",
            description: "Score and rank candidate documents against a query across Cohere and Jina Rerank.",
            default_adapter: TaskAdapter::JinaRerank,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["query", "documents"],
                "properties": {
                    "query": { "type": "string" },
                    "documents": { "type": "array", "items": { "type": "string" } },
                    "top_n": { "type": "integer", "default": 5 }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "results": { "type": "array" }
                }
            }),
            sample_input: json!({
                "query": "zero downtime config reload",
                "documents": [
                    "LiveGateway swaps Axum Router atomically without dropping TCP sockets.",
                    "PostgreSQL vacuum runs asynchronously."
                ],
                "top_n": 2
            }),
        },
        TaskPreset {
            task_type: TaskType::JevDecision,
            suggested_id: "decide",
            label: "Structured Decision (Jev)",
            description: "Calibrated System One classification & scoring via TypeSafe AI Jev.",
            default_adapter: TaskAdapter::JevSystemone,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "required": ["state", "questions"],
                "properties": {
                    "state": {},
                    "questions": { "type": "object" }
                }
            }),
            output_schema: json!({
                "type": "object",
                "properties": {
                    "answers": { "type": "object" }
                }
            }),
            sample_input: json!({
                "state": { "message": "API returned 502 during checkout!" },
                "questions": {
                    "is_incident": { "type": "noul", "instructions": "Is this a production outage?" },
                    "severity": { "type": "score", "instructions": "Rate the severity of this incident.", "criteria": ["low", "medium", "high"] }
                }
            }),
        },
        TaskPreset {
            task_type: TaskType::Custom,
            suggested_id: "custom-task",
            label: "Custom Mapped HTTP Task",
            description: "Declarative {{input.*}} / {{map:*}} request template and dot-path response mapping.",
            default_adapter: TaskAdapter::Template,
            suggested_provider: None,
            suggested_model: None,
            suggested_targets: vec![],
            input_schema: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } }
            }),
            output_schema: json!({
                "type": "object",
                "properties": { "result": {} }
            }),
            sample_input: json!({
                "text": "Hello world",
                "style": "formal"
            }),
        },
    ]
}
