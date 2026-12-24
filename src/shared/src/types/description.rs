use candid::CandidType;
use serde::{Deserialize, Serialize};

/// A multiformat description.
/// Provides multiple versions of the same content for different rendering environments.
#[derive(CandidType, Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Description {
    /// The mandatory plain text description.
    pub plain: String,
    /// Optional markdown version of the description.
    pub markdown: Option<String>,
    /// Optional HTML version of the description.
    pub html: Option<String>,
}

impl Description {
    /// Creates a new plain-text-only description.
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            plain: text.into(),
            ..Default::default()
        }
    }
}
