use super::config::Dialect;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub(super) struct ChatRequest<'a> {
    pub(super) model: &'a str,
    pub(super) messages: [ChatMessage<'a>; 1],
    pub(super) stream: bool,
}

#[derive(Serialize)]
pub(super) struct ChatMessage<'a> {
    pub(super) role: &'static str,
    pub(super) content: &'a str,
}

impl<'a> ChatRequest<'a> {
    pub(super) fn user(model: &'a str, content: &'a str, stream: bool) -> Self {
        Self {
            model,
            messages: [ChatMessage {
                role: "user",
                content,
            }],
            stream,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ChatStreamChunk {
    pub(super) message: Option<ChatMessageResponse>,
    #[serde(default)]
    pub(super) done: bool,
    /// Ollama meldet Fehler während der Erzeugung als Zeile trotz HTTP 200.
    pub(super) error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
pub(super) struct ChatMessageResponse {
    pub(super) content: String,
}

/// Ein Ereignis des Stroms von `/v1/chat/completions`.
#[derive(Deserialize)]
struct OpenAiStreamChunk {
    #[serde(default)]
    choices: Vec<OpenAiStreamChoice>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct OpenAiStreamChoice {
    delta: Option<OpenAiDelta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiDelta {
    content: Option<String>,
}

/// Eine Zeile des Chat-Stroms in gemeinsamer Form; `None` für Zeilen ohne Inhalt
/// (Leerzeilen, bei Server-Sent Events auch Kommentare und andere Felder).
pub(super) fn parse_stream_line(
    dialect: Dialect,
    line: &[u8],
) -> std::result::Result<Option<ChatStreamChunk>, &'static str> {
    if line.is_empty() {
        return Ok(None);
    }
    if dialect == Dialect::Ollama {
        return parse_json(line).map(Some);
    }
    let data = match line.strip_prefix(b"data:") {
        Some(data) => data.trim_ascii(),
        // Manche Server melden Fehler als bloße JSON-Zeile.
        None if line.starts_with(b"{") => line,
        None => return Ok(None),
    };
    if data == b"[DONE]" {
        return Ok(Some(ChatStreamChunk {
            message: None,
            done: true,
            error: None,
        }));
    }
    let chunk: OpenAiStreamChunk = parse_json(data)?;
    let choice = chunk.choices.into_iter().next();
    let done = choice.as_ref().is_some_and(|c| c.finish_reason.is_some());
    let message = choice
        .and_then(|c| c.delta)
        .and_then(|d| d.content)
        .map(|content| ChatMessageResponse { content });
    Ok(Some(ChatStreamChunk {
        message,
        done,
        error: chunk.error,
    }))
}

#[derive(Serialize)]
pub(super) struct GenerateRequest<'a> {
    pub(super) model: &'a str,
    pub(super) prompt: &'a str,
    pub(super) stream: bool,
}

#[derive(Deserialize)]
pub(super) struct GenerateResponse {
    pub(super) response: String,
}

#[derive(Serialize)]
pub(super) struct EmbedRequest<'a> {
    pub(super) model: &'a str,
    pub(super) prompt: &'a str,
}

#[derive(Deserialize)]
pub(super) struct EmbedResponse {
    pub(super) embedding: Vec<f32>,
}

/// Batch-Embedding Request für `/api/embed` (Ollama ≥ 0.3.9).
#[derive(Serialize)]
pub(super) struct BatchEmbedRequest<'a> {
    pub(super) model: &'a str,
    pub(super) input: &'a [&'a str],
}

/// Batch-Embedding Response.
#[derive(Deserialize)]
pub(super) struct BatchEmbedResponse {
    pub(super) embeddings: Vec<Vec<f32>>,
}

/// Antwort von `/v1/embeddings` (OpenAI-kompatibel).
#[derive(Deserialize)]
pub(super) struct OpenAiEmbedResponse {
    pub(super) data: Vec<OpenAiEmbedding>,
}

#[derive(Deserialize)]
pub(super) struct OpenAiEmbedding {
    pub(super) index: usize,
    pub(super) embedding: Vec<f32>,
}

/// Antwort von `/v1/models` (OpenAI-kompatibel).
#[derive(Deserialize)]
pub(super) struct OpenAiModels {
    pub(super) data: Vec<OpenAiModel>,
}

#[derive(Deserialize)]
pub(super) struct OpenAiModel {
    pub(super) id: String,
}

/// Liest JSON vom Server. Der Fehler nennt nur die Art: Der Text von `serde_json` würde
/// Teile der Antwort wiederholen.
pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> std::result::Result<T, &'static str> {
    use serde_json::error::Category;
    serde_json::from_slice(bytes).map_err(|e| match e.classify() {
        Category::Io => "unreadable JSON",
        Category::Syntax => "malformed JSON",
        Category::Data => "unexpected JSON structure",
        Category::Eof => "truncated JSON",
    })
}
