//! Bounded step scheduler linearizing interleaved upstream stream items into sequential
//! Interactions steps without unbounded buffering.
use super::*;
use crate::{
    failure::CarrierReason,
    semantic::task::generation::{ItemLifecycle, MAX_ITEMS, MAX_TOTAL_BYTES, PartId},
};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Thinking,
    Tool,
}

struct Part {
    events: VecDeque<Box<StreamEvent>>,
    closed: bool,
}

struct Owner {
    kind: Kind,
    start: Option<Box<StreamEvent>>,
    events: VecDeque<Box<StreamEvent>>,
    parts: BTreeMap<PartId, Box<Part>>,
    order: VecDeque<PartId>,
    finish: Option<Box<StreamEvent>>,
}

const OWNER_BYTES: usize = size_of::<Owner>() + 512;
const PART_BYTES: usize = size_of::<Part>() + 512;
const EVENT_BYTES: usize = 2 * size_of::<StreamEvent>() + 64;

fn pop<T>(queue: &mut VecDeque<T>) -> Option<T> {
    let value = queue.pop_front();
    if queue.capacity() > queue.len().saturating_mul(2) {
        queue.shrink_to_fit();
    }
    value
}

fn bytes(event: &StreamEvent) -> usize {
    let replay = match event {
        StreamEvent::ItemStarted { replay, .. } | StreamEvent::ItemFinished { replay, .. } => {
            replay.as_ref().map_or(0, |r| {
                r.value.as_str().len() + r.origin.as_ref().map_or(0, |o| o.as_str().len())
            })
        }
        _ => 0,
    };
    EVENT_BYTES
        + replay
        + match event {
            StreamEvent::ItemStarted {
                kind: ItemKind::ToolCall { call_id, name, .. },
                ..
            } => call_id.as_str().len() + name.as_str().len(),
            StreamEvent::Delta { fragment, .. } => fragment.len(),
            _ => 0,
        }
}

pub(super) enum Ready {
    Event(Box<StreamEvent>),
    ClosePart,
    CloseOwner(ItemId),
}

#[derive(Default)]
pub struct Schedule {
    owners: BTreeMap<ItemId, Box<Owner>>,
    order: VecDeque<ItemId>,
    bytes: usize,
    events: usize,
}

impl Schedule {
    pub fn project(
        &mut self,
        event: &StreamEvent,
        limits: crate::stream::SseLimits,
    ) -> Result<Vec<StreamEvent>, CodecError> {
        let queued = self.push(event, limits)?;
        let terminal = matches!(event, StreamEvent::Terminal { .. });
        let mut events = vec![];
        while let Some(ready) = self.pop(terminal) {
            match ready {
                Ready::Event(event) => events.push(*event),
                Ready::ClosePart | Ready::CloseOwner(..) => {}
            }
        }
        if !queued {
            events.push(event.clone());
        }
        Ok(events)
    }

    fn charge(&mut self, amount: usize) -> Result<(), CodecError> {
        self.bytes = self.bytes.checked_add(amount).ok_or(CodecError::Limit)?;
        if self.bytes > MAX_TOTAL_BYTES {
            return Err(CodecError::Limit);
        }
        Ok(())
    }

    fn charge_event(
        &mut self,
        event: &StreamEvent,
        limits: crate::stream::SseLimits,
    ) -> Result<(), CodecError> {
        if self.events >= limits.max_events {
            return Err(CodecError::Limit);
        }
        self.charge(bytes(event))?;
        self.events += 1;
        Ok(())
    }

    pub(super) fn push(
        &mut self,
        event: &StreamEvent,
        limits: crate::stream::SseLimits,
    ) -> Result<bool, CodecError> {
        if let StreamEvent::ItemStarted { item, kind, replay } = event {
            let kind = match kind {
                ItemKind::Message { phase: None } => Kind::Text,
                ItemKind::Reasoning => Kind::Thinking,
                ItemKind::ToolCall { context, .. } => {
                    if replay.is_some() {
                        return Err(CodecError::Unsupported(CarrierReason::Replay));
                    }
                    if !context.is_direct() || context.alias_domain.is_some() {
                        return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                    }
                    Kind::Tool
                }
                _ => return Err(CodecError::Unsupported(CarrierReason::Unavailable)),
            };
            if self.owners.contains_key(item) {
                return Err(CodecError::invalid());
            }
            if self.owners.len() >= MAX_ITEMS {
                return Err(CodecError::Limit);
            }
            self.charge(OWNER_BYTES)?;
            self.charge_event(event, limits)?;
            self.order.push_back(*item);
            self.owners.insert(
                *item,
                Box::new(Owner {
                    kind,
                    start: Some(Box::new(event.clone())),
                    events: VecDeque::new(),
                    parts: BTreeMap::new(),
                    order: VecDeque::new(),
                    finish: None,
                }),
            );
            return Ok(true);
        }

        let (item, part) = match event {
            StreamEvent::PartStarted { item, part, .. }
            | StreamEvent::ValueFinished { item, part }
            | StreamEvent::PartFinished { item, part }
            | StreamEvent::PartInterrupted { item, part }
            | StreamEvent::Delta { item, part, .. } => (*item, Some(*part)),
            StreamEvent::ItemFinished { item, .. } => (*item, None),
            _ => return Ok(false),
        };
        let owner = self.owners.get(&item).ok_or(CodecError::invalid())?;
        if owner.finish.is_some() {
            return Err(CodecError::invalid());
        }
        if let StreamEvent::Delta {
            fragment, logprobs, ..
        } = event
        {
            if !logprobs.is_empty() {
                return Err(CodecError::Unsupported(CarrierReason::Unavailable));
            }
            if fragment.is_empty() {
                return Ok(true);
            }
        }
        if let StreamEvent::PartStarted { kind, .. } = event {
            match owner.kind {
                Kind::Thinking if !matches!(kind, PartKind::Summary | PartKind::ReasoningText) => {
                    return Err(CodecError::Unsupported(CarrierReason::Reasoning));
                }
                Kind::Text if !matches!(kind, PartKind::Text | PartKind::Refusal) => {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                Kind::Tool
                    if !matches!(kind, PartKind::Arguments | PartKind::StructuredArguments) =>
                {
                    return Err(CodecError::Unsupported(CarrierReason::Unavailable));
                }
                _ => {}
            }
        }
        let text = matches!(owner.kind, Kind::Text);
        if matches!(owner.kind, Kind::Tool)
            && matches!(
                event,
                StreamEvent::ItemFinished {
                    replay: Some(_),
                    ..
                }
            )
        {
            return Err(CodecError::Unsupported(CarrierReason::Replay));
        }
        if part.is_none()
            && text
            && owner.parts.values().any(|p| !p.closed)
            && !matches!(
                event,
                StreamEvent::ItemFinished {
                    status: ItemLifecycle::Incomplete,
                    ..
                }
            )
        {
            return Err(CodecError::invalid());
        }

        self.charge_event(event, limits)?;
        if text && matches!(event, StreamEvent::PartStarted { .. }) {
            self.charge(PART_BYTES)?;
        }
        let owner = self.owners.get_mut(&item).expect("checked owner");
        if let Some(part) = part {
            if text {
                if matches!(event, StreamEvent::PartStarted { .. }) {
                    if owner.parts.contains_key(&part) {
                        return Err(CodecError::invalid());
                    }
                    if owner.parts.len() >= MAX_ITEMS {
                        return Err(CodecError::Limit);
                    }
                    owner.order.push_back(part);
                    owner.parts.insert(
                        part,
                        Box::new(Part {
                            events: VecDeque::new(),
                            closed: false,
                        }),
                    );
                }
                let pending = owner.parts.get_mut(&part).ok_or(CodecError::invalid())?;
                if pending.closed {
                    return Err(CodecError::invalid());
                }
                pending.closed = matches!(
                    event,
                    StreamEvent::PartFinished { .. } | StreamEvent::PartInterrupted { .. }
                );
                pending.events.push_back(Box::new(event.clone()));
            } else {
                owner.events.push_back(Box::new(event.clone()));
            }
        } else {
            owner.finish = Some(Box::new(event.clone()));
        }
        Ok(true)
    }

    pub(super) fn pop(&mut self, terminal: bool) -> Option<Ready> {
        let item = *self.order.front()?;
        let owner = self.owners.get_mut(&item).expect("ordered owner");
        let close_parts = terminal
            || matches!(
                owner.finish.as_deref(),
                Some(StreamEvent::ItemFinished {
                    status: ItemLifecycle::Incomplete,
                    ..
                })
            );
        let event = if let Some(start) = owner.start.take() {
            start
        } else if let Some(event) = pop(&mut owner.events) {
            event
        } else {
            while let Some(part) = owner.order.front().copied() {
                let pending = owner.parts.get_mut(&part).expect("ordered part");
                if let Some(event) = pop(&mut pending.events) {
                    self.bytes -= bytes(&event);
                    self.events -= 1;
                    return Some(Ready::Event(event));
                }
                if !pending.closed && !close_parts {
                    return None;
                }
                let closed = pending.closed;
                pop(&mut owner.order);
                owner.parts.remove(&part);
                self.bytes -= PART_BYTES;
                if !closed {
                    return Some(Ready::ClosePart);
                }
            }
            if owner.finish.is_none() && !terminal {
                return None;
            }
            let finish = owner.finish.take();
            pop(&mut self.order);
            self.owners.remove(&item);
            self.bytes -= OWNER_BYTES;
            match finish {
                Some(event) => event,
                None => return Some(Ready::CloseOwner(item)),
            }
        };
        self.bytes -= bytes(&event);
        self.events -= 1;
        Some(Ready::Event(event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linearizes_interleaved_items_and_releases_queue_capacity() {
        let mut schedule = Schedule::default();
        let limits = crate::stream::SseLimits::default();
        for item in [1, 2] {
            schedule
                .push(
                    &StreamEvent::ItemStarted {
                        item: ItemId::new(item),
                        kind: ItemKind::Message { phase: None },
                        replay: None,
                    },
                    limits,
                )
                .unwrap();
        }
        schedule
            .push(
                &StreamEvent::PartStarted {
                    item: ItemId::new(2),
                    part: PartId::new(1),
                    kind: PartKind::Text,
                },
                limits,
            )
            .unwrap();
        schedule
            .push(
                &StreamEvent::Delta {
                    item: ItemId::new(2),
                    part: PartId::new(1),
                    fragment: "second".into(),
                    logprobs: vec![],
                },
                limits,
            )
            .unwrap();
        assert!(matches!(
            schedule.pop(false),
            Some(Ready::Event(e)) if matches!(*e, StreamEvent::ItemStarted { item, .. } if item == ItemId::new(1))
        ));
        assert!(schedule.pop(false).is_none());
        schedule
            .push(
                &StreamEvent::ItemFinished {
                    item: ItemId::new(1),
                    status: ItemLifecycle::Completed,
                    replay: None,
                },
                limits,
            )
            .unwrap();
        let mut drained = vec![];
        while let Some(ready) = schedule.pop(false) {
            if let Ready::Event(e) = ready {
                drained.push(*e);
            }
        }
        assert!(matches!(
            drained[0],
            StreamEvent::ItemFinished { item, .. } if item == ItemId::new(1)
        ));
        assert!(matches!(
            drained[1],
            StreamEvent::ItemStarted { item, .. } if item == ItemId::new(2)
        ));
        assert!(matches!(
            drained[3],
            StreamEvent::Delta { item, ref fragment, .. } if item == ItemId::new(2) && fragment == "second"
        ));
        assert_eq!(schedule.events, 0);
    }
}
