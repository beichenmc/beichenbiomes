//! Evaluation of the item-writing loot functions. Their parsers are in `model/items.rs`; each
//! function here is the `run` of its vanilla `functions/*Function` class.

use super::*;
use mc_protocol::item::{
    component_id, AttributeDisplay, AttributeModifierEntry, CustomModelData, DataComponent, FireworkExplosion,
    Filterable, Fireworks, PotionContents, WritableBookContent, WrittenBookContent,
};
use mc_nbt::{Compound, List};

impl<'m, 'c, R: LootRng> Eval<'m, 'c, R> {
    /// Run one item-writing function. `apply_function` routes only those here.
    pub(super) fn run_item_function(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        match f {
            // `SetItemFunction`: `ItemStack.transmuteCopy` keeps the count and the components.
            LootFunction::SetItem { item, .. } => ItemStack { item: *item, ..stack },
            LootFunction::SetCustomData { tag, .. } => set_custom_data(stack, tag),
            LootFunction::SetCustomModelData { floats, flags, strings, colors, .. } => {
                self.set_custom_model_data(stack, floats, flags, strings, colors)
            }
            LootFunction::ToggleTooltips { toggles, .. } => toggle_tooltips(stack, toggles),
            // `DiscardItem`: `ItemStack.EMPTY`.
            LootFunction::Discard { .. } => EMPTY_STACK,
            LootFunction::SetBookCover { title, author, generation, .. } => {
                set_book_cover(stack, title, author, generation)
            }
            LootFunction::SetWrittenBookPages { pages, op, .. } => set_written_book_pages(stack, pages, *op),
            LootFunction::SetWritableBookPages { pages, op, .. } => set_writable_book_pages(stack, pages, *op),
            LootFunction::SetLore { lore, op, .. } => set_lore(stack, lore, *op),
            LootFunction::SetAttributes { modifiers, replace, .. } => self.set_attributes(stack, modifiers, *replace),
            LootFunction::SetFireworks { explosions, flight_duration, .. } => {
                set_fireworks(stack, explosions, flight_duration)
            }
            LootFunction::SetFireworkExplosion { shape, colors, fade_colors, trail, twinkle, .. } => {
                set_firework_explosion(stack, shape, colors, fade_colors, trail, twinkle)
            }
            LootFunction::SetBannerPattern { patterns, append, .. } => set_banner_patterns(stack, patterns, *append),
            LootFunction::SetRandomDyes { number_of_dyes, .. } => self.set_random_dyes(stack, number_of_dyes),
            LootFunction::SetRandomPotion { options, .. } => self.set_random_potion(stack, options),
            // `SequenceFunction`: each function in turn, the output of one feeds the next.
            LootFunction::Sequence { functions, .. } => {
                let mut stack = stack;
                for inner in functions {
                    stack = self.apply_function(inner, stack);
                }
                stack
            }
            // `FilteredFunction`: the stack is tested against `item_filter` and the matching branch runs.
            LootFunction::Filtered { filter, on_pass, on_fail, .. } => {
                let chosen = if self.item_predicate(filter, &stack) { on_pass } else { on_fail };
                match chosen {
                    Some(inner) => self.apply_function(inner, stack),
                    None => stack,
                }
            }
            LootFunction::Reference { name, .. } => self.run_reference(stack, name),
            LootFunction::CopyName { source, .. } => self.copy_name(stack, *source),
            LootFunction::FillPlayerHead { entity, .. } => self.fill_player_head(stack, *entity),
            LootFunction::SetContainerLootTable { table, seed, .. } => set_container_loot_table(stack, table, *seed),
            LootFunction::CopyCustomData { source, ops, .. } => self.copy_custom_data(stack, *source, ops),
            LootFunction::SetContents { kind, entries, .. } => self.set_contents(stack, *kind, entries),
            LootFunction::ModifyContents { kind, modifier, .. } => {
                self.modify_contents(stack, *kind, modifier)
            }
            _ => stack,
        }
    }

    /// `FunctionReference`: run the item modifier `name`. Unknown names keep the stack (vanilla
    /// logs a warning), and a modifier already on the call path is a loop that keeps the stack
    /// (`LootContext.pushVisitedElement`).
    fn run_reference(&mut self, stack: ItemStack, name: &str) -> ItemStack {
        let Some(lookup) = self.modifiers else {
            return stack;
        };
        let Some(modifier) = lookup.item_modifier(name) else {
            return stack;
        };
        let key = modifier as *const LootFunction as usize;
        if self.visited.contains(&key) {
            return stack;
        }
        self.visited.push(key);
        let out = self.apply_function(modifier, stack);
        self.visited.pop();
        out
    }

    /// `SetCustomModelDataFunction`: each list is combined with the item's current list by its
    /// `ListOperation`, the rest of the component stays.
    fn set_custom_model_data(
        &mut self,
        mut stack: ItemStack,
        floats: &Option<(Vec<NumberProvider>, ListOp)>,
        flags: &Option<(Vec<bool>, ListOp)>,
        strings: &Option<(Vec<String>, ListOp)>,
        colors: &Option<(Vec<NumberProvider>, ListOp)>,
    ) -> ItemStack {
        let mut current = match stack.patch.get(mc_data::components::CUSTOM_MODEL_DATA) {
            Some(DataComponent::CustomModelData(c)) => c.clone(),
            _ => CustomModelData::default(),
        };
        if let Some((values, op)) = floats {
            let mapped: Vec<f32> = values.iter().map(|np| self.get_float(np)).collect();
            current.floats = op.apply(current.floats, &mapped, usize::MAX);
        }
        if let Some((values, op)) = flags {
            current.flags = op.apply(current.flags, values, usize::MAX);
        }
        if let Some((values, op)) = strings {
            current.strings = op.apply(current.strings, values, usize::MAX);
        }
        if let Some((values, op)) = colors {
            let mapped: Vec<i32> = values.iter().map(|np| self.get_int(np)).collect();
            current.colors = op.apply(current.colors, &mapped, usize::MAX);
        }
        set_component(&mut stack, "custom_model_data", DataComponent::CustomModelData(current));
        stack
    }

    /// `SetAttributesFunction`: each modifier takes one of its slot groups at random, then its
    /// amount; `replace` starts from no modifiers instead of the item's own.
    fn set_attributes(&mut self, mut stack: ItemStack, modifiers: &[AttributeSpec], replace: bool) -> ItemStack {
        let mut list = match (replace, stack.patch.get(mc_data::components::ATTRIBUTE_MODIFIERS)) {
            (false, Some(DataComponent::AttributeModifiers(existing))) => existing.clone(),
            _ => Vec::new(),
        };
        for m in modifiers {
            let slot = m.slots[self.rng.next_i32(m.slots.len() as i32).max(0) as usize];
            let amount = f64::from(self.get_float(&m.amount));
            list.push(AttributeModifierEntry {
                attribute: m.attribute,
                modifier_id: m.id.clone(),
                amount,
                operation: m.operation,
                slot,
                display: AttributeDisplay::Default,
            });
        }
        set_component(&mut stack, "attribute_modifiers", DataComponent::AttributeModifiers(list));
        stack
    }

    /// `SetRandomDyesFunction`: `number_of_dyes` random dye colors are mixed into the item.
    fn set_random_dyes(&mut self, stack: ItemStack, number_of_dyes: &NumberProvider) -> ItemStack {
        let rolls = self.get_int(number_of_dyes);
        if rolls <= 0 {
            return stack;
        }
        // `Util.getRandom(DyeColor.VALUES, random)` per roll.
        let dyes: Vec<i32> = (0..rolls)
            .map(|_| crate::trade::DYE_COLORS[self.rng.next_i32(16).max(0) as usize])
            .collect();
        crate::trade::set_random_dyes(stack, &dyes)
    }

    /// `SetRandomPotionFunction`: a random potion from `options` (all potions when absent), set
    /// with `PotionContents.withPotion`, which keeps the other potion fields.
    fn set_random_potion(&mut self, stack: ItemStack, options: &Option<ItemSet>) -> ItemStack {
        let names = match options {
            Some(ItemSet::Tag(tag)) => crate::trade::potion_choices(Some(tag.as_str())),
            Some(ItemSet::Names(names)) => Some(names.clone()),
            None => crate::trade::potion_choices(None),
        };
        let Some(names) = names else {
            return stack;
        };
        if names.is_empty() {
            return stack;
        }
        let pick = &names[self.rng.next_i32(names.len() as i32).max(0) as usize];
        let Some(id) = mc_data::registry::protocol_id("minecraft:potion", pick) else {
            return stack;
        };
        let mut stack = stack;
        let mut contents = match stack.patch.get(mc_data::components::POTION_CONTENTS) {
            Some(DataComponent::PotionContents(c)) => c.clone(),
            _ => PotionContents { potion: None, custom_color: None, custom_effects: Vec::new(), custom_name: None },
        };
        contents.potion = Some(id);
        set_component(&mut stack, "potion_contents", DataComponent::PotionContents(contents));
        stack
    }
}

/// `CompoundTag.merge`: compound values merge into the existing compound recursively; any other
/// value replaces the existing one.
fn merge_compound(target: &mut mc_nbt::Compound, source: &mc_nbt::Compound) {
    for (key, value) in source.iter() {
        let existing_compound = matches!(target.get(key), Some(mc_nbt::Tag::Compound(_)));
        match value {
            mc_nbt::Tag::Compound(s) if existing_compound => {
                if let Some(mc_nbt::Tag::Compound(t)) = target.get_mut(key) {
                    merge_compound(t, s);
                }
            }
            _ => {
                target.insert(key, value.clone());
            }
        }
    }
}

/// `SetCustomDataFunction` → `CustomData.update`: the tag is merged into the current custom data;
/// an empty result removes the component (`CustomData`).
fn set_custom_data(stack: ItemStack, tag: &mc_nbt::Compound) -> ItemStack {
    let mut merged = current_custom_data(&stack);
    merge_compound(&mut merged, tag);
    store_custom_data(stack, merged)
}

/// The item's custom data compound, or an empty one when it has none (`CustomData.EMPTY`).
fn current_custom_data(stack: &ItemStack) -> mc_nbt::Compound {
    match stack.patch.get(mc_data::components::CUSTOM_DATA) {
        Some(DataComponent::Nbt(mc_nbt::Tag::Compound(c))) => c.clone(),
        _ => mc_nbt::Compound::new(),
    }
}

/// `CustomData.set`: an empty compound removes the component. No default exists for `custom_data`,
/// so dropping the added entry is the whole removal.
fn store_custom_data(mut stack: ItemStack, merged: mc_nbt::Compound) -> ItemStack {
    if merged.is_empty() {
        if let Some(id) = component_id("custom_data") {
            stack.patch.added_mut().retain(|(i, _)| *i != id);
        }
    } else {
        set_component(&mut stack, "custom_data", DataComponent::Nbt(mc_nbt::Tag::Compound(merged)));
    }
    stack
}

/// `ToggleTooltips`: each component's tooltip line is hidden (`false`) or shown (`true`) in the
/// `TooltipDisplay` (`withHidden`).
fn toggle_tooltips(mut stack: ItemStack, toggles: &[(String, bool)]) -> ItemStack {
    let (split_lines, hide_tooltip, mut hidden) = match stack.patch.get(mc_data::components::TOOLTIP_DISPLAY) {
        Some(DataComponent::TooltipDisplay { split_lines, hide_tooltip, hidden_components }) => {
            (*split_lines, *hide_tooltip, hidden_components.clone())
        }
        _ => (true, false, Vec::new()),
    };
    for (name, shown) in toggles {
        let Some(id) = component_id(name) else {
            continue;
        };
        if *shown {
            hidden.retain(|h| *h != id);
        } else if !hidden.contains(&id) {
            hidden.push(id);
        }
    }
    set_component(
        &mut stack,
        "tooltip_display",
        DataComponent::TooltipDisplay { split_lines, hide_tooltip, hidden_components: hidden },
    );
    stack
}

/// The current `written_book_content`, or the vanilla `WrittenBookContent.EMPTY`.
fn written_book(stack: &ItemStack) -> WrittenBookContent {
    match stack.patch.get(mc_data::components::WRITTEN_BOOK_CONTENT) {
        Some(DataComponent::WrittenBookContent(b)) => b.clone(),
        _ => WrittenBookContent {
            title: Filterable { raw: String::new(), filtered: None },
            author: String::new(),
            generation: 0,
            pages: Vec::new(),
            resolved: false,
        },
    }
}

/// `SetBookCoverFunction`: the given title, author and generation; the pages stay.
fn set_book_cover(
    mut stack: ItemStack,
    title: &Option<(String, Option<String>)>,
    author: &Option<String>,
    generation: &Option<i32>,
) -> ItemStack {
    let mut book = written_book(&stack);
    if let Some((raw, filtered)) = title {
        book.title = Filterable { raw: raw.clone(), filtered: filtered.clone() };
    }
    if let Some(author) = author {
        book.author = author.clone();
    }
    if let Some(generation) = generation {
        book.generation = *generation;
    }
    set_component(&mut stack, "written_book_content", DataComponent::WrittenBookContent(book));
    stack
}

/// `SetWrittenBookPagesFunction`: the pages combined by the list operation (no size limit).
fn set_written_book_pages(mut stack: ItemStack, pages: &[mc_protocol::Text], op: ListOp) -> ItemStack {
    let mut book = written_book(&stack);
    let replacement: Vec<Filterable<mc_protocol::Text>> =
        pages.iter().map(|p| Filterable { raw: p.clone(), filtered: None }).collect();
    book.pages = op.apply(book.pages, &replacement, usize::MAX);
    set_component(&mut stack, "written_book_content", DataComponent::WrittenBookContent(book));
    stack
}

/// `SetWritableBookPagesFunction`: the pages combined by the list operation, at most 100.
fn set_writable_book_pages(mut stack: ItemStack, pages: &[String], op: ListOp) -> ItemStack {
    let current = match stack.patch.get(mc_data::components::WRITABLE_BOOK_CONTENT) {
        Some(DataComponent::WritableBookContent(b)) => b.pages.clone(),
        _ => Vec::new(),
    };
    let replacement: Vec<Filterable<String>> =
        pages.iter().map(|p| Filterable { raw: p.clone(), filtered: None }).collect();
    let pages = op.apply(current, &replacement, 100);
    set_component(&mut stack, "writable_book_content", DataComponent::WritableBookContent(WritableBookContent { pages }));
    stack
}

/// `SetLoreFunction`: the lore lines combined by the list operation, at most 256.
fn set_lore(mut stack: ItemStack, lore: &[mc_protocol::Text], op: ListOp) -> ItemStack {
    let current = match stack.patch.get(mc_data::components::LORE) {
        Some(DataComponent::Lore(lines)) => lines.clone(),
        _ => Vec::new(),
    };
    set_component(&mut stack, "lore", DataComponent::Lore(op.apply(current, lore, 256)));
    stack
}

/// `SetFireworksFunction`: the flight duration and/or the explosions list (at most 256).
fn set_fireworks(
    mut stack: ItemStack,
    explosions: &Option<(Vec<FireworkSpec>, ListOp)>,
    flight_duration: &Option<i32>,
) -> ItemStack {
    let mut fireworks = match stack.patch.get(mc_data::components::FIREWORKS) {
        Some(DataComponent::Fireworks(f)) => f.clone(),
        _ => Fireworks { flight_duration: 0, explosions: Vec::new() },
    };
    if let Some(duration) = flight_duration {
        fireworks.flight_duration = *duration;
    }
    if let Some((specs, op)) = explosions {
        let mapped: Vec<FireworkExplosion> = specs.iter().map(firework_explosion).collect();
        fireworks.explosions = op.apply(fireworks.explosions, &mapped, 256);
    }
    set_component(&mut stack, "fireworks", DataComponent::Fireworks(fireworks));
    stack
}

fn firework_explosion(spec: &FireworkSpec) -> FireworkExplosion {
    FireworkExplosion {
        shape: spec.shape,
        colors: spec.colors.clone(),
        fade_colors: spec.fade_colors.clone(),
        has_trail: spec.trail,
        has_twinkle: spec.twinkle,
    }
}

/// `SetFireworkExplosionFunction`: only the given fields change; the rest of the explosion stays.
fn set_firework_explosion(
    mut stack: ItemStack,
    shape: &Option<i32>,
    colors: &Option<Vec<i32>>,
    fade_colors: &Option<Vec<i32>>,
    trail: &Option<bool>,
    twinkle: &Option<bool>,
) -> ItemStack {
    let mut explosion = match stack.patch.get(mc_data::components::FIREWORK_EXPLOSION) {
        Some(DataComponent::FireworkExplosion(e)) => e.clone(),
        _ => FireworkExplosion {
            shape: 0,
            colors: Vec::new(),
            fade_colors: Vec::new(),
            has_trail: false,
            has_twinkle: false,
        },
    };
    if let Some(shape) = shape {
        explosion.shape = *shape;
    }
    if let Some(colors) = colors {
        explosion.colors = colors.clone();
    }
    if let Some(fade_colors) = fade_colors {
        explosion.fade_colors = fade_colors.clone();
    }
    if let Some(trail) = trail {
        explosion.has_trail = *trail;
    }
    if let Some(twinkle) = twinkle {
        explosion.has_twinkle = *twinkle;
    }
    set_component(&mut stack, "firework_explosion", DataComponent::FireworkExplosion(explosion));
    stack
}

/// `SetBannerPatternFunction`: the layers are appended to the banner's current ones, or replace them.
fn set_banner_patterns(mut stack: ItemStack, patterns: &[(i32, i32)], append: bool) -> ItemStack {
    let mut layers = match (append, stack.patch.get(mc_data::components::BANNER_PATTERNS)) {
        (true, Some(DataComponent::BannerPatterns(existing))) => existing.clone(),
        _ => Vec::new(),
    };
    layers.extend_from_slice(patterns);
    set_component(&mut stack, "banner_patterns", DataComponent::BannerPatterns(layers));
    stack
}

impl<'m, 'c, R: LootRng> Eval<'m, 'c, R> {
    /// `CopyNameFunction`: the source's custom name becomes the item's `custom_name`. A source
    /// with no name, or none supplied by the caller, keeps the stack.
    fn copy_name(&self, mut stack: ItemStack, source: NameSource) -> ItemStack {
        let name = match source {
            NameSource::Entity(role) => self.ctx.entity_components.and_then(|c| c(role, "minecraft:custom_name")),
            NameSource::BlockEntity => self.ctx.block_entity_components.and_then(|c| c("minecraft:custom_name")),
        };
        if let Some(DataComponent::Component(name)) = name {
            set_component(&mut stack, "custom_name", DataComponent::Component(name));
        }
        stack
    }

    /// `FillPlayerHeadFunction`: a `minecraft:player_head` takes the profile of `role`'s entity. The
    /// caller answers `minecraft:profile` only for players, so other entities keep the stack.
    fn fill_player_head(&self, mut stack: ItemStack, role: EntityRole) -> ItemStack {
        if stack.item.name() != "minecraft:player_head" {
            return stack;
        }
        let profile = self.ctx.entity_components.and_then(|c| c(role, "minecraft:profile"));
        if let Some(DataComponent::Profile(profile)) = profile {
            set_component(&mut stack, "profile", DataComponent::Profile(profile));
        }
        stack
    }
}

/// `SetContainerLootTableFunction.run`: `itemStack.set(CONTAINER_LOOT, SeededContainerLoot(name, seed))`.
fn set_container_loot_table(mut stack: ItemStack, table: &mc_protocol::Identifier, seed: i64) -> ItemStack {
    set_component(
        &mut stack,
        "container_loot",
        DataComponent::ContainerLoot { loot_table: table.clone(), seed },
    );
    stack
}

impl<'m, 'c, R: LootRng> Eval<'m, 'c, R> {
    /// `CopyCustomDataFunction.run`: the source NBT (`NbtProvider.get`) is copied into a copy of the
    /// custom data, operation by operation; the copy is made when the first operation matches. A
    /// missing source, or no matching operation, leaves the stack as it is.
    fn copy_custom_data(&self, stack: ItemStack, source: NbtSource, ops: &[CopyOp]) -> ItemStack {
        let source_tag = match source {
            NbtSource::Entity(role) => self.ctx.entity_components.and_then(|c| c(role, ENTITY_SAVE_NBT)),
            NbtSource::BlockEntity => self.ctx.block_entity_components.and_then(|c| c(ENTITY_SAVE_NBT)),
        };
        let Some(DataComponent::Nbt(source_tag)) = source_tag else {
            return stack;
        };
        let mut result: Option<mc_nbt::Tag> = None;
        for op in ops {
            // A source path that errors matches nothing (vanilla swallows the CommandSyntaxException).
            let Ok(found) = op.source.get(&source_tag) else {
                continue;
            };
            if found.is_empty() {
                continue;
            }
            let target = result.get_or_insert_with(|| mc_nbt::Tag::Compound(current_custom_data(&stack)));
            apply_copy(op, target, &found);
        }
        match result {
            Some(mc_nbt::Tag::Compound(merged)) => store_custom_data(stack, merged),
            _ => stack,
        }
    }
}

/// One operation's merge of its matched `sources` into `target` (`MergeStrategy.merge`). Path
/// errors are ignored, as vanilla's `CopyOperation.apply` ignores them.
fn apply_copy(op: &CopyOp, target: &mut mc_nbt::Tag, sources: &[mc_nbt::Tag]) {
    match op.merge {
        MergeStrategy::Replace => {
            if let Some(last) = sources.last() {
                let _ = op.target.set(target, last);
            }
        }
        MergeStrategy::Append => {
            let empty = mc_nbt::Tag::List(List::new());
            op.target.with_get_or_create(target, &empty, &mut |leaf: &mut mc_nbt::Tag| {
                if let mc_nbt::Tag::List(list) = leaf {
                    for s in sources {
                        list.0.push(s.clone());
                    }
                }
            });
        }
        MergeStrategy::Merge => {
            let empty = mc_nbt::Tag::Compound(Compound::new());
            op.target.with_get_or_create(target, &empty, &mut |leaf: &mut mc_nbt::Tag| {
                if let mc_nbt::Tag::Compound(c) = leaf {
                    for s in sources {
                        if let mc_nbt::Tag::Compound(sc) = s {
                            merge_compound(c, sc);
                        }
                    }
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------
// `set_contents` / `modify_contents` — `ContainerComponentManipulators`
// ---------------------------------------------------------------------------

/// `minecraft:container` / `minecraft:bundle_contents` / `minecraft:charged_projectiles`.
fn container_component_name(kind: ContainerKind) -> &'static str {
    match kind {
        ContainerKind::Container => "container",
        ContainerKind::BundleContents => "bundle_contents",
        ContainerKind::ChargedProjectiles => "charged_projectiles",
    }
}

/// `ItemStackTemplate.create` (`ItemStackTemplate`).
fn template_to_stack(t: &mc_protocol::item::ItemStackTemplate) -> ItemStack {
    ItemStack {
        item: Item(t.item.clamp(0, u16::MAX as i32) as u16),
        count: t.count,
        patch: t.patch.clone(),
    }
}

/// `ItemStackTemplate.fromNonEmptyStack` (`ItemStackTemplate`).
fn stack_template(stack: &ItemStack) -> mc_protocol::item::ItemStackTemplate {
    mc_protocol::item::ItemStackTemplate {
        item: stack.item.0 as i32,
        count: stack.count,
        patch: stack.patch.clone(),
    }
}

/// `ItemContainerContents.fromItems` (`ItemContainerContents`): a dense list of
/// `Option` slots up to the last non-empty stack.
fn container_from_items(items: &[ItemStack]) -> DataComponent {
    let Some(last) = items.iter().rposition(|s| !s.is_empty()) else {
        return DataComponent::ContainerContents(Vec::new());
    };
    DataComponent::ContainerContents(
        items[..=last]
            .iter()
            .map(|s| (!s.is_empty()).then(|| stack_template(s)))
            .collect(),
    )
}

/// `ChargedProjectiles.ofNonEmpty` (`ChargedProjectiles`): the non-empty stacks, capped
/// at 1024.
fn charged_projectiles_of_non_empty(items: &[ItemStack]) -> DataComponent {
    DataComponent::ItemStackTemplates(
        items.iter().filter(|s| !s.is_empty()).take(1024).map(stack_template).collect(),
    )
}

impl<'m, 'c, R: LootRng> Eval<'m, 'c, R> {
    /// `SetContainerContents.run` (`SetContainerContents`): expand the entries into
    /// `contents`, each through `createStackSplitter`, then `component.setContents(itemStack, …)`.
    fn set_contents<'e>(&mut self, mut stack: ItemStack, kind: ContainerKind, entries: &'e [Entry]) -> ItemStack {
        if stack.is_empty() {
            return stack;
        }
        let mut produced: Vec<ItemStack> = Vec::new();
        let mut leaves: smallvec::SmallVec<[Leaf<'e>; 4]> = smallvec::SmallVec::new();
        for entry in entries {
            self.expand(entry, &mut leaves);
        }
        // `entry.createItemStack(LootTable.createStackSplitter(level, contents::add), context)`:
        // every expanded leaf produces its stacks (leaf functions only — no pool pipeline).
        for leaf in &leaves {
            self.create_into(leaf, &mut produced);
        }
        set_container_component(&mut stack, kind, &produced, self.ctx);
        stack
    }

    /// `ModifyContainerContents.run` (`ModifyContainerContents`): every non-empty stack
    /// of the component goes through `modifier`, then keeps at most its own max stack size.
    fn modify_contents(&mut self, mut stack: ItemStack, kind: ContainerKind, modifier: &LootFunction) -> ItemStack {
        if stack.is_empty() {
            return stack;
        }
        let name = container_component_name(kind);
        let Some(current) = stack.patch.get_named(name).cloned() else {
            return stack; // `itemStack.get(type)` is null: nothing to modify.
        };
        let items = container_items(&current);
        let modified: Vec<ItemStack> = items
            .into_iter()
            .map(|s| {
                if s.is_empty() {
                    return s;
                }
                let mut out = self.apply_function(modifier, s);
                let max = out.item.max_stack_size() as i32;
                out.count = out.count.min(max);
                out
            })
            .collect();
        set_container_component(&mut stack, kind, &modified, self.ctx);
        stack
    }
}

/// The stacks a container component holds, as vanilla's `getContents` streams them:
/// `ItemContainerContents.allItemsCopyStream` keeps the `None` holes
/// (`ItemContainerContents`), the other two carry no holes.
fn container_items(c: &DataComponent) -> Vec<ItemStack> {
    match c {
        DataComponent::ContainerContents(slots) => slots
            .iter()
            .map(|t| t.as_ref().map(template_to_stack).unwrap_or(EMPTY_STACK))
            .collect(),
        DataComponent::ItemStackTemplates(templates) => templates.iter().map(template_to_stack).collect(),
        _ => Vec::new(),
    }
}

/// `ContainerComponentManipulators.<KIND>.setContents(itemStack, newContents)`: the component takes
/// the produced stacks, by its own reshaping rule; an empty result removes the component when it
/// equals the item's default (`BundleContents.EMPTY`).
fn set_container_component(
    stack: &mut ItemStack,
    kind: ContainerKind,
    items: &[ItemStack],
    ctx: &LootContext<'_>,
) {
    match kind {
        ContainerKind::Container => {
            set_component(stack, "container", container_from_items(items));
        }
        ContainerKind::ChargedProjectiles => {
            set_component(stack, "charged_projectiles", charged_projectiles_of_non_empty(items));
        }
        ContainerKind::BundleContents => match ctx.bundle_set_contents {
            Some(set) => *stack = set(stack, items),
            None => {}
        },
    }
}
