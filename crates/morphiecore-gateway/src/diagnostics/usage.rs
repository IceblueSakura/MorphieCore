use super::local::Fields;
use crate::semantic::{
    context::ConversationContext,
    task::generation::{InputTokenRelation, Usage},
};
use serde_json::Value;

pub(super) struct Generation {
    session_tag: Option<u128>,
    pub(super) counts: Option<Usage>,
}

impl Generation {
    pub(super) fn new(key: &[u8; 32], agent: &str, conversation: &ConversationContext) -> Self {
        let session_tag = conversation.is_conversation_scoped().then(|| {
            // Scope caller-supplied identifiers to the authenticated Agent and this run.
            let mut hasher = blake3::Hasher::new_keyed(key);
            hasher.update(b"MorphieCore.diagnostics.session.v1\0");
            hasher.update(agent.as_bytes());
            hasher.update(b"\0");
            hasher.update(conversation.id().as_bytes());
            let hash = hasher.finalize();
            u128::from_be_bytes(hash.as_bytes()[..16].try_into().expect("16-byte prefix"))
        });
        Self {
            session_tag,
            counts: None,
        }
    }

    pub(super) fn append(&self, fields: &mut Fields) {
        fields.push(("usage.observed", Value::from(self.counts.is_some())));
        if let Some(tag) = self.session_tag {
            fields.push(("session_tag", Value::from(format!("{tag:032x}"))));
        }
        let Some(usage) = self.counts else {
            return;
        };
        let relation = match usage.input_relation {
            InputTokenRelation::IncludesCache => "includes_cache",
            InputTokenRelation::ExcludesCacheReadAndWrite => "excludes_cache_read_and_write",
            InputTokenRelation::Unreported => "unreported",
        };
        fields.push(("usage.input_relation", Value::from(relation)));
        fields.extend(
            [
                ("usage.input_tokens", usage.input_tokens),
                ("usage.cached_input_tokens", usage.cached_input_tokens),
                (
                    "usage.cache_write_input_tokens",
                    usage.input_cache_write_tokens,
                ),
                ("usage.output_tokens", usage.output_tokens),
                ("usage.reasoning_tokens", usage.reasoning_tokens),
                ("usage.total_tokens", usage.total_tokens),
            ]
            .into_iter()
            .filter_map(|(key, value)| Some((key, Value::from(value?)))),
        );
    }
}
