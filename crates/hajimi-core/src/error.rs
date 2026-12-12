use crate::i18n::LocalizedMessage;
use serde_json::json;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct CoreError {
    pub message: LocalizedMessage,
}

impl From<LocalizedMessage> for CoreError {
    fn from(message: LocalizedMessage) -> Self {
        Self { message }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Serialize only the structured message, never raw serde diagnostics or input snippets.
        let encoded = serde_json::to_string(&self.message).map_err(|_| fmt::Error)?;
        f.write_str(&encoded)
    }
}

impl std::error::Error for CoreError {}

impl From<serde_json::Error> for CoreError {
    fn from(error: serde_json::Error) -> Self {
        let category = match error.classify() {
            serde_json::error::Category::Io => "io",
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "data",
            serde_json::error::Category::Eof => "eof",
        };
        let mut message = LocalizedMessage::new("profile.json_invalid");
        message.params.insert("category".into(), json!(category));
        message.params.insert("line".into(), json!(error.line()));
        message
            .params
            .insert("column".into(), json!(error.column()));
        message.into()
    }
}
