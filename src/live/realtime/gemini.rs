use super::{event, pcm, Adapter, Events, Meter};
use crate::config::GatewayTargetConfig;
use crate::live::session::{tap_server_text, SessionTapStats};
use crate::live::upstream::rewrite_setup_message;
use serde_json::{json, Value};
use std::collections::HashMap;

const MANUAL_AUDIO_LIMIT: usize = 16_000 * 2 * 30;
const TEXT_LIMIT: usize = 256 * 1024;

pub(super) struct Gemini {
    session: Value,
    manual: bool,
    realtime_text: bool,
    input: pcm::Resampler,
    output: pcm::Resampler,
    output_rate: u32,
    audio: Vec<u8>,
    committed: Vec<u8>,
    streaming_audio: bool,
    turns: Vec<Value>,
    text_bytes: usize,
    input_id: Option<String>,
    speech_id: Option<String>,
    input_transcript: String,
    response: Option<Response>,
    draining: bool,
    calls: HashMap<String, String>,
    tool_result: bool,
    usage: SessionTapStats,
    pub(super) resume_handle: Option<String>,
}

impl Gemini {
    pub(super) fn new(requested: &str, model: &str, target: Option<&GatewayTargetConfig>) -> Self {
        let mut session = json!({
            "id":id("sess"), "object":"realtime.session", "type":"realtime", "model":requested,
            "output_modalities":["audio"], "tools":[],
            "audio":{
                "input":{"format":{"type":"audio/pcm","rate":24000},"transcription":null,"turn_detection":{"type":"server_vad"}},
                "output":{"format":{"type":"audio/pcm","rate":24000}}
            }
        });
        if let Some(voice) = target.and_then(|cfg| cfg.default_voice.as_deref()) {
            session["audio"]["output"]["voice"] = json!(voice);
        }
        Self {
            session,
            manual: false,
            realtime_text: model
                .trim_start_matches("models/")
                .starts_with("gemini-3.1-flash-live"),
            input: pcm::Resampler::new(24_000, 16_000),
            output: pcm::Resampler::new(24_000, 24_000),
            output_rate: 24_000,
            audio: Vec::new(),
            committed: Vec::new(),
            streaming_audio: false,
            turns: Vec::new(),
            text_bytes: 0,
            input_id: None,
            speech_id: None,
            input_transcript: String::new(),
            response: None,
            draining: false,
            calls: HashMap::new(),
            tool_result: false,
            usage: SessionTapStats::default(),
            resume_handle: None,
        }
    }

    pub(super) fn session_event(&self, kind: &str) -> Value {
        event(kind, json!({"session": self.session}))
    }

    pub(super) fn configure(&mut self, settings: &Value) -> Result<(), &'static str> {
        if !settings.is_object() {
            return Err("session.update requires a session object");
        }
        if settings.get("type").is_some_and(|kind| kind != "realtime") {
            return Err("Gemini supports realtime sessions");
        }
        if settings
            .get("model")
            .is_some_and(|model| model != &self.session["model"])
        {
            return Err("Select the model in the WebSocket URL");
        }
        let mut session = self.session.clone();
        merge(&mut session, settings);
        let audio = &session["audio"];
        for direction in ["input", "output"] {
            if audio[direction]["format"] != json!({"type":"audio/pcm","rate":24000}) {
                return Err("Gemini requires mono PCM16 at 24000 Hz on the Realtime connection");
            }
        }
        if session["output_modalities"] != json!(["audio"])
            && session["output_modalities"] != json!(["text"])
        {
            return Err("Choose one output modality: audio or text");
        }
        if session
            .get("instructions")
            .is_some_and(|value| !value.is_string())
            || audio["output"]
                .get("voice")
                .is_some_and(|value| !value.is_string())
            || (!audio["input"]["transcription"].is_null()
                && !audio["input"]["transcription"].is_object())
        {
            return Err("Invalid instructions, voice, or transcription settings");
        }
        let vad = &audio["input"]["turn_detection"];
        if !vad.is_null() && (vad["type"] != "server_vad" || vad["create_response"] == false) {
            return Err(
                "Gemini supports server_vad with automatic responses, or null for manual turns",
            );
        }
        let tools = session["tools"]
            .as_array()
            .ok_or("Expected an array of function tools")?;
        if tools.iter().any(|tool| {
            tool["type"] != "function" || tool["name"].as_str().is_none_or(str::is_empty)
        }) {
            return Err("Gemini Realtime supports function tools with a name");
        }
        self.manual = vad.is_null();
        self.session = session;
        Ok(())
    }

    pub(super) fn setup(
        &self,
        model: &str,
        target: Option<&GatewayTargetConfig>,
        resume: bool,
    ) -> Value {
        let session = &self.session;
        let audio = &session["audio"];
        let modality = if session["output_modalities"][0] == "text" {
            "TEXT"
        } else {
            "AUDIO"
        };
        let mut setup = json!({"generationConfig":{"responseModalities":[modality]}});
        if let Some(text) = session["instructions"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            setup["systemInstruction"] = json!({"parts":[{"text":text}]});
        }
        if modality == "AUDIO" {
            setup["outputAudioTranscription"] = json!({});
            if let Some(voice) = audio["output"]["voice"]
                .as_str()
                .filter(|voice| !voice.is_empty())
            {
                setup["generationConfig"]["speechConfig"] =
                    json!({"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":voice}}});
            }
        }
        let transcription = &audio["input"]["transcription"];
        if !transcription.is_null() {
            setup["inputAudioTranscription"] = match transcription["language"].as_str() {
                Some(language) => json!({"languageCodes":[language]}),
                None => json!({}),
            };
        }
        let vad = &audio["input"]["turn_detection"];
        let mut activity = json!({"disabled":self.manual});
        if let Some(ms) = vad["prefix_padding_ms"].as_u64() {
            activity["prefixPaddingMs"] = json!(ms);
        }
        if let Some(ms) = vad["silence_duration_ms"].as_u64() {
            activity["silenceDurationMs"] = json!(ms);
        }
        if let Some(threshold) = vad["threshold"].as_f64() {
            activity["startOfSpeechSensitivity"] = json!(if threshold >= 0.5 {
                "START_SENSITIVITY_LOW"
            } else {
                "START_SENSITIVITY_HIGH"
            });
        }
        setup["realtimeInputConfig"] = json!({"automaticActivityDetection":activity});
        if vad["interrupt_response"] == false {
            setup["realtimeInputConfig"]["activityHandling"] = json!("NO_INTERRUPTION");
        }
        let declarations: Vec<_> = session["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|tool| {
                let mut declaration = json!({"name":tool["name"]});
                if let Some(description) = tool.get("description") {
                    declaration["description"] = description.clone();
                }
                if let Some(parameters) = tool.get("parameters") {
                    declaration["parametersJsonSchema"] = parameters.clone();
                }
                declaration
            })
            .collect();
        if !declarations.is_empty() {
            setup["tools"] = json!([{"functionDeclarations":declarations}]);
        }
        let mut setup = rewrite_setup_message(&json!({"setup":setup}), model, target, resume)
            .expect("setup is an object");
        if let Some(handle) = self.resume_handle.as_ref().filter(|_| resume) {
            setup["setup"]["sessionResumption"] = json!({"handle":handle});
        }
        setup
    }

    fn start_response(&mut self, out: &mut Events) -> &mut Response {
        self.response.get_or_insert_with(|| {
            let response = Response {
                id: id("resp"),
                items: Vec::new(),
                message: None,
            };
            out.client.push(event(
                "response.created",
                json!({"response":response.value("in_progress", None, None)}),
            ));
            response
        })
    }

    fn complete_response(&mut self, out: &mut Events, reason: Option<&str>) {
        let Some(mut response) = self.response.take() else {
            return;
        };
        response.finish_message(out);
        let status = if reason.is_some() {
            "cancelled"
        } else {
            "completed"
        };
        out.client.push(event(
            "response.done",
            json!({
                "response":response.value(status, reason, Some(&self.usage))
            }),
        ));
    }

    fn audio_item(&mut self, out: &mut Events) -> String {
        self.input_id.get_or_insert_with(|| {
            let item = self.speech_id.take().unwrap_or_else(|| id("item"));
            out.client.push(event("input_audio_buffer.committed", json!({"item_id":item,"previous_item_id":null})));
            let message = json!({"id":item,"object":"realtime.item","type":"message","role":"user",
                "status":"completed","content":[{"type":"input_audio","transcript":null}]});
            for name in ["conversation.item.added", "conversation.item.done"] {
                out.client.push(event(name, json!({"item":message,"previous_item_id":null})));
            }
            item
        }).clone()
    }

    fn finish_transcript(&mut self, out: &mut Events) {
        if let Some(item) = self.input_id.take() {
            if !self.input_transcript.is_empty() {
                out.client.push(event("conversation.item.input_audio_transcription.completed", json!({
                    "item_id":item,"content_index":0,"transcript":std::mem::take(&mut self.input_transcript)
                })));
            }
        }
    }

    fn append_audio(&mut self, value: &Value, meter: &mut Meter) -> Result<Events, &'static str> {
        let bytes = pcm::decode(value)?;
        let samples = self.input.push(&bytes)?;
        if self.manual
            && self.audio.len() + self.committed.len() + samples.len() > MANUAL_AUDIO_LIMIT
        {
            return Err("Manual audio buffer is limited to 30 seconds");
        }
        meter.audio_in += bytes.len() as f64 / 48_000.0;
        if self.manual {
            self.audio.extend(samples);
        } else if !samples.is_empty() {
            self.streaming_audio = true;
            return Ok(Events::upstream(audio_frame(&samples)));
        }
        Ok(Events::default())
    }

    fn conversation_item(&mut self, item: &Value) -> Result<Events, &'static str> {
        let mut out = Events::default();
        let new_item = match item["type"].as_str() {
            Some("function_call_output") => {
                let call = item["call_id"].as_str().ok_or("Missing call_id")?;
                let output = item["output"]
                    .as_str()
                    .ok_or("Function output must be a string")?;
                let name = self.calls.remove(call).ok_or("Unknown function call_id")?;
                let result = match serde_json::from_str::<Value>(output) {
                    Ok(value) if value.is_object() => value,
                    _ => json!({"output":output}),
                };
                out.upstream.push(json!({"toolResponse":{"functionResponses":[{"id":call,"name":name,"response":result}]}}));
                self.tool_result = true;
                item.clone()
            }
            Some("message") => {
                let role = match item["role"].as_str() {
                    Some("user") => "user",
                    Some("assistant") => "model",
                    _ => return Err("Gemini conversation items support user and assistant text"),
                };
                let parts: Vec<_> = item["content"].as_array().ok_or("Expected message content")?.iter().map(|part| {
                    if part["type"] != "input_text" && part["type"] != "output_text" {
                        return Err("Use input_audio_buffer.append for audio. Gemini conversation items support text");
                    }
                    part["text"].as_str().map(|text| json!({"text":text})).ok_or("Expected text content")
                }).collect::<Result<_, _>>()?;
                let bytes: usize = parts
                    .iter()
                    .map(|part| part["text"].as_str().unwrap_or("").len())
                    .sum();
                if bytes == 0 || self.text_bytes + bytes > TEXT_LIMIT || self.turns.len() >= 128 {
                    return Err("The pending text turn is empty or exceeds the turn buffer limit");
                }
                if self.realtime_text && role != "user" {
                    return Err("This Gemini model accepts live user text. Assistant history requires the native endpoint");
                }
                self.text_bytes += bytes;
                self.turns.push(json!({"role":role,"parts":parts}));
                item.clone()
            }
            _ => return Err("Unsupported conversation item"),
        };
        let mut item = new_item;
        if item.get("id").is_none() {
            item["id"] = json!(id("item"));
        }
        item["object"] = json!("realtime.item");
        item["status"] = json!("completed");
        for name in ["conversation.item.added", "conversation.item.done"] {
            out.client
                .push(event(name, json!({"previous_item_id":null,"item":item})));
        }
        Ok(out)
    }

    fn create_response(&mut self, response: &Value) -> Result<Events, &'static str> {
        if response
            .as_object()
            .is_some_and(|fields| !fields.is_empty())
        {
            return Err("Set response options in the initial session.update for Gemini");
        }
        if self.response.is_some() || self.draining {
            return Err("A response is already active");
        }
        let mut out = Events::default();
        if self.tool_result {
            self.tool_result = false;
            // Gemini resumes automatically when all requested tool results arrive.
            if self.calls.is_empty() {
                self.start_response(&mut out);
            }
            return Ok(out);
        }
        if self.turns.is_empty()
            && self.committed.is_empty()
            && !self.streaming_audio
            && (self.manual || self.input_id.is_none())
        {
            return Err("Send text or commit audio before creating a response");
        }
        self.start_response(&mut out);
        if !self.committed.is_empty() {
            out.upstream
                .push(json!({"realtimeInput":{"activityStart":{}}}));
            for chunk in self.committed.chunks(16_000) {
                out.upstream.push(audio_frame(chunk));
            }
            self.committed.clear();
            out.upstream
                .push(json!({"realtimeInput":{"activityEnd":{}}}));
        }
        if !self.turns.is_empty() {
            let turns = std::mem::take(&mut self.turns);
            self.text_bytes = 0;
            if self.realtime_text {
                let texts: Vec<_> = turns
                    .iter()
                    .flat_map(|turn| turn["parts"].as_array().into_iter().flatten())
                    .filter_map(|part| part["text"].as_str())
                    .collect();
                out.upstream
                    .push(json!({"realtimeInput":{"text":texts.join("\n")}}));
            } else {
                out.upstream
                    .push(json!({"clientContent":{"turns":turns,"turnComplete":true}}));
            }
        } else if self.streaming_audio {
            self.streaming_audio = false;
            out.upstream
                .push(json!({"realtimeInput":{"audioStreamEnd":true}}));
        }
        Ok(out)
    }
}

impl Adapter for Gemini {
    fn client(&mut self, value: Value, meter: &mut Meter) -> Result<Events, &'static str> {
        let mut out = Events::default();
        match value["type"].as_str() {
            Some("session.update") => {
                let mut updated = self.session.clone();
                if !value["session"].is_object() {
                    return Err("session.update requires a session object");
                }
                merge(&mut updated, &value["session"]);
                if updated != self.session {
                    return Err("Gemini session settings are fixed after setup. Open a new connection to change them");
                }
                out.client.push(self.session_event("session.updated"));
            }
            Some("input_audio_buffer.append") => return self.append_audio(&value["audio"], meter),
            Some("input_audio_buffer.clear") => {
                if self.streaming_audio {
                    return Err("Gemini has received this audio. Use manual turn detection to clear buffered audio");
                }
                self.audio.clear();
                self.input = pcm::Resampler::new(24_000, 16_000);
                out.client
                    .push(event("input_audio_buffer.cleared", json!({})));
            }
            Some("input_audio_buffer.commit") => {
                if self.manual {
                    if self.audio.is_empty() {
                        return Err("Cannot commit an empty audio buffer");
                    }
                    if !self.committed.is_empty() {
                        return Err("Generate a response for the previously committed audio first");
                    }
                    self.committed = std::mem::take(&mut self.audio);
                    self.input_id = None;
                    self.audio_item(&mut out);
                } else if self.streaming_audio {
                    self.audio_item(&mut out);
                    self.streaming_audio = false;
                    out.upstream
                        .push(json!({"realtimeInput":{"audioStreamEnd":true}}));
                } else {
                    return Err("Cannot commit an empty audio buffer");
                }
            }
            Some("conversation.item.create") => return self.conversation_item(&value["item"]),
            Some("response.create") => return self.create_response(&value["response"]),
            Some("response.cancel") => {
                let Some(active) = &self.response else {
                    return Err("No active response to cancel");
                };
                if value.get("response_id").is_some_and(|id| id != &active.id) {
                    return Err("Unknown response_id");
                }
                self.complete_response(&mut out, Some("client_cancelled"));
                self.draining = true;
            }
            _ => return Err("Unsupported Realtime client event"),
        }
        Ok(out)
    }

    fn sent_upstream(&mut self) {
        self.resume_handle = None;
    }

    fn resume_setup(&self, original: &Value) -> Option<Value> {
        if original["setup"]["sessionResumption"].is_object() {
            let handle = self.resume_handle.as_ref()?;
            let mut setup = original.clone();
            setup["setup"]["sessionResumption"] = json!({"handle":handle});
            Some(setup)
        } else {
            None
        }
    }

    fn finalize(&mut self, meter: &mut Meter) {
        let stats = &mut meter.tokens;
        stats.input_tokens = stats.input_tokens.saturating_add(self.usage.input_tokens);
        stats.output_tokens = stats.output_tokens.saturating_add(self.usage.output_tokens);
        stats.total_tokens = stats.total_tokens.saturating_add(self.usage.total_tokens);
        stats.audio_input_tokens = stats
            .audio_input_tokens
            .saturating_add(self.usage.audio_input_tokens);
        stats.audio_output_tokens = stats
            .audio_output_tokens
            .saturating_add(self.usage.audio_output_tokens);
        stats.video_input_tokens = stats
            .video_input_tokens
            .saturating_add(self.usage.video_input_tokens);
        stats.text_input_tokens = stats
            .text_input_tokens
            .saturating_add(self.usage.text_input_tokens);
        stats.text_output_tokens = stats
            .text_output_tokens
            .saturating_add(self.usage.text_output_tokens);
        self.usage = SessionTapStats::default();
    }

    fn server(&mut self, value: Value, meter: &mut Meter) -> Events {
        let mut out = Events::default();
        if value.get("usageMetadata").is_some() {
            self.usage = SessionTapStats::default();
            tap_server_text(&value.to_string(), &mut self.usage);
        }
        if let Some(update) = value.get("sessionResumptionUpdate") {
            self.resume_handle = if update["resumable"] == true
                && self.response.is_none()
                && self.calls.is_empty()
                && !self.streaming_audio
                && !self.draining
            {
                update["newHandle"]
                    .as_str()
                    .filter(|handle| !handle.is_empty())
                    .map(str::to_owned)
            } else {
                None
            };
        }
        if value.get("goAway").is_some() {
            out.reconnect = true;
        }
        if value.get("error").is_some() {
            out.client.push(super::error(
                None,
                "server_error",
                "Gemini reported a session error",
            ));
        }
        if let Some(ids) = value["toolCallCancellation"]["ids"].as_array() {
            for call in ids.iter().filter_map(Value::as_str) {
                self.calls.remove(call);
            }
        }

        let content = &value["serverContent"];
        if content["interrupted"] == true {
            let item = id("item");
            self.speech_id = Some(item.clone());
            out.client.push(event(
                "input_audio_buffer.speech_started",
                json!({
                    "item_id":item,"audio_start_ms":(meter.audio_in * 1000.0) as u64
                }),
            ));
            self.complete_response(&mut out, Some("turn_detected"));
            self.draining = true;
        }
        if let Some(text) = content["inputTranscription"]["text"].as_str() {
            if let Some(item) = &self.speech_id {
                out.client.push(event(
                    "input_audio_buffer.speech_stopped",
                    json!({
                        "item_id":item,"audio_end_ms":(meter.audio_in * 1000.0) as u64
                    }),
                ));
            }
            let item = self.audio_item(&mut out);
            append_text(&mut self.input_transcript, text);
            out.client.push(event(
                "conversation.item.input_audio_transcription.delta",
                json!({
                    "item_id":item,"content_index":0,"delta":text
                }),
            ));
        }
        if content["inputTranscription"]["finished"] == true {
            self.finish_transcript(&mut out);
        }

        if !self.draining {
            if let Some(parts) = content["modelTurn"]["parts"].as_array() {
                for part in parts {
                    let inline = &part["inlineData"];
                    if let Some(mime) = inline["mimeType"]
                        .as_str()
                        .filter(|mime| mime.starts_with("audio/pcm"))
                    {
                        let rate = mime
                            .split(';')
                            .find_map(|field| {
                                field.trim().strip_prefix("rate=")?.parse::<u32>().ok()
                            })
                            .unwrap_or(24_000);
                        if !(8_000..=48_000).contains(&rate) {
                            continue;
                        }
                        if self.output_rate != rate {
                            self.output = pcm::Resampler::new(rate, 24_000);
                            self.output_rate = rate;
                        }
                        if let Ok(audio) =
                            pcm::decode(&inline["data"]).and_then(|bytes| self.output.push(&bytes))
                        {
                            meter.audio_out += audio.len() as f64 / 48_000.0;
                            self.start_response(&mut out).delta(
                                &mut out,
                                "audio",
                                &pcm::encode(&audio),
                            );
                        }
                    }
                    if let Some(text) = part["text"].as_str().filter(|_| part["thought"] != true) {
                        self.start_response(&mut out).delta(&mut out, "text", text);
                    }
                }
            }
            if let Some(text) = content["outputTranscription"]["text"].as_str() {
                self.start_response(&mut out)
                    .delta(&mut out, "transcript", text);
            }
            if let Some(calls) = value["toolCall"]["functionCalls"].as_array() {
                for call in calls {
                    let (Some(call_id), Some(name)) = (call["id"].as_str(), call["name"].as_str())
                    else {
                        continue;
                    };
                    self.calls.insert(call_id.to_owned(), name.to_owned());
                    self.start_response(&mut out)
                        .function(&mut out, call_id, name, &call["args"]);
                }
                if !calls.is_empty() {
                    self.complete_response(&mut out, None);
                }
            }
        }
        if content["turnComplete"] == true {
            self.finish_transcript(&mut out);
            self.complete_response(&mut out, None);
            self.draining = false;
            self.streaming_audio = false;
            self.tool_result = false;
            self.output = pcm::Resampler::new(self.output_rate, 24_000);
            self.finalize(meter);
        }
        out
    }
}

fn id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn audio_frame(samples: &[u8]) -> Value {
    json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":pcm::encode(samples)}}})
}

fn merge(target: &mut Value, patch: &Value) {
    if let Some((target, patch)) = target.as_object_mut().zip(patch.as_object()) {
        for (key, value) in patch {
            merge(target.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *target = patch.clone();
    }
}

fn append_text(target: &mut String, delta: &str) {
    let mut limit = delta.len().min(TEXT_LIMIT.saturating_sub(target.len()));
    while !delta.is_char_boundary(limit) {
        limit -= 1;
    }
    target.push_str(&delta[..limit]);
}

struct Response {
    id: String,
    items: Vec<Value>,
    message: Option<OutputMessage>,
}

struct OutputMessage {
    id: String,
    index: usize,
    text: String,
    transcript: String,
    text_index: Option<usize>,
    audio_index: Option<usize>,
}

impl Response {
    fn value(&self, status: &str, reason: Option<&str>, usage: Option<&SessionTapStats>) -> Value {
        let stats = usage.map(|usage| json!({
            "input_tokens":usage.input_tokens,"output_tokens":usage.output_tokens,
            "total_tokens":usage.total_tokens.max(usage.input_tokens + usage.output_tokens),
            "input_token_details":{"audio_tokens":usage.audio_input_tokens,"text_tokens":usage.text_input_tokens},
            "output_token_details":{"audio_tokens":usage.audio_output_tokens,"text_tokens":usage.text_output_tokens}
        }));
        json!({"id":self.id,"object":"realtime.response","status":status,
            "status_details":reason.map(|reason| json!({"type":"cancelled","reason":reason})),
            "output":self.items,"usage":stats})
    }

    fn delta(&mut self, out: &mut Events, kind: &str, delta: &str) {
        let message = self.message.get_or_insert_with(|| {
            let index = self.items.len();
            let id = id("item");
            let item = json!({"id":id,"object":"realtime.item","type":"message","role":"assistant","status":"in_progress","content":[]});
            self.items.push(item.clone());
            out.client.push(event("response.output_item.added", json!({"response_id":self.id,"output_index":index,"item":item})));
            OutputMessage { id, index, text:String::new(), transcript:String::new(), text_index:None, audio_index:None }
        });
        let is_text = kind == "text";
        let index = if is_text {
            &mut message.text_index
        } else {
            &mut message.audio_index
        };
        let content = self.items[message.index]["content"]
            .as_array_mut()
            .expect("message content is an array");
        let index = *index.get_or_insert_with(|| {
            let part = if is_text {
                json!({"type":"output_text","text":""})
            } else {
                json!({"type":"output_audio","transcript":""})
            };
            let index = content.len();
            content.push(part.clone());
            out.client.push(event(
                "response.content_part.added",
                json!({"response_id":self.id,"item_id":message.id,
                "output_index":message.index,"content_index":index,"part":part}),
            ));
            index
        });
        let name = match kind {
            "text" => {
                append_text(&mut message.text, delta);
                "response.output_text.delta"
            }
            "transcript" => {
                append_text(&mut message.transcript, delta);
                "response.output_audio_transcript.delta"
            }
            _ => "response.output_audio.delta",
        };
        out.client.push(event(
            name,
            json!({"response_id":self.id,"item_id":message.id,
            "output_index":message.index,"content_index":index,"delta":delta}),
        ));
    }

    fn finish_message(&mut self, out: &mut Events) {
        let Some(message) = self.message.take() else {
            return;
        };
        let item = &mut self.items[message.index];
        if let Some(index) = message.text_index {
            item["content"][index]["text"] = json!(message.text);
            out.client.push(event(
                "response.output_text.done",
                json!({"response_id":self.id,"item_id":message.id,
                "output_index":message.index,"content_index":index,"text":message.text}),
            ));
        }
        if let Some(index) = message.audio_index {
            item["content"][index]["transcript"] = json!(message.transcript);
            out.client.push(event(
                "response.output_audio.done",
                json!({"response_id":self.id,"item_id":message.id,
                "output_index":message.index,"content_index":index}),
            ));
            out.client.push(event("response.output_audio_transcript.done", json!({"response_id":self.id,"item_id":message.id,
                "output_index":message.index,"content_index":index,"transcript":message.transcript})));
        }
        for (index, part) in item["content"].as_array().into_iter().flatten().enumerate() {
            out.client.push(event(
                "response.content_part.done",
                json!({"response_id":self.id,"item_id":message.id,
                "output_index":message.index,"content_index":index,"part":part}),
            ));
        }
        item["status"] = json!("completed");
        out.client.push(event(
            "response.output_item.done",
            json!({"response_id":self.id,"output_index":message.index,"item":item}),
        ));
    }

    fn function(&mut self, out: &mut Events, call: &str, name: &str, args: &Value) {
        self.finish_message(out);
        let id = id("item");
        let index = self.items.len();
        let args = if args.is_null() {
            "{}".to_owned()
        } else {
            args.to_string()
        };
        let mut item = json!({"id":id,"object":"realtime.item","type":"function_call","call_id":call,
            "name":name,"status":"in_progress","arguments":""});
        out.client.push(event(
            "response.output_item.added",
            json!({"response_id":self.id,"output_index":index,"item":item}),
        ));
        out.client.push(event(
            "response.function_call_arguments.done",
            json!({"response_id":self.id,"output_index":index,
            "item_id":id,"call_id":call,"name":name,"arguments":args}),
        ));
        item["arguments"] = json!(args);
        item["status"] = json!("completed");
        out.client.push(event(
            "response.output_item.done",
            json!({"response_id":self.id,"output_index":index,"item":item}),
        ));
        self.items.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_settings_and_refuses_post_setup_changes() {
        let mut gemini = Gemini::new("combo", "gemini-live", None);
        gemini.configure(&json!({"instructions":"Be brief","output_modalities":["audio"],
            "audio":{"input":{"turn_detection":null,"transcription":{"language":"en"}},"output":{"voice":"Kore"}},
            "tools":[{"type":"function","name":"lookup","parameters":{"type":"object"}}]})).unwrap();
        let setup = gemini.setup("gemini-live", None, false);
        assert_eq!(setup["setup"]["model"], "models/gemini-live");
        assert_eq!(
            setup["setup"]["systemInstruction"]["parts"][0]["text"],
            "Be brief"
        );
        assert_eq!(
            setup["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]
                ["prebuiltVoiceConfig"]["voiceName"],
            "Kore"
        );
        assert_eq!(
            setup["setup"]["inputAudioTranscription"]["languageCodes"],
            json!(["en"])
        );
        assert_eq!(
            setup["setup"]["tools"][0]["functionDeclarations"][0]["name"],
            "lookup"
        );
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["disabled"],
            true
        );
        assert!(gemini
            .client(
                json!({"type":"session.update","session":{"instructions":"Different"}}),
                &mut Meter::default()
            )
            .is_err());
    }

    #[test]
    fn manual_buffer_clear_never_sends_abandoned_audio() {
        let mut gemini = Gemini::new("combo", "gemini-live", None);
        gemini
            .configure(&json!({"audio":{"input":{"turn_detection":null}}}))
            .unwrap();
        let mut meter = Meter::default();
        let append = json!({"type":"input_audio_buffer.append","audio":"AQACAAMA"});
        assert!(gemini
            .client(append.clone(), &mut meter)
            .unwrap()
            .upstream
            .is_empty());
        assert!(gemini
            .client(json!({"type":"input_audio_buffer.clear"}), &mut meter)
            .unwrap()
            .upstream
            .is_empty());
        assert!(gemini
            .client(json!({"type":"input_audio_buffer.commit"}), &mut meter)
            .is_err());
        gemini.client(append, &mut meter).unwrap();
        gemini
            .client(json!({"type":"input_audio_buffer.commit"}), &mut meter)
            .unwrap();
        let frames = gemini
            .client(json!({"type":"response.create"}), &mut meter)
            .unwrap()
            .upstream;
        assert!(frames[0]["realtimeInput"]["activityStart"].is_object());
        assert_eq!(
            frames[1]["realtimeInput"]["audio"]["mimeType"],
            "audio/pcm;rate=16000"
        );
        assert!(frames[2]["realtimeInput"]["activityEnd"].is_object());
    }
}
