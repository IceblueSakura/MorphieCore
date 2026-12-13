//! Validated Generation request construction and owned history transforms.
use crate::task::generation::{history::envelope::MessageEnvelopes, *};
use crate::value::{Presence, Text};
use std::sync::Arc;
mod client_managed;
pub use client_managed::ClientManaged;
pub(super) mod context_transform;
pub use context_transform::{
    ContextBuild, ContextChange, ContextEdit, ContextError, ContextStage, SelectedHistory,
};
mod settings;
pub use settings::{
    GenerationControls, GenerationSettings, InstructionText, RootInstructions, Truncation,
};
mod cached_context;
pub use cached_context::CachedContextReference;
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GenerationRequest {
    // Keep the decoded buffer intact across settings-only projections. Only
    // validated context edits can detach and mutate the shared sequence.
    items: Arc<Vec<(ItemId, Item)>>,
    resources: ResourceTable,
    cached_context: Option<CachedContextReference>,
    settings: Arc<GenerationSettings>,
    envelopes: MessageEnvelopes,
}
impl GenerationRequest {
    /// All retained declarations, not the current callable set. Namespace
    /// containers and item attribution survive this borrowed view.
    pub fn tool_declarations(&self) -> impl Iterator<Item = (Option<ItemId>, ToolDeclaration<'_>)> {
        self.tools()
            .iter()
            .map(|tool| (None, ToolDeclaration::from(tool)))
            .chain(self.items().iter().flat_map(|(id, item)| {
                let batch = match item {
                    Item::ToolBatch(batch) => batch.tools.as_slice(),
                    _ => &[],
                };
                let single = match item {
                    Item::ToolChange(ToolChange {
                        action: ToolChangeAction::AddDefinition(tool),
                        ..
                    }) => Some(ToolDeclaration::Function(tool)),
                    _ => None,
                };
                batch
                    .iter()
                    .map(ToolDeclaration::from)
                    .chain(single)
                    .map(move |tool| (Some(*id), tool))
            }))
    }
    pub fn function_tools(&self) -> impl Iterator<Item = &FunctionTool> {
        self.tool_declarations()
            .flat_map(|(_, tool)| tool.leaves())
            .filter_map(ToolDeclaration::function)
    }
    /// Edit root and inline functions atomically. Only inline declarations can
    /// require a history edit, with the usual identity and attribution checks.
    pub fn edit_function_tools(
        mut self,
        visit: impl FnMut(Option<ItemId>, &mut FunctionTool),
    ) -> Result<Self, GenerationError> {
        let mut items = self
            .tool_declarations()
            .any(|(owner, _)| owner.is_some())
            .then(|| self.items().to_vec());
        for_each_function_tool_mut(
            Arc::make_mut(&mut self.settings),
            items.as_deref_mut().unwrap_or_default(),
            visit,
        );
        if let Some(items) = items {
            return self.with_items(items);
        }
        self.validate()?;
        Ok(self)
    }
    pub fn available_tool_count(&self) -> Result<usize, GenerationError> {
        crate::task::generation::validate::tool_choice(
            self.tools(),
            self.items(),
            self.tool_choice(),
        )
    }
    pub fn new(
        items: Vec<(ItemId, Item)>,
        controls: GenerationControls,
    ) -> Result<Self, GenerationError> {
        Self::from_settings(
            items,
            GenerationSettings {
                controls,
                ..Default::default()
            },
        )
    }
    pub fn from_settings(
        items: Vec<(ItemId, Item)>,
        settings: GenerationSettings,
    ) -> Result<Self, GenerationError> {
        Self::from_resources(items, settings, ResourceTable::default())
    }
    pub fn from_resources(
        items: Vec<(ItemId, Item)>,
        settings: GenerationSettings,
        resources: ResourceTable,
    ) -> Result<Self, GenerationError> {
        Self::from_resources_and_envelopes(items, settings, resources, vec![])
    }
    /// Initial construction establishes attribution atomically. Later envelope
    /// changes are edits and cannot reattribute retained calls.
    pub fn from_resources_and_envelopes(
        items: Vec<(ItemId, Item)>,
        settings: GenerationSettings,
        resources: ResourceTable,
        groups: Vec<MessageEnvelope>,
    ) -> Result<Self, GenerationError> {
        let envelopes = MessageEnvelopes::new(&items, groups)?;
        let r = Self {
            items: Arc::new(items),
            resources,
            cached_context: None,
            settings: Arc::new(settings),
            envelopes,
        };
        r.validate()?;
        Ok(r)
    }
    pub fn validate(&self) -> Result<(), GenerationError> {
        self.retained_bytes().map(|_| ())
    }
    /// Validated semantic storage charge, independent of any wire representation.
    pub fn retained_bytes(&self) -> Result<usize, GenerationError> {
        let settings = self.settings.validate()?;
        if self.settings.reasoning.mode == Presence::Null {
            return Err(GenerationError::InvalidControl);
        }
        let items = if self.items.is_empty() && self.settings.instructions.as_ref().is_some() {
            0
        } else {
            crate::task::generation::validate::items(&self.items, false, &self.resources)?
        };
        crate::task::generation::validate::tool_choice(
            self.tools(),
            &self.items,
            self.tool_choice(),
        )?;
        let resources = self.resources.uncharged_bytes(&self.items)?;
        let cached_context = self
            .cached_context
            .as_ref()
            .map_or(0, CachedContextReference::bytes);
        let envelopes = self.envelopes.validate(&self.items)?;
        let bytes = items
            .saturating_add(settings)
            .saturating_add(resources)
            .saturating_add(cached_context)
            .saturating_add(envelopes);
        if bytes > MAX_TOTAL_BYTES {
            return Err(GenerationError::Limit);
        }
        Ok(bytes)
    }
    pub fn items(&self) -> &[(ItemId, Item)] {
        &self.items
    }
    pub fn resources(&self) -> &ResourceTable {
        &self.resources
    }
    pub fn cached_context(&self) -> Option<&CachedContextReference> {
        self.cached_context.as_ref()
    }
    pub fn with_cached_context(
        mut self,
        reference: Option<CachedContextReference>,
    ) -> Result<Self, GenerationError> {
        self.cached_context = reference;
        self.validate()?;
        Ok(self)
    }
    pub fn with_resources(mut self, resources: ResourceTable) -> Result<Self, GenerationError> {
        self.resources = resources;
        self.validate()?;
        Ok(self)
    }
    pub fn settings(&self) -> &GenerationSettings {
        &self.settings
    }
    pub fn message_envelopes(&self) -> &[MessageEnvelope] {
        self.envelopes.values()
    }
    pub fn with_message_envelopes(
        mut self,
        groups: Vec<MessageEnvelope>,
    ) -> Result<Self, GenerationError> {
        let envelopes = MessageEnvelopes::new(&self.items, groups)?;
        context_transform::check_protected_edits(
            &self.items,
            self.message_envelopes(),
            &self.items,
            envelopes.values(),
        )?;
        self.envelopes = envelopes;
        self.validate()?;
        Ok(self)
    }
    pub fn controls(&self) -> &GenerationControls {
        &self.settings.controls
    }
    pub fn tools(&self) -> &[ToolDefinition] {
        self.settings.tools.as_deref().unwrap_or_default()
    }
    pub fn tools_present(&self) -> bool {
        self.settings.tools.is_some()
    }
    pub fn tool_choice(&self) -> Option<&ToolChoice> {
        self.settings.tool_choice.as_ref()
    }
    pub fn parallel_tool_calls(&self) -> Option<bool> {
        self.settings.parallel_tool_calls
    }
    pub fn output(&self) -> &OutputConstraint {
        self.settings.output()
    }
    pub fn text_options(&self) -> &TextOptions {
        &self.settings.text
    }
    pub fn instructions(&self) -> &Option<RootInstructions> {
        &self.settings.instructions
    }
    pub fn reasoning(&self) -> &ReasoningRequest {
        &self.settings.reasoning
    }
    pub fn with_settings(mut self, settings: GenerationSettings) -> Result<Self, GenerationError> {
        self.settings = Arc::new(settings);
        self.validate()?;
        Ok(self)
    }
    pub fn with_tool_settings(
        self,
        tools: Option<Vec<ToolDefinition>>,
        choice: Option<ToolChoice>,
        parallel: Option<bool>,
    ) -> Result<Self, GenerationError> {
        let mut settings = self.settings().clone();
        settings.tools = tools;
        settings.tool_choice = choice;
        settings.parallel_tool_calls = parallel;
        self.with_settings(settings)
    }
    pub fn with_tools(
        self,
        tools: Vec<ToolDefinition>,
        choice: ToolChoice,
    ) -> Result<Self, GenerationError> {
        let parallel = self.parallel_tool_calls();
        self.with_tool_settings(Some(tools), Some(choice), parallel)
    }
    pub fn with_output(self, output: OutputConstraint) -> Result<Self, GenerationError> {
        let mut settings = self.settings().clone();
        settings.text.presence = Some(());
        settings.text.format = Some(output);
        self.with_settings(settings)
    }
    pub fn with_reasoning(self, reasoning: ReasoningRequest) -> Result<Self, GenerationError> {
        let mut settings = self.settings().clone();
        settings.reasoning = reasoning;
        self.with_settings(settings)
    }
    /// A projection can change declarations and history together without validating
    /// an intermediate state whose selection no longer has its activation item.
    pub fn with_items_and_settings(
        mut self,
        items: Vec<(ItemId, Item)>,
        settings: GenerationSettings,
    ) -> Result<Self, GenerationError> {
        self.settings = Arc::new(settings);
        self.with_items(items)
    }
    pub fn with_items(self, items: Vec<(ItemId, Item)>) -> Result<Self, GenerationError> {
        if items.len() > MAX_ITEMS {
            return Err(GenerationError::Limit);
        }
        let envelopes = self.envelopes.edited(&items)?;
        self.replace_history(items, envelopes)
    }
    /// Reordering members changes their envelope order in the same edit. Check
    /// attribution against the original history, never a detached intermediate.
    pub fn with_items_and_envelopes(
        self,
        items: Vec<(ItemId, Item)>,
        groups: Vec<MessageEnvelope>,
    ) -> Result<Self, GenerationError> {
        if items.len() > MAX_ITEMS {
            return Err(GenerationError::Limit);
        }
        let envelopes = MessageEnvelopes::new(&items, groups)?;
        self.replace_history(items, envelopes)
    }
    fn replace_history(
        mut self,
        items: Vec<(ItemId, Item)>,
        envelopes: MessageEnvelopes,
    ) -> Result<Self, GenerationError> {
        let source_envelopes = std::mem::replace(&mut self.envelopes, envelopes);
        let source = std::mem::replace(&mut self.items, Arc::new(items));
        self.validate()?;
        crate::task::generation::identity::check_call_edits(&source, &self.items)?;
        context_transform::check_protected_edits(
            &source,
            source_envelopes.values(),
            &self.items,
            self.message_envelopes(),
        )?;
        Ok(self)
    }
    pub fn retain_items(
        self,
        mut keep: impl FnMut(ItemId, &Item) -> bool,
    ) -> Result<Self, GenerationError> {
        let items = self
            .items
            .iter()
            .filter(|(id, i)| keep(*id, i))
            .cloned()
            .collect();
        self.with_items(items)
    }
}
