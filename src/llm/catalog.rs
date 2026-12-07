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
    pub default_key_limits: Option<UpstreamKeyLimits>,
    pub default_headers: Vec<CatalogHeader>,
    pub models: Vec<CatalogModel>,
}

/// Return the curated catalog of LLM, Embedding, STT, Rerank, and Jev providers
pub fn builtin_provider_catalog() -> Vec<CatalogProvider> {
    vec![
        // ---- Frontier Cloud ----
        CatalogProvider {
            id: "openai",
            name: "OpenAI",
            category: "frontier",
            format: ProviderFormat::Openai,
            base_url: "https://api.openai.com/v1",
            description: "Official OpenAI API (GPT-4.1, GPT-4o, Audio, Embeddings, Images)",
            requires_api_key: true,
            api_key_hint: "sk-proj-...",
            env_var: Some("OPENAI_API_KEY"),
            docs_url: "https://platform.openai.com/docs",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gpt-4.1", "GPT-4.1", 1_047_576, 2.0, 8.0, true, true, false),
                chat_model("gpt-4.1-mini", "GPT-4.1 Mini", 1_047_576, 0.4, 1.6, true, true, false),
                chat_model("gpt-4o", "GPT-4o", 128_000, 2.5, 10.0, true, true, false),
                chat_model("gpt-4o-audio-preview", "GPT-4o Audio", 128_000, 2.5, 10.0, true, false, true),
                chat_model("gpt-4o-mini", "GPT-4o Mini", 128_000, 0.15, 0.6, true, true, false),
                chat_model("o3-mini", "o3-mini", 200_000, 1.1, 4.4, true, false, false),
                embed_model("text-embedding-3-small", "Text Embedding 3 Small", 8_191, 0.02),
                embed_model("text-embedding-3-large", "Text Embedding 3 Large", 8_191, 0.13),
                typed_model("gpt-4o-mini-tts", "GPT-4o Mini TTS", 4_096, 0.6, 12.0, "audio"),
                typed_model("whisper-1", "Whisper STT", 4_096, 0.0, 0.0, "audio"),
                typed_model("gpt-image-1", "GPT Image 1", 4_096, 5.0, 0.0, "image"),
            ],
        },
        CatalogProvider {
            id: "anthropic",
            name: "Anthropic",
            category: "frontier",
            format: ProviderFormat::Anthropic,
            base_url: "https://api.anthropic.com",
            description: "Anthropic Claude Messages API (Claude 4, Claude 3.7/3.5 with Vision)",
            requires_api_key: true,
            api_key_hint: "sk-ant-api03-...",
            env_var: Some("ANTHROPIC_API_KEY"),
            docs_url: "https://docs.anthropic.com",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("claude-sonnet-4-20250514", "Claude Sonnet 4", 200_000, 3.0, 15.0, true, true, false),
                chat_model("claude-opus-4-20250514", "Claude Opus 4", 200_000, 15.0, 75.0, true, true, false),
                chat_model("claude-3-7-sonnet-latest", "Claude 3.7 Sonnet", 200_000, 3.0, 15.0, true, true, false),
                chat_model("claude-3-5-sonnet-latest", "Claude 3.5 Sonnet", 200_000, 3.0, 15.0, true, true, false),
                chat_model("claude-3-5-haiku-latest", "Claude 3.5 Haiku", 200_000, 0.8, 4.0, true, true, false),
            ],
        },
        CatalogProvider {
            id: "gemini",
            name: "Google Gemini",
            category: "frontier",
            format: ProviderFormat::Gemini,
            base_url: "https://generativelanguage.googleapis.com",
            description: "Google AI Studio Gemini API (Native Text, Vision, Audio, TTS & Embeddings)",
            requires_api_key: true,
            api_key_hint: "AIza...",
            env_var: Some("GEMINI_API_KEY"),
            docs_url: "https://ai.google.dev/gemini-api/docs",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gemini-2.5-pro", "Gemini 2.5 Pro", 1_048_576, 1.25, 10.0, true, true, true),
                chat_model("gemini-2.5-flash", "Gemini 2.5 Flash", 1_048_576, 0.15, 0.6, true, true, true),
                chat_model("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite", 1_048_576, 0.10, 0.40, true, true, true),
                chat_model("gemini-2.0-flash", "Gemini 2.0 Flash", 1_048_576, 0.1, 0.4, true, true, true),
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
            description: "xAI Grok models via OpenAI-compatible API",
            requires_api_key: true,
            api_key_hint: "xai-...",
            env_var: Some("XAI_API_KEY"),
            docs_url: "https://docs.x.ai",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("grok-3", "Grok 3", 131_072, 3.0, 15.0, true, false, false),
                chat_model("grok-3-mini", "Grok 3 Mini", 131_072, 0.3, 0.5, true, false, false),
                chat_model("grok-2-vision-latest", "Grok 2 Vision", 32_768, 2.0, 10.0, true, true, false),
            ],
        },

        // ---- Coding, Embeddings & Budget ----
        CatalogProvider {
            id: "deepseek",
            name: "DeepSeek",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.deepseek.com/v1",
            description: "DeepSeek-V3 & R1 Reasoner (text-only — pair with Vision/Audio fallback bridge!)",
            requires_api_key: true,
            api_key_hint: "sk-...",
            env_var: Some("DEEPSEEK_API_KEY"),
            docs_url: "https://api-docs.deepseek.com",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("deepseek-chat", "DeepSeek Chat (V3)", 64_000, 0.27, 1.1, true, false, false),
                chat_model("deepseek-reasoner", "DeepSeek Reasoner (R1)", 64_000, 0.55, 2.19, false, false, false),
            ],
        },
        CatalogProvider {
            id: "qwen",
            name: "Alibaba Qwen (DashScope)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            description: "Qwen Max/Plus/Turbo, Qwen-VL & Qwen2.5-Coder via DashScope International",
            requires_api_key: true,
            api_key_hint: "sk-...",
            env_var: Some("DASHSCOPE_API_KEY"),
            docs_url: "https://www.alibabacloud.com/help/en/model-studio",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("qwen-max", "Qwen Max", 32_768, 1.6, 6.4, true, false, false),
                chat_model("qwen-plus", "Qwen Plus", 131_072, 0.4, 1.2, true, false, false),
                chat_model("qwen-turbo", "Qwen Turbo", 1_000_000, 0.05, 0.2, true, false, false),
                chat_model("qwen-vl-max", "Qwen VL Max (Vision)", 32_768, 0.8, 2.0, true, true, false),
                chat_model("qwen2.5-coder-32b-instruct", "Qwen 2.5 Coder 32B", 131_072, 0.2, 0.6, true, false, false),
            ],
        },
        CatalogProvider {
            id: "zhipu",
            name: "Zhipu AI (GLM)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://open.bigmodel.cn/api/paas/v4",
            description: "Zhipu GLM-4.5 / GLM-4-Plus / GLM-4-Flash (9Router Tier 2 favorite)",
            requires_api_key: true,
            api_key_hint: "id.secret",
            env_var: Some("ZHIPU_API_KEY"),
            docs_url: "https://open.bigmodel.cn/dev/api",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("glm-4.5", "GLM-4.5", 128_000, 0.6, 2.2, true, false, false),
                chat_model("glm-4-plus", "GLM-4 Plus", 128_000, 0.7, 0.7, true, false, false),
                chat_model("glm-4-flash", "GLM-4 Flash (Free)", 128_000, 0.0, 0.0, true, false, false),
            ],
        },
        CatalogProvider {
            id: "moonshot",
            name: "Moonshot AI (Kimi)",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.moonshot.ai/v1",
            description: "Kimi K2 & long-context Moonshot models",
            requires_api_key: true,
            api_key_hint: "sk-...",
            env_var: Some("MOONSHOT_API_KEY"),
            docs_url: "https://platform.moonshot.ai/docs",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("kimi-k2-0711-preview", "Kimi K2", 128_000, 0.6, 2.5, true, false, false),
                chat_model("moonshot-v1-128k", "Moonshot v1 128K", 128_000, 0.84, 0.84, true, false, false),
            ],
        },
        CatalogProvider {
            id: "mistral",
            name: "Mistral AI",
            category: "coding_budget",
            format: ProviderFormat::Openai,
            base_url: "https://api.mistral.ai/v1",
            description: "Codestral, Mistral Large, Pixtral & Mistral Embed",
            requires_api_key: true,
            api_key_hint: "...",
            env_var: Some("MISTRAL_API_KEY"),
            docs_url: "https://docs.mistral.ai",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("codestral-latest", "Codestral", 256_000, 0.3, 0.9, true, false, false),
                chat_model("mistral-large-latest", "Mistral Large", 128_000, 2.0, 6.0, true, false, false),
                chat_model("pixtral-large-latest", "Pixtral Large (Vision)", 128_000, 2.0, 6.0, true, true, false),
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
            default_key_limits: None,
            default_headers: vec![
                CatalogHeader { name: "HTTP-Referer", value: "https://open-gateway.local" },
                CatalogHeader { name: "X-Title", value: "Open Gateway" },
            ],
            models: vec![
                chat_model("anthropic/claude-sonnet-4", "Claude Sonnet 4 (OR)", 200_000, 3.0, 15.0, true, true, false),
                chat_model("openai/gpt-4o", "GPT-4o (OR)", 128_000, 2.5, 10.0, true, true, false),
                chat_model("google/gemini-2.5-flash", "Gemini 2.5 Flash (OR)", 1_048_576, 0.15, 0.6, true, true, true),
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
            base_url: "https://models.inference.ai.azure.com",
            description: "GitHub Models free/dev inference via GitHub PAT",
            requires_api_key: true,
            api_key_hint: "ghp_... / github_pat_...",
            env_var: Some("GITHUB_TOKEN"),
            docs_url: "https://docs.github.com/en/github-models",
            default_key_limits: None,
            default_headers: vec![],
            models: vec![
                chat_model("gpt-4o", "GPT-4o (GitHub)", 128_000, 0.0, 0.0, true, true, false),
                chat_model("gpt-4o-mini", "GPT-4o Mini (GitHub)", 128_000, 0.0, 0.0, true, true, false),
                chat_model("Llama-3.3-70B-Instruct", "Llama 3.3 70B (GitHub)", 128_000, 0.0, 0.0, true, false, false),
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
    let normalized_url = base_url.trim().trim_end_matches('/');
    catalog.iter().find(|p| p.id == provider_id).or_else(|| {
        (!normalized_url.is_empty()).then(|| {
            catalog
                .iter()
                .find(|p| p.base_url.trim_end_matches('/') == normalized_url)
        })?
    })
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
        assert_eq!(providers.len(), 29);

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
            assert!(matches!(
                p.category,
                "frontier" | "coding_budget" | "aggregator_fast" | "local"
            ));
        }
    }
}
