//! Scoped membership and target adjacency are independent: a valid IR envelope
//! may have gaps, and its members need not have the Chat shape.
use crate::semantic::task::generation::*;
use std::collections::BTreeSet;

pub(in crate::openai) struct Index<'a> {
    items: &'a [(ItemId, Item)],
    positions: Vec<(ItemId, usize)>,
}

impl<'a> Index<'a> {
    pub fn new(items: &'a [(ItemId, Item)], groups: &[MessageEnvelope]) -> Self {
        let mut positions = Vec::new();
        if !groups.is_empty() {
            positions.extend(items.iter().enumerate().map(|(i, (id, _))| (*id, i)));
            positions.sort_unstable_by_key(|&(id, _)| id);
        }
        Self { items, positions }
    }

    fn position(&self, id: &ItemId) -> Option<usize> {
        let i = self
            .positions
            .binary_search_by_key(id, |&(key, _)| key)
            .ok()?;
        Some(self.positions[i].1)
    }

    pub fn item(&self, id: &ItemId) -> Option<&Item> {
        Some(&self.items[self.position(id)?].1)
    }

    pub fn adjacent(&self, group: &MessageEnvelope) -> bool {
        let Some(first) = group.members().first() else {
            return true;
        };
        self.position(first).is_some_and(|start| {
            self.items[start..]
                .iter()
                .take(group.members().len())
                .map(|(id, _)| id)
                .eq(group.members())
        })
    }

    pub fn chat_owner(&self, group: &MessageEnvelope) -> Option<ItemId> {
        let (owner, calls) = group.members().split_first()?;
        if group.role() != MessageEnvelopeRole::Assistant
            || !matches!(self.item(owner), Some(Item::Message(m)) if m.role == MessageRole::Assistant)
        {
            return None;
        }
        calls
            .iter()
            .all(|id| matches!(self.item(id), Some(Item::ToolCall(_) | Item::CustomCall(_))))
            .then_some(*owner)
    }
}

#[derive(Default)]
pub(in crate::openai) struct Ownership {
    pub calls: BTreeSet<ItemId>,
    pub foreign_groups: bool,
}

/// Lowering checks continuity of Chat-shaped groups. Final encoders additionally
/// require every remaining group to have that shape, and reuse the checked calls.
pub(in crate::openai) fn contiguous(
    items: &[(ItemId, Item)],
    groups: &[MessageEnvelope],
) -> Option<Ownership> {
    let index = Index::new(items, groups);
    let mut ownership = Ownership::default();
    for group in groups {
        if index.chat_owner(group).is_none() {
            ownership.foreign_groups = true;
            continue;
        }
        if !index.adjacent(group) {
            return None;
        }
        ownership.calls.extend(&group.members()[1..]);
    }
    Some(ownership)
}
