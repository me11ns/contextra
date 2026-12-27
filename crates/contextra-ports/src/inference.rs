//! Inference and model engine port contracts.

pub use crate::embedding::{
    ContextSegment, EmbeddingError, EmbeddingProvider, LlmTextGenerator, LlmTextGeneratorStreaming,
    TextEmbeddingEngine,
};

/// Prelude for inference ports.
pub mod prelude {
    pub use super::{EmbeddingProvider, LlmTextGenerator, TextEmbeddingEngine};
}
