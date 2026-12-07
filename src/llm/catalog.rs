//! Built-in catalog of common LLM, Embedding, Rerank, and Jev providers and models

use crate::config::{ProviderFormat, UpstreamKeyLimits};
use serde::Serialize;

/// Metadata for a well-known upstream model in the catalog
#[derive(Debug, Clone, Serialize)]
pub struct CatalogModel {
    pub id: &'static str,
    pub name: &'static str,
    pub context_window: u32,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub supports_tools: bool,
    pub supports_vision: bool,
    pub supports_audio: bool,
    /// One of: "chat", "embedding", "jev", "audio", "image", "rerank"
    pub model_type: &'static str,
}

#[allow(clippy::too_many_arguments)]
const fn chat_model(
    id: &'static str,
    name: &'static str,
    context_window: u32,
    input_cost_per_million: f64,
    output_cost_per_million: f64,
    supports_tools: bool,
    supports_vision: bool,
    supports_audio: bool,
) -> CatalogModel {
    CatalogModel {
        id,
        name,
        context_window,
        input_cost_per_million,
        output_cost_per_million,
        supports_tools,
        supports_vision,
        supports_audio,
        model_type: "chat",
    }
}

#[allow(clippy::too_many_arguments)]
const fn live_model(
    id: &'static str,
    name: &'static str,
    context_window: u32,
    input_cost_per_million: f64,
    output_cost_per_million: f64,
    supports_tools: bool,
    supports_vision: bool,
    supports_audio: bool,
) -> CatalogModel {
    CatalogModel {
        id,
        name,
        context_window,
        input_cost_per_million,
        output_cost_per_million,
        supports_tools,
        supports_vision,
        supports_audio,
        model_type: "live",
    }
}

pub(crate) const GEMINI_LIVE_TRANSCRIBE_MODEL: &str = "gemini-3.5-transcribe-live";

pub(super) const GEMINI_DECISION_MODEL: &str = "gemini-decision-1";

pub(crate) fn is_gemini_decision_model(model: &str) -> bool {
    model.strip_prefix("models/").unwrap_or(model) == GEMINI_DECISION_MODEL
}

pub(super) const GEMINI_EMBEDDING_MODEL: &str = "gemini-embedding-2";
pub(super) const RETIRED_GEMINI_EMBEDDING_MODEL: &str = "text-embedding-004";

const fn embed_model(
    id: &'static str,
    name: &'static str,
    context_window: u32,
    input_cost_per_million: f64,
) -> CatalogModel {
    CatalogModel {
        id,
        name,
        context_window,
        input_cost_per_million,
        output_cost_per_million: 0.0,
        supports_tools: false,
        supports_vision: false,
        supports_audio: false,
        model_type: "embedding",
    }
}

const fn typed_model(
    id: &'static str,
    name: &'static str,
    context_window: u32,
    input_cost_per_million: f64,
    output_cost_per_million: f64,
    model_type: &'static str,
) -> CatalogModel {
    CatalogModel {
        id,
        name,
        context_window,
        input_cost_per_million,
        output_cost_per_million,
        supports_tools: false,
        supports_vision: false,
        supports_audio: false,
        model_type,
    }
}

/// Header key/value pair recommended by a catalog provider
#[derive(Debug, Clone, Serialize)]
pub struct CatalogHeader {
    pub name: &'static str,
    pub value: &'static str,
}

/// Template placeholder field required by a catalog provider's `base_url`
#[derive(Debug, Clone, Serialize)]
pub struct CatalogUrlField {
    pub name: &'static str,
    pub label: &'static str,
    pub placeholder: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_var: Option<&'static str>,
}

/// Built-in provider preset entry
#[derive(Debug, Clone, Serialize)]
pub struct CatalogProvider {
    pub id: &'static str,
    pub name: &'static str,
    /// One of: "frontier", "coding_budget", "aggregator_fast", "local"
    pub category: &'static str,
    pub format: ProviderFormat,
    pub base_url: &'static str,
    pub description: &'static str,
    pub requires_api_key: bool,
    pub api_key_hint: &'static str,
    pub env_var: Option<&'static str>,
    pub docs_url: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub url_fields: Vec<CatalogUrlField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_key_limits: Option<UpstreamKeyLimits>,
    pub default_headers: Vec<CatalogHeader>,
    pub models: Vec<CatalogModel>,
}

/// Return the curated catalog of LLM, Embedding, STT, Rerank, and Jev providers
pub fn builtin_provider_catalog() -> Vec<CatalogProvider> {
    // Preset URLs, models, context windows, and pricing verified against official provider docs on 2026-12-07.
    vec![
        // ---- Frontier Cloud ----
        CatalogProvider {
            id: "openai",
            name: "OpenAI",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://api.openai.com/v1",
            description: "Official OpenAI API (GPT-6.2/6.1/6, GPT-4.1, Audio, Embeddings, Images)",
            requires_api_key: true,
            api_key_hint: "sk-proj-...",
            env_var: Some("OPENAI_API_KEY"),
            docs_url: "https://platform.openai.com/docs",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gpt-6.2-astra", "GPT-6.2 Astra", 1_050_000, 8.0, 40.0, true, true, false),
                chat_model("gpt-6.2-sol", "GPT-6.2 Sol", 1_050_000, 2.0, 10.0, true, true, false),
                chat_model("gpt-6.1-terra", "GPT-6.1 Terra", 1_050_000, 1.0, 5.0, true, true, false),
                chat_model("gpt-6-luna", "GPT-6 Luna", 1_050_000, 0.10, 0.50, true, true, false),
                chat_model("gpt-4.1", "GPT-4.1", 1_047_576, 2.0, 8.0, true, true, false),
                chat_model("gpt-4.1-mini", "GPT-4.1 Mini", 1_047_576, 0.4, 1.6, true, true, false),
                chat_model("gpt-4o-mini", "GPT-4o Mini", 128_000, 0.15, 0.6, true, true, false),
                embed_model("text-embedding-3-small", "Text Embedding 3 Small", 8_191, 0.02),
                embed_model("text-embedding-3-large", "Text Embedding 3 Large", 8_191, 0.13),
                typed_model("gpt-4o-mini-tts", "GPT-4o Mini TTS", 4_096, 0.6, 12.0, "audio"),
                typed_model("whisper-1", "Whisper STT", 4_096, 0.0, 0.0, "audio"),
                typed_model("gpt-image-1", "GPT Image 1", 4_096, 5.0, 0.0, "image"),
                live_model("gpt-realtime", "GPT Realtime", 128_000, 4.0, 16.0, true, true, true),
                live_model("gpt-realtime-mini", "GPT Realtime Mini", 128_000, 0.6, 2.4, true, true, true),
            ],
        },
        CatalogProvider {
            id: "anthropic",
            name: "Anthropic",
            category: "frontier",
            format: ProviderFormat::Anthropic,
            base_url: "https://api.anthropic.com",
            description: "Anthropic Claude Messages API (Claude Fable 5.2, Opus/Sonnet/Haiku 5.5)",
            requires_api_key: true,
            api_key_hint: "sk-ant-api03-...",
            env_var: Some("ANTHROPIC_API_KEY"),
            docs_url: "https://platform.claude.com/docs/en/pricing",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("claude-fable-5-2", "Claude Fable 5.2", 1_000_000, 8.0, 40.0, true, true, false),
                chat_model("claude-opus-5-5", "Claude Opus 5.5", 1_000_000, 4.0, 20.0, true, true, false),
                chat_model("claude-sonnet-5-5", "Claude Sonnet 5.5", 1_000_000, 2.0, 10.0, true, true, false),
                chat_model("claude-haiku-5-5", "Claude Haiku 5.5", 1_000_000, 0.10, 0.50, true, true, false),
                chat_model("claude-sonnet-4-20250514", "Claude Sonnet 4", 200_000, 3.0, 15.0, true, true, false),
            ],
        },
        CatalogProvider {
            id: "gemini",
            name: "Google Gemini",
            category: "frontier",
            format: ProviderFormat::Gemini,
            base_url: "https://generativelanguage.googleapis.com",
            description: "Google AI Studio Gemini API (Gemini 4 & 3, Vision, Audio, Live & Embeddings)",
            requires_api_key: true,
            api_key_hint: "AIza...",
            env_var: Some("GEMINI_API_KEY"),
            docs_url: "https://ai.google.dev/gemini-api/docs",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gemini-4-carbon", "Gemini 4 Carbon", 1_048_576, 4.0, 20.0, true, true, true),
                chat_model("gemini-4-hydrogen", "Gemini 4 Hydrogen", 1_048_576, 1.50, 7.50, true, true, true),
                chat_model("gemini-4-neon", "Gemini 4 Neon", 1_048_576, 3.0, 15.0, true, true, true),
                chat_model("gemini-3.8-flash", "Gemini 3.8 Flash", 1_048_576, 0.75, 3.75, true, true, true),
                chat_model("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite", 1_048_576, 0.25, 1.50, true, true, true),
                chat_model("gemini-2.5-pro", "Gemini 2.5 Pro", 1_048_576, 1.25, 10.0, true, true, true),
                chat_model("gemini-2.5-flash", "Gemini 2.5 Flash", 1_048_576, 0.15, 0.6, true, true, true),
                typed_model("gemini-2.5-flash-native-audio-preview-12-2025", "Gemini 2.5 Flash Native Audio (Live)", 131_072, 0.0, 0.0, "audio"),
                CatalogModel {
                    id: "gemini-4-live",
                    name: "Gemini 4 Live",
                    context_window: 128_000,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_tools: true,
                    supports_vision: true,
                    supports_audio: true,
                    model_type: "live",
                },
                CatalogModel {
                    id: "gemini-4-live-translate",
                    name: "Gemini 4 Live Translate",
                    context_window: 128_000,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_tools: false,
                    supports_vision: false,
                    supports_audio: true,
                    model_type: "live",
                },
                CatalogModel {
                    id: "gemini-3.8-live",
                    name: "Gemini 3.8 Live",
                    context_window: 128_000,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_tools: true,
                    supports_vision: true,
                    supports_audio: true,
                    model_type: "live",
                },
                CatalogModel {
                    id: "gemini-3.8-live-extended-thinking",
                    name: "Gemini 3.8 Live Extended Thinking",
                    context_window: 128_000,
                    input_cost_per_million: 0.0,
                    output_cost_per_million: 0.0,
                    supports_tools: true,
                    supports_vision: true,
                    supports_audio: true,
                    model_type: "live",
                },
                typed_model(GEMINI_DECISION_MODEL, "Gemini Decision 1", 262_144, 0.10, 0.0, "decision"),
                embed_model(GEMINI_EMBEDDING_MODEL, "Gemini Embedding 2", 8_192, 0.20),
                embed_model("gemini-embedding-001", "Gemini Embedding 001", 2_048, 0.0),
            ],
        },
        CatalogProvider {
            id: "gemini-live-transcribe",
            name: "Gemini Live Transcribe",
            category: "frontier",
            format: ProviderFormat::Gemini,
            base_url: "https://generativelanguage.googleapis.com",
            description: "Realtime speech-to-text via the STT gateway WebSocket /audio/stream endpoint",
            requires_api_key: true,
            api_key_hint: "AIza...",
            env_var: Some("GEMINI_API_KEY"),
            docs_url: "https://aistudio.google.com/docs/live-api/live-transcribe",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![CatalogModel {
                supports_audio: true,
                ..typed_model(
                    GEMINI_LIVE_TRANSCRIBE_MODEL,
                    "Gemini 3.5 Transcribe Live",
                    0,
                    0.0,
                    0.0,
                    "audio",
                )
            }],
        },
        CatalogProvider {
            id: "gemini-antigravity",
            name: "Gemini Antigravity Agent",
            category: "frontier",
            format: ProviderFormat::GeminiInteractions,
            base_url: "https://generativelanguage.googleapis.com/v1beta",
            description: "Google Gemini Antigravity Agent (Interactions API /v1beta/interactions with remote/local environment, background polling & tools)",
            requires_api_key: true,
            api_key_hint: "AIza...",
            env_var: Some("GEMINI_API_KEY"),
            docs_url: "https://aistudio.google.com/docs/antigravity-agent?codelanguage=rest",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![CatalogHeader {
                name: "Api-Revision",
                value: "2026-05-20",
            }],
            models: vec![
                chat_model("antigravity-preview-09-2026", "Antigravity Preview (09-2026)", 1_048_576, 1.25, 10.0, true, true, false),
                chat_model("gemini-4-hydrogen", "Gemini 4 Hydrogen (Antigravity Default)", 1_048_576, 1.25, 10.0, true, true, false),
                chat_model("gemini-4-carbon", "Gemini 4 Carbon", 1_048_576, 1.25, 10.0, true, true, false),
                chat_model("gemini-4-neon", "Gemini 4 Neon", 1_048_576, 1.25, 10.0, true, true, false),
                chat_model("gemini-3.8-flash", "Gemini 3.8 Flash", 1_048_576, 0.30, 1.20, true, true, false),
                chat_model("gemini-3.6-flash", "Gemini 3.6 Flash", 1_048_576, 0.20, 0.80, true, true, false),
                chat_model("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite", 1_048_576, 0.10, 0.40, true, true, false),
            ],
        },
        CatalogProvider {
            id: "gcloud-stt",
            name: "Google Cloud Speech-to-Text",
            category: "frontier",
            format: ProviderFormat::Gemini,
            base_url: "https://speech.googleapis.com",
            description: "Google Cloud Speech-to-Text (v1 speech:recognize with API key, or v2 Chirp 2/3 with OAuth2 Bearer & project_id)",
            requires_api_key: true,
            api_key_hint: "AIza... (v1 API key) or ya29... (v2 OAuth2 token)",
            env_var: Some("GOOGLE_CLOUD_STT_API_KEY"),
            docs_url: "https://cloud.google.com/speech-to-text/docs/reference/rest",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                typed_model("latest_long", "Cloud STT v1 Latest Long", 4_096, 0.0, 0.0, "audio"),
                typed_model("latest_short", "Cloud STT v1 Latest Short", 4_096, 0.0, 0.0, "audio"),
                typed_model("chirp_3", "Cloud STT v2 Chirp 3", 4_096, 0.0, 0.0, "audio"),
                typed_model("chirp_2", "Cloud STT v2 Chirp 2", 4_096, 0.0, 0.0, "audio"),
                typed_model("default", "Cloud STT v1 Default", 4_096, 0.0, 0.0, "audio"),
            ],
        },
        CatalogProvider {
            id: "google-tts",
            name: "Google Cloud Text-to-Speech",
            category: "frontier",
            format: ProviderFormat::Gemini,
            base_url: "https://texttospeech.googleapis.com",
            description: "Google Cloud Text-to-Speech v1 (Neural2, WaveNet, Standard, Chirp 3 HD; priced per 1M characters)",
            requires_api_key: true,
            api_key_hint: "AIza...",
            env_var: Some("GOOGLE_CLOUD_TTS_API_KEY"),
            docs_url: "https://cloud.google.com/text-to-speech/docs/reference/rest",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                typed_model("en-US-Neural2-C", "Neural2 (en-US Female)", 5_000, 16.0, 0.0, "audio"),
                typed_model("vi-VN-Wavenet-A", "WaveNet (vi-VN Female)", 5_000, 16.0, 0.0, "audio"),
                typed_model("en-US-Standard-C", "Standard (en-US Female)", 5_000, 4.0, 0.0, "audio"),
                typed_model("en-US-Chirp3-HD-Aoede", "Chirp 3 HD (en-US)", 5_000, 30.0, 0.0, "audio"),
            ],
        },
        CatalogProvider {
            id: "edge-tts",
            name: "Microsoft Edge TTS",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://speech.platform.bing.com",
            description: "Microsoft Edge Read Aloud WebSocket TTS (free, no API key — unofficial / no SLA, MP3 only)",
            requires_api_key: false,
            api_key_hint: "(no API key required)",
            env_var: None,
            docs_url: "https://github.com/rany2/edge-tts",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                typed_model("en-US-AriaNeural", "Edge Aria (en-US Female)", 3_000, 0.0, 0.0, "audio"),
                typed_model("en-US-GuyNeural", "Edge Guy (en-US Male)", 3_000, 0.0, 0.0, "audio"),
                typed_model("vi-VN-HoaiMyNeural", "Edge HoaiMy (vi-VN Female)", 3_000, 0.0, 0.0, "audio"),
                typed_model("en-GB-SoniaNeural", "Edge Sonia (en-GB Female)", 3_000, 0.0, 0.0, "audio"),
                typed_model("ja-JP-NanamiNeural", "Edge Nanami (ja-JP Female)", 3_000, 0.0, 0.0, "audio"),
            ],
        },
        CatalogProvider {
            id: "typesafe",
            name: "TypeSafe AI (Jev)",
            category: "frontier",
            format: ProviderFormat::Jev,
            base_url: "https://api.typesafe.ai",
            description: "Jev System One calibrated structured decision models (choice, score, noul)",
            requires_api_key: true,
            api_key_hint: "jv_live_...",
            env_var: Some("TYPESAFE_API_KEY"),
            docs_url: "https://api.typesafe.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                typed_model("jev-latest", "Jev Latest", 32_768, 0.1, 0.2, "jev"),
                typed_model("typesafe/jev-1.13", "Jev 1.13", 32_768, 0.1, 0.2, "jev"),
                typed_model("jev-1.13-mini", "Jev 1.13 Mini", 16_384, 0.04, 0.08, "jev"),
            ],
        },
        CatalogProvider {
            id: "cloudflare-clef",
            name: "Cloudflare Workers AI (Clef)",
            category: "aggregator_fast",
            format: ProviderFormat::CloudflareClef,
            base_url: "https://api.cloudflare.com/client/v4",
            description: "Cloudflare Clef & Clef-flash Jev-compatible decision models (requires Cloudflare account_id & API token)",
            requires_api_key: true,
            api_key_hint: "Cloudflare API token",
            env_var: Some("CLOUDFLARE_API_TOKEN"),
            docs_url: "https://developers.cloudflare.com/workers-ai/models/clef/",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                CatalogModel {
                    id: "clef",
                    name: "Cloudflare Clef (27B)",
                    context_window: 65_536,
                    input_cost_per_million: 0.24,
                    output_cost_per_million: 0.0,
                    supports_tools: false,
                    supports_vision: true,
                    supports_audio: false,
                    model_type: "decision",
                },
                CatalogModel {
                    id: "clef-flash",
                    name: "Cloudflare Clef Flash (9B)",
                    context_window: 24_576,
                    input_cost_per_million: 0.038,
                    output_cost_per_million: 0.0,
                    supports_tools: false,
                    supports_vision: true,
                    supports_audio: false,
                    model_type: "decision",
                },
            ],
        },
        CatalogProvider {
            id: "xai",
            name: "xAI (Grok)",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://api.x.ai/v1",
            description: "xAI Grok 4.7 / 4.3 models via OpenAI-compatible API",
            requires_api_key: true,
            api_key_hint: "xai-...",
            env_var: Some("XAI_API_KEY"),
            docs_url: "https://docs.x.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("grok-4.7", "Grok 4.7", 500_000, 2.0, 6.0, true, true, false),
                chat_model("grok-4.3", "Grok 4.3", 1_000_000, 1.25, 2.50, true, true, false),
                chat_model("grok-build-0.1", "Grok Build 0.1", 256_000, 1.0, 2.0, true, false, false),
            ],
        },

        // ---- Coding, Embeddings & Budget ----
        CatalogProvider {
            id: "deepseek",
            name: "DeepSeek",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.deepseek.com/v1",
            description: "DeepSeek-V4 Pro & DeepSeek Flash (1M context; pair V4 Pro with Vision/Audio fallback)",
            requires_api_key: true,
            api_key_hint: "sk-...",
            env_var: Some("DEEPSEEK_API_KEY"),
            docs_url: "https://api-docs.deepseek.com",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-v4-pro", "DeepSeek V4 Pro", 1_000_000, 1.32, 3.96, true, false, false),
                chat_model("deepseek-flash", "DeepSeek Flash (V4.1)", 1_000_000, 0.30, 1.20, true, true, false),
            ],
        },
        CatalogProvider {
            id: "qwen",
            name: "Alibaba Qwen (DashScope)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            description: "Qwen 4 Max, Qwen Plus/Turbo & Qwen2.5-Coder via DashScope International",
            requires_api_key: true,
            api_key_hint: "sk-...",
            env_var: Some("DASHSCOPE_API_KEY"),
            docs_url: "https://www.alibabacloud.com/help/en/model-studio",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("qwen4-max", "Qwen 4 Max", 1_048_576, 1.50, 4.50, true, true, false),
                chat_model("qwen-plus", "Qwen Plus", 131_072, 0.4, 1.2, true, false, false),
                chat_model("qwen-turbo", "Qwen Turbo", 1_000_000, 0.05, 0.2, true, false, false),
                chat_model("qwen2.5-coder-32b-instruct", "Qwen 2.5 Coder 32B", 131_072, 0.2, 0.6, true, false, false),
            ],
        },
        CatalogProvider {
            id: "zhipu",
            name: "Zhipu AI (GLM)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://open.bigmodel.cn/api/paas/v4",
            description: "Zhipu GLM-5.3 / GLM-5.3-Flash / GLM-4-Flash (China mainland open.bigmodel.cn)",
            requires_api_key: true,
            api_key_hint: "id.secret",
            env_var: Some("ZHIPU_API_KEY"),
            docs_url: "https://open.bigmodel.cn/dev/api",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("glm-5.3", "GLM-5.3", 200_000, 1.40, 4.40, true, true, false),
                chat_model("glm-5.3-flash", "GLM-5.3 Flash", 200_000, 0.10, 0.30, true, true, false),
                chat_model("glm-4-flash", "GLM-4 Flash (Free)", 128_000, 0.0, 0.0, true, false, false),
            ],
        },
        CatalogProvider {
            id: "moonshot",
            name: "Moonshot AI (Kimi)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.moonshot.ai/v1",
            description: "Kimi K3.1 Pro / K3 (1M context) & Moonshot OpenAI-compatible API",
            requires_api_key: true,
            api_key_hint: "sk-...",
            env_var: Some("MOONSHOT_API_KEY"),
            docs_url: "https://platform.moonshot.ai/docs",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("kimi-k3.1-pro", "Kimi K3.1 Pro", 1_048_576, 2.0, 10.0, true, true, false),
                chat_model("kimi-k3", "Kimi K3", 1_048_576, 3.0, 15.0, true, true, false),
                chat_model("kimi-k2-0711-preview", "Kimi K2", 128_000, 0.6, 2.5, true, false, false),
            ],
        },
        CatalogProvider {
            id: "mistral",
            name: "Mistral AI",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.mistral.ai/v1",
            description: "Mistral Large 4, Medium 3.5, Codestral & Mistral Embed",
            requires_api_key: true,
            api_key_hint: "...",
            env_var: Some("MISTRAL_API_KEY"),
            docs_url: "https://docs.mistral.ai/inference/pricing/",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("mistral-large-latest", "Mistral Large 4", 1_048_576, 0.70, 2.10, true, true, false),
                chat_model("mistral-medium-latest", "Mistral Medium 3.5", 256_000, 1.50, 7.50, true, true, false),
                chat_model("codestral-latest", "Codestral", 256_000, 0.3, 0.9, true, false, false),
                embed_model("mistral-embed", "Mistral Embed", 8_192, 0.1),
            ],
        },
        CatalogProvider {
            id: "jina",
            name: "Jina AI",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.jina.ai/v1",
            description: "Jina Embeddings v3 & Multilingual Reranker v2",
            requires_api_key: true,
            api_key_hint: "jina_...",
            env_var: Some("JINA_API_KEY"),
            docs_url: "https://jina.ai/embeddings",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                embed_model("jina-embeddings-v3", "Jina Embeddings v3", 8_192, 0.02),
                embed_model("jina-clip-v2", "Jina CLIP v2", 8_192, 0.02),
                typed_model("jina-reranker-v2-base-multilingual", "Jina Reranker v2", 8_192, 0.02, 0.0, "rerank"),
            ],
        },
        CatalogProvider {
            id: "voyage",
            name: "Voyage AI",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.voyageai.com/v1",
            description: "High-accuracy retrieval & code embeddings (OpenAI-compatible /embeddings)",
            requires_api_key: true,
            api_key_hint: "pa-...",
            env_var: Some("VOYAGE_API_KEY"),
            docs_url: "https://docs.voyageai.com",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                embed_model("voyage-3", "Voyage 3", 32_000, 0.06),
                embed_model("voyage-3-lite", "Voyage 3 Lite", 32_000, 0.02),
                embed_model("voyage-code-3", "Voyage Code 3", 32_000, 0.18),
            ],
        },
        CatalogProvider {
            id: "cohere",
            name: "Cohere",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.cohere.com/compatibility/v1",
            description: "Cohere Command, Embed v4 & Rerank v3.5",
            requires_api_key: true,
            api_key_hint: "...",
            env_var: Some("COHERE_API_KEY"),
            docs_url: "https://docs.cohere.com",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("command-a-03-2025", "Command A", 256_000, 2.5, 10.0, true, false, false),
                embed_model("embed-v4.0", "Embed v4", 128_000, 0.12),
                typed_model("rerank-v3.5", "Rerank v3.5", 4_096, 2.0, 0.0, "rerank"),
            ],
        },

        // ---- Aggregators & Fast Inference ----
        CatalogProvider {
            id: "openrouter",
            name: "OpenRouter",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://openrouter.ai/api/v1",
            description: "Unified aggregator for 300+ paid & free-tier models (incl. Vision, Audio & Jev)",
            requires_api_key: true,
            api_key_hint: "sk-or-v1-...",
            env_var: Some("OPENROUTER_API_KEY"),
            docs_url: "https://openrouter.ai/docs",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![
                CatalogHeader { name: "HTTP-Referer", value: "https://open-gateway.local" },
                CatalogHeader { name: "X-Title", value: "Open Gateway" },
            ],
            models: vec![
                chat_model("anthropic/claude-sonnet-5.5", "Claude Sonnet 5.5 (OR)", 1_000_000, 2.0, 10.0, true, true, false),
                chat_model("openai/gpt-6.2-sol", "GPT-6.2 Sol (OR)", 1_050_000, 2.0, 10.0, true, true, false),
                chat_model("google/gemini-3.8-flash", "Gemini 3.8 Flash (OR)", 1_048_576, 0.75, 3.75, true, true, true),
                chat_model("deepseek/deepseek-r1:free", "DeepSeek R1 (Free)", 64_000, 0.0, 0.0, false, false, false),
                chat_model("meta-llama/llama-3.3-70b-instruct:free", "Llama 3.3 70B (Free)", 131_072, 0.0, 0.0, true, false, false),
                typed_model("typesafe/jev-1.13", "Jev 1.13 (OR)", 32_768, 0.1, 0.2, "jev"),
            ],
        },
        CatalogProvider {
            id: "groq",
            name: "Groq",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.groq.com/openai/v1",
            description: "Ultra-low-latency LPU LLM inference (Free Tier defaults: 30 RPM · 1,000 RPD · 12,000 TPM · 100,000 TPD)",
            requires_api_key: true,
            api_key_hint: "gsk_...",
            env_var: Some("GROQ_API_KEY"),
            docs_url: "https://console.groq.com/docs/rate-limits",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: Some(UpstreamKeyLimits {
                rpm: Some(30),
                rpd: Some(1_000),
                tpm: Some(12_000),
                tpd: Some(100_000),
                ash: None,
                asd: None,
                max_tokens: None,
                max_budget_usd: None,
            }),
            default_headers: vec![],
            models: vec![
                chat_model("llama-3.3-70b-versatile", "Llama 3.3 70B Versatile", 128_000, 0.59, 0.79, true, false, false),
                chat_model("llama-3.1-8b-instant", "Llama 3.1 8B Instant", 128_000, 0.05, 0.08, true, false, false),
                chat_model("meta-llama/llama-4-scout-17b-16e-instruct", "Llama 4 Scout Vision", 131_072, 0.11, 0.34, true, true, false),
            ],
        },
        CatalogProvider {
            id: "groq-stt",
            name: "Groq Speech-to-Text",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.groq.com/openai/v1",
            description: "Dedicated Groq Whisper Speech-to-Text (Free Tier: 20 RPM · 2,000 RPD · 7,200 audio sec/hr · 28,800 audio sec/day)",
            requires_api_key: true,
            api_key_hint: "gsk_...",
            env_var: Some("GROQ_API_KEY"),
            docs_url: "https://console.groq.com/docs/rate-limits",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: Some(UpstreamKeyLimits {
                rpm: Some(20),
                rpd: Some(2_000),
                tpm: None,
                tpd: None,
                ash: Some(7_200),
                asd: Some(28_800),
                max_tokens: None,
                max_budget_usd: None,
            }),
            default_headers: vec![],
            models: vec![
                typed_model("whisper-large-v3-turbo", "Whisper Large v3 Turbo", 4_096, 0.04, 0.0, "audio"),
                typed_model("whisper-large-v3", "Whisper Large v3", 4_096, 0.111, 0.0, "audio"),
            ],
        },
        CatalogProvider {
            id: "together",
            name: "Together AI",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.together.xyz/v1",
            description: "Serverless open-weights inference, embeddings & rerank",
            requires_api_key: true,
            api_key_hint: "...",
            env_var: Some("TOGETHER_API_KEY"),
            docs_url: "https://docs.together.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("meta-llama/Llama-3.3-70B-Instruct-Turbo", "Llama 3.3 70B Turbo", 131_072, 0.88, 0.88, true, false, false),
                chat_model("Qwen/Qwen2.5-Coder-32B-Instruct", "Qwen 2.5 Coder 32B", 32_768, 0.8, 0.8, true, false, false),
                chat_model("deepseek-ai/DeepSeek-V3", "DeepSeek V3", 131_072, 1.25, 1.25, true, false, false),
                embed_model("BAAI/bge-large-en-v1.5", "BGE Large EN v1.5", 512, 0.02),
            ],
        },
        CatalogProvider {
            id: "fireworks",
            name: "Fireworks AI",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.fireworks.ai/inference/v1",
            description: "High-throughput serverless & fine-tuned open models",
            requires_api_key: true,
            api_key_hint: "fw_...",
            env_var: Some("FIREWORKS_API_KEY"),
            docs_url: "https://docs.fireworks.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("accounts/fireworks/models/deepseek-v3", "DeepSeek V3", 131_072, 0.9, 0.9, true, false, false),
                chat_model("accounts/fireworks/models/llama-v3p3-70b-instruct", "Llama 3.3 70B", 131_072, 0.9, 0.9, true, false, false),
            ],
        },
        CatalogProvider {
            id: "cerebras",
            name: "Cerebras",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.cerebras.ai/v1",
            description: "Wafer-scale ultra-fast token generation",
            requires_api_key: true,
            api_key_hint: "csk-...",
            env_var: Some("CEREBRAS_API_KEY"),
            docs_url: "https://inference-docs.cerebras.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("llama-3.3-70b", "Llama 3.3 70B", 128_000, 0.85, 1.2, true, false, false),
                chat_model("qwen-3-32b", "Qwen 3 32B", 128_000, 0.4, 0.8, true, false, false),
            ],
        },
        CatalogProvider {
            id: "github_models",
            name: "GitHub Models",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://models.github.ai/inference",
            description: "GitHub Models via GitHub PAT (NOTE: retired July 30, 2026 — migrate to Azure OpenAI / Azure AI Foundry)",
            requires_api_key: true,
            api_key_hint: "ghp_... / github_pat_...",
            env_var: Some("GITHUB_TOKEN"),
            docs_url: "https://docs.github.com/en/github-models",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("openai/gpt-4.1", "GPT-4.1 (GitHub)", 1_047_576, 0.0, 0.0, true, true, false),
                chat_model("openai/gpt-4.1-mini", "GPT-4.1 Mini (GitHub)", 1_047_576, 0.0, 0.0, true, true, false),
                chat_model("meta/Llama-3.3-70B-Instruct", "Llama 3.3 70B (GitHub)", 128_000, 0.0, 0.0, true, false, false),
            ],
        },

        // ---- Managed Enterprise Cloud & Verified OpenAI-Compatible Presets (verified 2026-12-07) ----
        CatalogProvider {
            id: "azure-openai",
            name: "Azure OpenAI",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://{resource}.openai.azure.com/openai/deployments/{deployment}?api-version={api_version}",
            description: "Azure OpenAI deployment endpoint (uses api-key header + resource/deployment/api-version; next-gen /openai/v1 also supported)",
            requires_api_key: true,
            api_key_hint: "Azure API key",
            env_var: Some("AZURE_OPENAI_API_KEY"),
            docs_url: "https://learn.microsoft.com/en-us/azure/ai-services/openai/reference",
            auth_header: Some("api-key"),
            auth_prefix: Some(""),
            url_fields: vec![
                CatalogUrlField {
                    name: "resource",
                    label: "Azure Resource Name",
                    placeholder: "my-openai-resource",
                    default_value: None,
                    env_var: Some("AZURE_OPENAI_RESOURCE"),
                },
                CatalogUrlField {
                    name: "deployment",
                    label: "Deployment ID",
                    placeholder: "gpt-4o",
                    default_value: None,
                    env_var: Some("AZURE_OPENAI_DEPLOYMENT"),
                },
                CatalogUrlField {
                    name: "api_version",
                    label: "API Version",
                    placeholder: "2025-04-01-preview",
                    default_value: Some("2025-04-01-preview"),
                    env_var: Some("AZURE_OPENAI_API_VERSION"),
                },
            ],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gpt-4.1", "GPT-4.1 (Azure)", 1_047_576, 2.0, 8.0, true, true, false),
                chat_model("gpt-4.1-mini", "GPT-4.1 Mini (Azure)", 1_047_576, 0.4, 1.6, true, true, false),
                chat_model("gpt-4o", "GPT-4o (Azure)", 128_000, 2.5, 10.0, true, true, false),
                embed_model("text-embedding-3-small", "Text Embedding 3 Small (Azure)", 8_191, 0.02),
                live_model("gpt-realtime", "GPT Realtime (Azure)", 128_000, 4.0, 16.0, true, true, true),
                live_model("gpt-realtime-mini", "GPT Realtime Mini (Azure)", 128_000, 0.6, 2.4, true, true, true),
            ],
        },
        CatalogProvider {
            id: "vertex-ai",
            name: "Google Vertex AI (OpenAI)",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://aiplatform.googleapis.com/v1/projects/{project_id}/locations/{location}/endpoints/openapi",
            description: "Vertex AI OpenAI-compatible endpoint (requires short-lived GCP OAuth2/ADC Bearer token; e.g. gcloud auth application-default print-access-token)",
            requires_api_key: true,
            api_key_hint: "ya29.... (GCP OAuth2 / ADC token)",
            env_var: Some("VERTEX_AI_ACCESS_TOKEN"),
            docs_url: "https://cloud.google.com/vertex-ai/generative-ai/docs/multimodal/call-vertex-using-openai-library",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![
                CatalogUrlField {
                    name: "project_id",
                    label: "GCP Project ID",
                    placeholder: "my-gcp-project",
                    default_value: None,
                    env_var: Some("GOOGLE_CLOUD_PROJECT"),
                },
                CatalogUrlField {
                    name: "location",
                    label: "Location",
                    placeholder: "global",
                    default_value: Some("global"),
                    env_var: Some("GOOGLE_CLOUD_LOCATION"),
                },
            ],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("google/gemini-3.8-flash", "Gemini 3.8 Flash (Vertex)", 1_048_576, 0.75, 3.75, true, true, true),
                chat_model("google/gemini-2.5-pro", "Gemini 2.5 Pro (Vertex)", 1_048_576, 1.25, 10.0, true, true, true),
                chat_model("google/gemini-2.5-flash", "Gemini 2.5 Flash (Vertex)", 1_048_576, 0.15, 0.60, true, true, true),
            ],
        },
        CatalogProvider {
            id: "aws-bedrock",
            name: "AWS Bedrock (OpenAI)",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://bedrock-runtime.{region}.amazonaws.com/openai/v1",
            description: "Amazon Bedrock OpenAI-compatible runtime endpoint (uses Amazon Bedrock Bearer API key AWS_BEARER_TOKEN_BEDROCK)",
            requires_api_key: true,
            api_key_hint: "Bedrock Bearer API key",
            env_var: Some("AWS_BEARER_TOKEN_BEDROCK"),
            docs_url: "https://docs.aws.amazon.com/bedrock/latest/userguide/inference-chat-completions.html",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![
                CatalogUrlField {
                    name: "region",
                    label: "AWS Region",
                    placeholder: "us-east-1",
                    default_value: Some("us-east-1"),
                    env_var: Some("AWS_REGION"),
                },
            ],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("openai.gpt-oss-120b-1:0", "GPT OSS 120B (Bedrock)", 128_000, 0.22, 0.59, true, false, false),
                chat_model("openai.gpt-oss-20b-1:0", "GPT OSS 20B (Bedrock)", 128_000, 0.08, 0.25, true, false, false),
                chat_model("qwen.qwen3-coder-30b-a3b-v1:0", "Qwen 3 Coder 30B (Bedrock)", 262_144, 0.15, 0.60, true, false, false),
            ],
        },
        CatalogProvider {
            id: "perplexity",
            name: "Perplexity (Sonar)",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://api.perplexity.ai",
            description: "Perplexity Sonar web-grounded search & reasoning API (OpenAI /chat/completions)",
            requires_api_key: true,
            api_key_hint: "pplx-...",
            env_var: Some("PERPLEXITY_API_KEY"),
            docs_url: "https://docs.perplexity.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("sonar-pro", "Sonar Pro (200K)", 200_000, 3.0, 15.0, false, false, false),
                chat_model("sonar", "Sonar (128K)", 128_000, 1.0, 1.0, false, false, false),
                chat_model("sonar-reasoning-pro", "Sonar Reasoning Pro", 128_000, 2.0, 8.0, false, false, false),
            ],
        },
        CatalogProvider {
            id: "huggingface",
            name: "Hugging Face Inference Providers",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://router.huggingface.co/v1",
            description: "Hugging Face Inference Providers router with :fastest / :cheapest / provider suffixes",
            requires_api_key: true,
            api_key_hint: "hf_...",
            env_var: Some("HF_TOKEN"),
            docs_url: "https://huggingface.co/docs/inference-providers/index",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-ai/DeepSeek-R1", "DeepSeek R1 (HF Router)", 128_000, 0.55, 2.19, true, false, false),
                chat_model("Qwen/Qwen2.5-Coder-32B-Instruct", "Qwen 2.5 Coder 32B (HF)", 32_768, 0.20, 0.60, true, false, false),
                chat_model("meta-llama/Llama-3.3-70B-Instruct", "Llama 3.3 70B (HF)", 131_072, 0.59, 0.79, true, false, false),
            ],
        },
        CatalogProvider {
            id: "nvidia-nim",
            name: "NVIDIA NIM",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://integrate.api.nvidia.com/v1",
            description: "NVIDIA NIM hosted inference microservices (dev prototyping free tier via nvapi- key)",
            requires_api_key: true,
            api_key_hint: "nvapi-...",
            env_var: Some("NVIDIA_API_KEY"),
            docs_url: "https://docs.nvidia.com/nim/",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("nvidia/llama-3.1-nemotron-70b-instruct", "Nemotron 70B Instruct", 131_072, 0.0, 0.0, true, false, false),
                chat_model("meta/llama-3.3-70b-instruct", "Llama 3.3 70B (NIM)", 131_072, 0.0, 0.0, true, false, false),
                chat_model("deepseek-ai/deepseek-r1", "DeepSeek R1 (NIM)", 128_000, 0.0, 0.0, true, false, false),
            ],
        },
        CatalogProvider {
            id: "sambanova",
            name: "SambaNova Cloud",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.sambanova.ai/v1",
            description: "SambaNova RDU high-speed OpenAI-compatible inference",
            requires_api_key: true,
            api_key_hint: "SambaNova API key",
            env_var: Some("SAMBANOVA_API_KEY"),
            docs_url: "https://docs.sambanova.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("GLM-5.3", "GLM 5.3 (SambaNova)", 200_000, 2.80, 8.80, true, false, false),
                chat_model("gpt-oss-120b", "GPT OSS 120B (SambaNova)", 128_000, 0.22, 0.59, true, false, false),
                chat_model("MiniMax-M3.1-Flash", "MiniMax M3.1 Flash (SambaNova)", 1_000_000, 0.30, 1.20, true, false, false),
            ],
        },
        CatalogProvider {
            id: "cloudflare-workers-ai",
            name: "Cloudflare Workers AI",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1",
            description: "Cloudflare Workers AI OpenAI-compatible serverless inference (10,000 free Neurons/day)",
            requires_api_key: true,
            api_key_hint: "Cloudflare API token",
            env_var: Some("CLOUDFLARE_API_TOKEN"),
            docs_url: "https://developers.cloudflare.com/workers-ai/configuration/open-ai-compatibility/",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![
                CatalogUrlField {
                    name: "account_id",
                    label: "Cloudflare Account ID",
                    placeholder: "0123456789abcdef0123456789abcdef",
                    default_value: None,
                    env_var: Some("CLOUDFLARE_ACCOUNT_ID"),
                },
            ],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("@cf/meta/llama-3.3-70b-instruct-fp8-fast", "Llama 3.3 70B FP8 Fast (CF)", 128_000, 0.29, 2.25, true, false, false),
                chat_model("@cf/meta/llama-3.1-8b-instruct-fast", "Llama 3.1 8B Fast (CF)", 128_000, 0.04, 0.38, true, false, false),
                embed_model("@cf/baai/bge-large-en-v1.5", "BGE Large EN v1.5 (CF)", 512, 0.02),
            ],
        },
        CatalogProvider {
            id: "deepinfra",
            name: "DeepInfra",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.deepinfra.com/v1/openai",
            description: "DeepInfra serverless OpenAI-compatible inference, embeddings & rerankers",
            requires_api_key: true,
            api_key_hint: "DeepInfra API key",
            env_var: Some("DEEPINFRA_API_KEY"),
            docs_url: "https://deepinfra.com/docs/openai_api",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-ai/DeepSeek-V4-Flash-0731", "DeepSeek V4 Flash (DeepInfra)", 1_000_000, 0.20, 0.80, true, false, false),
                chat_model("meta-llama/Llama-3.3-70B-Instruct", "Llama 3.3 70B (DeepInfra)", 131_072, 0.23, 0.40, true, false, false),
                embed_model("BAAI/bge-large-en-v1.5", "BGE Large EN v1.5 (DeepInfra)", 512, 0.01),
            ],
        },
        CatalogProvider {
            id: "novita",
            name: "Novita AI",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.novita.ai/openai/v1",
            description: "Novita AI OpenAI-compatible LLM & multimodal serverless inference",
            requires_api_key: true,
            api_key_hint: "sk_...",
            env_var: Some("NOVITA_API_KEY"),
            docs_url: "https://novita.ai/docs/api-reference/model-apis-llm-create-chat-completion",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek/deepseek-v3", "DeepSeek V3 (Novita)", 128_000, 0.30, 0.90, true, false, false),
                chat_model("meta-llama/llama-3.1-8b-instruct", "Llama 3.1 8B (Novita)", 128_000, 0.02, 0.05, true, false, false),
            ],
        },
        CatalogProvider {
            id: "hyperbolic",
            name: "Hyperbolic",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.hyperbolic.xyz/v1",
            description: "Hyperbolic decentralized OpenAI-compatible serverless inference",
            requires_api_key: true,
            api_key_hint: "sk_live_... / eyJ...",
            env_var: Some("HYPERBOLIC_API_KEY"),
            docs_url: "https://docs.hyperbolic.xyz",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-ai/DeepSeek-V3", "DeepSeek V3 (Hyperbolic)", 131_072, 0.25, 0.25, true, false, false),
                chat_model("Qwen/Qwen2.5-72B-Instruct", "Qwen 2.5 72B (Hyperbolic)", 32_768, 0.40, 0.40, true, false, false),
                chat_model("meta-llama/Llama-3.3-70B-Instruct", "Llama 3.3 70B (Hyperbolic)", 131_072, 0.40, 0.40, true, false, false),
            ],
        },
        CatalogProvider {
            id: "nebius",
            name: "Nebius Token Factory",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.tokenfactory.nebius.com/v1",
            description: "Nebius Token Factory (formerly AI Studio) high-throughput open-model endpoints",
            requires_api_key: true,
            api_key_hint: "v1.CmMK...",
            env_var: Some("NEBIUS_API_KEY"),
            docs_url: "https://docs.nebius.com/token-factory",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("meta-llama/Meta-Llama-3.1-70B-Instruct", "Llama 3.1 70B (Nebius)", 128_000, 0.13, 0.40, true, false, false),
                chat_model("Qwen/Qwen2.5-Coder-32B-Instruct", "Qwen 2.5 Coder 32B (Nebius)", 32_768, 0.10, 0.30, true, false, false),
            ],
        },
        CatalogProvider {
            id: "minimax",
            name: "MiniMax",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.minimax.io/v1",
            description: "MiniMax global API (MiniMax-M4, M3.1-Flash, 1M context coding & reasoning)",
            requires_api_key: true,
            api_key_hint: "MiniMax API key",
            env_var: Some("MINIMAX_API_KEY"),
            docs_url: "https://platform.minimax.io/docs/api-reference/text-openai-api",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("MiniMax-M4", "MiniMax M4", 1_000_000, 0.80, 3.20, true, true, false),
                chat_model("MiniMax-M3.1-Flash", "MiniMax M3.1 Flash", 1_000_000, 0.15, 0.60, true, true, false),
            ],
        },
        CatalogProvider {
            id: "zai",
            name: "Z.ai (GLM International)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.z.ai/api/paas/v4",
            description: "Z.ai international GLM platform (GLM-5.3, GLM-5.3-Flash; /api/coding/paas/v4 also available)",
            requires_api_key: true,
            api_key_hint: "id.secret",
            env_var: Some("ZAI_API_KEY"),
            docs_url: "https://docs.z.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("glm-5.3", "GLM 5.3 (Z.ai)", 200_000, 1.40, 4.40, true, true, false),
                chat_model("glm-5.3-flash", "GLM 5.3 Flash (Z.ai)", 200_000, 0.10, 0.30, true, true, false),
            ],
        },
        CatalogProvider {
            id: "baseten",
            name: "Baseten Model APIs",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://inference.baseten.co/v1",
            description: "Baseten managed serverless Model APIs (OpenAI-compatible with KV cache discounts)",
            requires_api_key: true,
            api_key_hint: "Baseten API key",
            env_var: Some("BASETEN_API_KEY"),
            docs_url: "https://docs.baseten.co",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-ai/DeepSeek-V4-Pro-0813", "DeepSeek V4 Pro (Baseten)", 1_000_000, 1.10, 3.30, true, false, false),
                chat_model("deepseek-ai/DeepSeek-V4.1-Flash", "DeepSeek V4.1 Flash (Baseten)", 1_000_000, 0.25, 1.00, true, true, false),
                chat_model("zai-org/GLM-5.3", "GLM 5.3 (Baseten)", 200_000, 1.40, 4.40, true, true, false),
            ],
        },
        CatalogProvider {
            id: "featherless",
            name: "Featherless AI",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://api.featherless.ai/v1",
            description: "Featherless AI serverless Hugging Face model catalog (OpenAI-compatible)",
            requires_api_key: true,
            api_key_hint: "rc_...",
            env_var: Some("FEATHERLESS_API_KEY"),
            docs_url: "https://featherless.ai/docs",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("Qwen/Qwen3.8-27B", "Qwen 3.8 27B (Featherless)", 131_072, 0.25, 0.75, true, false, false),
                chat_model("meta-llama/Llama-3.3-70B-Instruct", "Llama 3.3 70B (Featherless)", 131_072, 0.40, 0.60, true, false, false),
            ],
        },
        CatalogProvider {
            id: "chutes",
            name: "Chutes AI",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://llm.chutes.ai/v1",
            description: "Chutes serverless & TEE-attested open-weights inference API",
            requires_api_key: true,
            api_key_hint: "cpk_...",
            env_var: Some("CHUTES_API_KEY"),
            docs_url: "https://chutes.ai/docs",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-ai/DeepSeek-V4-Flash-0731-TEE", "DeepSeek V4 Flash TEE (Chutes)", 1_000_000, 0.15, 0.60, true, false, false),
                chat_model("zai-org/GLM-5.2-TEE", "GLM 5.2 TEE (Chutes)", 200_000, 0.80, 2.40, true, false, false),
                chat_model("Qwen/Qwen4-Max", "Qwen 4 Max (Chutes)", 256_000, 1.20, 3.60, true, false, false),
            ],
        },
        CatalogProvider {
            id: "kilo",
            name: "Kilo AI Gateway",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://ai-gateway.kilo.ai/api/v1",
            description: "Kilo unified OpenAI-compatible AI gateway across frontier & open models",
            requires_api_key: true,
            api_key_hint: "kilo_...",
            env_var: Some("KILO_API_KEY"),
            docs_url: "https://kilo.ai/docs/ai-gateway",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("anthropic/claude-sonnet-4.5", "Claude Sonnet 4.5 (Kilo)", 200_000, 3.0, 15.0, true, true, false),
                chat_model("openai/gpt-4.1", "GPT-4.1 (Kilo)", 1_047_576, 2.0, 8.0, true, true, false),
            ],
        },
        CatalogProvider {
            id: "opencode-zen",
            name: "OpenCode Zen",
            category: "aggregator_fast",
            format: ProviderFormat::Openai,
            base_url: "https://opencode.ai/zen/v1",
            description: "OpenCode Zen managed OpenAI-compatible inference gateway",
            requires_api_key: true,
            api_key_hint: "opencode_...",
            env_var: Some("OPENCODE_API_KEY"),
            docs_url: "https://opencode.ai/docs/zen/",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gpt-4.1-mini", "GPT-4.1 Mini (Zen)", 1_047_576, 0.4, 1.6, true, true, false),
                chat_model("claude-sonnet-4-5", "Claude Sonnet 4.5 (Zen)", 200_000, 3.0, 15.0, true, true, false),
            ],
        },

        // ---- Local / Self-Hosted ----
        CatalogProvider {
            id: "ollama",
            name: "Ollama (Local)",
            category: "local",
            format: ProviderFormat::Openai,
            base_url: "http://127.0.0.1:11434/v1",
            description: "Local Ollama OpenAI-compatible server (Chat, Vision, Embeddings)",
            requires_api_key: false,
            api_key_hint: "(optional)",
            env_var: None,
            docs_url: "https://ollama.com/library",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("qwen2.5-coder:14b", "Qwen 2.5 Coder 14B", 32_768, 0.0, 0.0, true, false, false),
                chat_model("qwen2.5vl:7b", "Qwen 2.5 VL 7B (Vision)", 32_768, 0.0, 0.0, true, true, false),
                chat_model("llama3.2:latest", "Llama 3.2", 128_000, 0.0, 0.0, true, false, false),
                chat_model("deepseek-r1:14b", "DeepSeek R1 14B", 64_000, 0.0, 0.0, false, false, false),
                embed_model("nomic-embed-text", "Nomic Embed Text", 8_192, 0.0),
                embed_model("mxbai-embed-large", "mxbai-embed-large", 512, 0.0),
            ],
        },
        CatalogProvider {
            id: "lmstudio",
            name: "LM Studio (Local)",
            category: "local",
            format: ProviderFormat::Openai,
            base_url: "http://127.0.0.1:1234/v1",
            description: "LM Studio local inference server",
            requires_api_key: false,
            api_key_hint: "lm-studio (optional)",
            env_var: None,
            docs_url: "https://lmstudio.ai/docs/api",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("local-model", "Active LM Studio Model", 32_768, 0.0, 0.0, true, false, false),
            ],
        },
        CatalogProvider {
            id: "vllm",
            name: "vLLM (Self-Hosted)",
            category: "local",
            format: ProviderFormat::Openai,
            base_url: "http://127.0.0.1:8000/v1",
            description: "Self-hosted vLLM high-throughput OpenAI server",
            requires_api_key: false,
            api_key_hint: "EMPTY (optional)",
            env_var: None,
            docs_url: "https://docs.vllm.ai",
            auth_header: None,
            auth_prefix: None,
            url_fields: vec![],
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("Qwen/Qwen2.5-Coder-32B-Instruct", "Qwen 2.5 Coder 32B", 32_768, 0.0, 0.0, true, false, false),
            ],
        },
    ]
}

fn find_catalog_provider<'a>(
    catalog: &'a [CatalogProvider],
    provider_id: &str,
    base_url: &str,
) -> Option<&'a CatalogProvider> {
    catalog.iter().find(|p| p.id == provider_id).or_else(|| {
        let bare_base = base_url.trim().trim_end_matches('/');
        if !bare_base.is_empty() && !bare_base.contains('{') {
            catalog
                .iter()
                .find(|p| p.base_url.trim_end_matches('/') == bare_base)
        } else {
            None
        }
    })
}

/// Extract `{placeholder}` names declared in a templated `base_url`.
pub fn extract_url_placeholders(base_url: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = base_url;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            break;
        };
        let key = after_open[..close].trim();
        if !key.is_empty() && !out.contains(&key) {
            out.push(key);
        }
        rest = &after_open[close + 1..];
    }
    out
}

/// Names-only report of known catalog environment variables configured in the gateway process.
/// Never reads or exposes secret values.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DetectedCatalogEnv {
    pub present_env_vars: Vec<String>,
    pub providers: Vec<String>,
}

/// Inspect the current process environment and return known catalog env var names + matching provider IDs.
pub fn detect_configured_env_vars() -> DetectedCatalogEnv {
    detect_configured_env_vars_with(|name| std::env::var(name).ok())
}

/// Testable helper accepting a custom env lookup function; only non-empty values count as configured.
pub fn detect_configured_env_vars_with<F>(lookup: F) -> DetectedCatalogEnv
where
    F: Fn(&str) -> Option<String>,
{
    use std::collections::BTreeSet;
    let mut vars = BTreeSet::new();
    let mut providers = BTreeSet::new();
    for entry in builtin_provider_catalog() {
        let primary_present = entry
            .env_var
            .and_then(|v| lookup(v).map(|val| (!val.trim().is_empty()).then_some(v)))
            .flatten();
        if let Some(var_name) = primary_present {
            vars.insert(var_name.to_string());
            providers.insert(entry.id.to_string());
        }
        for field in entry.url_fields {
            if let Some(field_env) = field.env_var {
                if lookup(field_env).is_some_and(|val| !val.trim().is_empty()) {
                    vars.insert(field_env.to_string());
                }
            }
        }
    }
    DetectedCatalogEnv {
        present_env_vars: vars.into_iter().collect(),
        providers: providers.into_iter().collect(),
    }
}

/// Find catalog model IDs matching a provider ID or base URL
pub fn catalog_models_for_provider(provider_id: &str, base_url: &str) -> Vec<String> {
    let catalog = builtin_provider_catalog();
    find_catalog_provider(&catalog, provider_id, base_url)
        .map(|p| p.models.iter().map(|m| m.id.to_string()).collect())
        .unwrap_or_default()
}

/// Lookup catalog entry for an exact provider ID or base URL
pub(crate) fn find_catalog_provider_entry(
    provider_id: &str,
    base_url: &str,
) -> Option<CatalogProvider> {
    let catalog = builtin_provider_catalog();
    find_catalog_provider(&catalog, provider_id, base_url).cloned()
}

/// Lookup `(input_cost_per_million, output_cost_per_million)` for a model ID in the built-in catalog.
pub(crate) fn lookup_model_pricing(
    provider_id: &str,
    base_url: &str,
    model_id: &str,
) -> Option<(f64, f64)> {
    let bare = model_id
        .trim()
        .strip_prefix("models/")
        .unwrap_or(model_id.trim());
    if bare.is_empty() {
        return None;
    }
    let catalog = builtin_provider_catalog();
    if let Some(p) = find_catalog_provider(&catalog, provider_id, base_url) {
        if let Some(m) = p.models.iter().find(|m| m.id == bare) {
            return Some((m.input_cost_per_million, m.output_cost_per_million));
        }
    }
    catalog
        .iter()
        .flat_map(|p| p.models.iter())
        .find(|m| m.id == bare)
        .map(|m| (m.input_cost_per_million, m.output_cost_per_million))
}

/// Lookup the canonical decision model + pricing for a provider (by catalog ID, URL, or `Jev` format).
pub(crate) fn lookup_decision_model_for_provider(
    provider_id: &str,
    format: ProviderFormat,
    base_url: &str,
) -> Option<(String, f64, f64)> {
    let catalog = builtin_provider_catalog();
    let matches_type = |m: &CatalogModel| m.model_type == "decision" || m.model_type == "jev";
    if let Some(p) = find_catalog_provider(&catalog, provider_id, base_url) {
        if let Some(m) = p.models.iter().find(|m| matches_type(m)) {
            return Some((
                m.id.to_string(),
                m.input_cost_per_million,
                m.output_cost_per_million,
            ));
        }
    }
    if matches!(format, ProviderFormat::Jev | ProviderFormat::CloudflareClef) {
        if let Some(p) = catalog.iter().find(|p| p.format == format) {
            if let Some(m) = p.models.iter().find(|m| matches_type(m)) {
                return Some((
                    m.id.to_string(),
                    m.input_cost_per_million,
                    m.output_cost_per_million,
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn gemini_catalog_uses_the_current_embedding_model() {
        let models = catalog_models_for_provider("gemini", "");
        assert!(models.iter().any(|model| model == GEMINI_EMBEDDING_MODEL));
        assert!(!models
            .iter()
            .any(|model| model == RETIRED_GEMINI_EMBEDDING_MODEL));
    }

    #[test]
    fn groq_and_groq_stt_are_separated_with_free_tier_limits() {
        let catalog = builtin_provider_catalog();
        let groq = catalog.iter().find(|p| p.id == "groq").unwrap();
        let groq_stt = catalog.iter().find(|p| p.id == "groq-stt").unwrap();

        assert_eq!(
            groq.default_key_limits,
            Some(UpstreamKeyLimits {
                rpm: Some(30),
                rpd: Some(1_000),
                tpm: Some(12_000),
                tpd: Some(100_000),
                ..Default::default()
            })
        );
        assert!(!groq.models.iter().any(|m| m.model_type == "audio"));

        assert_eq!(
            groq_stt.default_key_limits,
            Some(UpstreamKeyLimits {
                rpm: Some(20),
                rpd: Some(2_000),
                ash: Some(7_200),
                asd: Some(28_800),
                ..Default::default()
            })
        );
        assert!(groq_stt.models.iter().all(|m| m.model_type == "audio"));
        assert_eq!(
            catalog_models_for_provider("groq-stt", "https://api.groq.com/openai/v1"),
            vec!["whisper-large-v3-turbo", "whisper-large-v3"]
        );
    }

    #[test]
    fn gcloud_stt_provider_is_in_catalog() {
        let catalog = builtin_provider_catalog();
        let gcloud = catalog.iter().find(|p| p.id == "gcloud-stt").unwrap();
        assert_eq!(gcloud.base_url, "https://speech.googleapis.com");
        assert!(gcloud.models.iter().all(|m| m.model_type == "audio"));
        assert!(gcloud.models.iter().any(|m| m.id == "chirp_3"));
        assert!(gcloud.models.iter().any(|m| m.id == "latest_long"));
    }

    #[test]
    fn test_catalog_integrity() {
        let providers = builtin_provider_catalog();
        assert_eq!(providers.len(), 48);

        let mut ids = HashSet::new();
        for p in &providers {
            assert!(ids.insert(p.id), "duplicate catalog provider id: {}", p.id);
            assert!(
                p.base_url.starts_with("http://") || p.base_url.starts_with("https://"),
                "invalid base_url for {}",
                p.id
            );
            assert!(
                !p.models.is_empty(),
                "catalog provider {} has no models",
                p.id
            );
            assert!(
                !p.docs_url.trim().is_empty(),
                "catalog provider {} has empty docs_url",
                p.id
            );
            assert!(matches!(
                p.category,
                "frontier" | "coding_budget" | "aggregator_fast" | "local"
            ));

            let placeholders = extract_url_placeholders(p.base_url);
            let mut declared_fields = HashSet::new();
            for field in &p.url_fields {
                assert!(
                    declared_fields.insert(field.name),
                    "duplicate url_field {} on provider {}",
                    field.name,
                    p.id
                );
                assert!(
                    placeholders.contains(&field.name),
                    "url_field {} not present in base_url of {}",
                    field.name,
                    p.id
                );
            }
            for ph in placeholders {
                assert!(
                    declared_fields.contains(ph),
                    "undeclared placeholder {{{}}} in base_url of {}",
                    ph,
                    p.id
                );
            }
        }
    }

    #[test]
    fn test_detect_configured_env_vars_returns_names_only() {
        let detected = detect_configured_env_vars_with(|name| match name {
            "OPENAI_API_KEY" => Some("sk-secret-do-not-leak".to_string()),
            "AZURE_OPENAI_API_KEY" => Some("az-secret-do-not-leak".to_string()),
            "AZURE_OPENAI_RESOURCE" => Some("my-res".to_string()),
            "ANTHROPIC_API_KEY" => Some("   ".to_string()),
            _ => None,
        });
        assert_eq!(
            detected.present_env_vars,
            vec![
                "AZURE_OPENAI_API_KEY".to_string(),
                "AZURE_OPENAI_RESOURCE".to_string(),
                "OPENAI_API_KEY".to_string(),
            ]
        );
        assert_eq!(
            detected.providers,
            vec!["azure-openai".to_string(), "openai".to_string()]
        );
        let serialized = serde_json::to_string(&detected).unwrap();
        assert!(!serialized.contains("sk-secret-do-not-leak"));
        assert!(!serialized.contains("az-secret-do-not-leak"));
        assert!(!serialized.contains("my-res"));
    }
}
