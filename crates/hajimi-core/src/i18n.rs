use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Locale-independent message; dotted keys resolve in locales/*.json.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalizedMessage {
    pub key: String,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
}

impl LocalizedMessage {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            params: BTreeMap::new(),
        }
    }
}
