//! `minecraft:block_transformer` (26.3): the axe/shovel/hoe "what does this
//! block turn into" tables, which used to be hard-coded maps in `AxeItem`,
//! `ShovelItem` and `HoeItem` — all three classes are gone in 26.3
//!
//! One registry entry is a list of transform steps; each step holds a
//! `BlockStateProvider` (the target state), an optional sound, particle,
//! disallowed faces, an optional `block_interact` loot table with a drop
//! strategy, and the tool wear per use.
//!
//! Loaded at runtime from `<data-dir>/data/block_transformer/{axe,hoe,shovel}.json`
//! (extracted locally by `beichen-vanilla-extract`).
//!
//! Only the provider kinds vanilla's own transformer data uses are modelled:
//! `minecraft:rule_based` (with `simple` / `copy_properties` targets) and
//! `minecraft:simple`; the predicate kinds are `matching_blocks`,
//! `matching_block_tag`, `all_of`, `any_of` and `not`
//! A file that uses anything else fails to
//! decode instead of guessing.

use std::sync::LazyLock;

use mc_nbt::snbt;
use serde_json::Value;

/// One `minecraft:block_transformer` registry entry
/// the ordered transform steps.
#[derive(Clone, Debug)]
pub struct BlockTransformer {
    pub transforms: Vec<BlockTransformData>,
}

/// `BlockTransformer.BlockTransformData`.
#[derive(Clone, Debug)]
pub struct BlockTransformData {
    /// `block_state_provider` — the state the click turns the block into.
    pub provider: StateProvider,
    /// `sound` (default `SoundEvents.EMPTY`).
    pub sound: String,
    /// `particle` (`TransformParticle`, default `none`).
    pub particle: TransformParticle,
    /// `disallowed_faces` (default empty): a click on one of these faces is
    /// skipped for this step.
    pub disallowed_faces: Vec<u8>,
    /// `loot` — the `block_interact` table the transform rolls
    pub loot: Option<String>,
    /// `drop_strategy` (`DropStrategy`, default `from_middle`).
    pub drop_strategy: DropStrategy,
    /// `update_from_neighbors` (default true): run
    /// `Block.updateFromNeighbourShapes` on the new state
    pub update_from_neighbors: bool,
    /// `transform_type` (`TransformType`, default `single_block`).
    pub transform_type: TransformType,
    /// `consume_on_use` (default true): whether a stackable click consumes one
    pub consume_on_use: bool,
    /// `item_damage_per_use` (default 0 on the codec, 1 through the builder):
    /// the durability a non-stackable click takes.
    pub item_damage_per_use: i32,
}

/// `BlockTransformer.TransformParticle`: the
/// level event sent at the transformed cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformParticle {
    None,
    Scrape,
    WaxOn,
    WaxOff,
}

impl TransformParticle {
    /// `TransformParticle.getLevelEvent()` — 0 for `none` (never sent).
    pub fn level_event(self) -> i32 {
        match self {
            TransformParticle::None => 0,
            TransformParticle::Scrape => 3005,
            TransformParticle::WaxOn => 3003,
            TransformParticle::WaxOff => 3004,
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name.strip_prefix("minecraft:").unwrap_or(name) {
            "none" => TransformParticle::None,
            "scrape" => TransformParticle::Scrape,
            "wax_on" => TransformParticle::WaxOn,
            "wax_off" => TransformParticle::WaxOff,
            _ => return None,
        })
    }
}

/// `BlockTransformer.DropStrategy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropStrategy {
    /// `Block.popResourceFromFace` at the clicked face.
    ClickedFace,
    /// `Block.popResource` at the block center.
    FromMiddle,
}

impl DropStrategy {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.strip_prefix("minecraft:").unwrap_or(name) {
            "clicked_face" => DropStrategy::ClickedFace,
            "from_middle" => DropStrategy::FromMiddle,
            _ => return None,
        })
    }
}

/// `BlockTransformer.TransformType`: whether
/// a `type=left|right` copper chest also fires the neighbour event pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformType {
    SingleBlock,
    CopperChest,
}

impl TransformType {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.strip_prefix("minecraft:").unwrap_or(name) {
            "single_block" => TransformType::SingleBlock,
            "copper_chest" => TransformType::CopperChest,
            _ => return None,
        })
    }
}

/// `BlockStateProvider` reduced to the variants the
/// vanilla transformer data uses: a rule list (`rule_based`), one fixed state
/// (`simple`) or a state with the clicked block's properties copied onto it
/// (`copy_properties`).
#[derive(Clone, Debug)]
pub enum StateProvider {
    /// `SimpleStateProvider` — a fixed block id plus property overrides.
    Simple { block: String, props: Vec<(String, String)> },
    /// `CopyPropertiesProvider`: the
    /// source state with `withPropertiesOf(clickedState)` applied.
    CopyProperties { block: String, props: Vec<(String, String)> },
    /// `RuleBasedStateProvider`.
    RuleBased { rules: Vec<Rule>, fallback: Option<Box<StateProvider>> },
}

/// `RuleBasedStateProvider.Rule`.
#[derive(Clone, Debug)]
pub struct Rule {
    pub if_true: BlockPredicate,
    pub then: StateProvider,
}

/// The `BlockPredicate` kinds the transformer data uses
#[derive(Clone, Debug)]
pub enum BlockPredicate {
    /// `MatchingBlocksPredicate`.
    MatchingBlocks { offset: [i32; 3], blocks: Vec<String> },
    /// `MatchingBlockTagPredicate`.
    MatchingBlockTag { offset: [i32; 3], tag: String },
    /// `AllOfPredicate`.
    AllOf(Vec<BlockPredicate>),
    /// `AnyOfPredicate`.
    AnyOf(Vec<BlockPredicate>),
    /// `NotPredicate`.
    Not(Box<BlockPredicate>),
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

type P<T> = Result<T, String>;

/// Parse one `block_transformer/*.json` document
/// (`BlockTransformer.DIRECT_CODEC`,: a list of 1
/// to 200 transform steps).
pub fn parse_transformer(v: &Value) -> P<BlockTransformer> {
    let list = v.as_array().ok_or("block_transformer: not a list")?;
    if list.is_empty() || list.len() > 200 {
        return Err(format!("block_transformer: {} steps, want 1..=200", list.len()));
    }
    let mut transforms = Vec::with_capacity(list.len());
    for step in list {
        transforms.push(parse_transform_data(step)?);
    }
    Ok(BlockTransformer { transforms })
}

/// `BlockTransformer.BlockTransformData.CODEC`.
fn parse_transform_data(v: &Value) -> P<BlockTransformData> {
    let o = v.as_object().ok_or("transform data: not an object")?;
    let provider = parse_provider(o.get("block_state_provider").ok_or("missing `block_state_provider`")?)?;
    let sound = match o.get("sound") {
        None | Some(Value::Null) => "minecraft:empty".to_string(),
        Some(s) => s.as_str().ok_or("`sound` not a string")?.to_string(),
    };
    let particle = match o.get("particle") {
        None | Some(Value::Null) => TransformParticle::None,
        Some(p) => {
            let name = p.as_str().ok_or("`particle` not a string")?;
            TransformParticle::parse(name).ok_or_else(|| format!("unknown particle `{name}`"))?
        }
    };
    let mut disallowed_faces = Vec::new();
    if let Some(faces) = o.get("disallowed_faces") {
        for f in faces.as_array().ok_or("`disallowed_faces` not a list")? {
            let name = f.as_str().ok_or("face not a string")?;
            disallowed_faces.push(face_ordinal(name).ok_or_else(|| format!("unknown face `{name}`"))?);
        }
    }
    let loot = match o.get("loot") {
        None | Some(Value::Null) => None,
        Some(l) => Some(l.as_str().ok_or("`loot` not a string")?.to_string()),
    };
    let drop_strategy = match o.get("drop_strategy") {
        None | Some(Value::Null) => DropStrategy::FromMiddle,
        Some(d) => {
            let name = d.as_str().ok_or("`drop_strategy` not a string")?;
            DropStrategy::parse(name).ok_or_else(|| format!("unknown drop_strategy `{name}`"))?
        }
    };
    let update_from_neighbors = match o.get("update_from_neighbors") {
        None | Some(Value::Null) => true,
        Some(b) => b.as_bool().ok_or("`update_from_neighbors` not a bool")?,
    };
    let transform_type = match o.get("transform_type") {
        None | Some(Value::Null) => TransformType::SingleBlock,
        Some(t) => {
            let name = t.as_str().ok_or("`transform_type` not a string")?;
            TransformType::parse(name).ok_or_else(|| format!("unknown transform_type `{name}`"))?
        }
    };
    let consume_on_use = match o.get("consume_on_use") {
        None | Some(Value::Null) => true,
        Some(b) => b.as_bool().ok_or("`consume_on_use` not a bool")?,
    };
    let item_damage_per_use = match o.get("item_damage_per_use") {
        None | Some(Value::Null) => 0,
        Some(n) => {
            let d = n.as_i64().ok_or("`item_damage_per_use` not an int")?;
            if !(0..=i32::MAX as i64).contains(&d) {
                return Err(format!("`item_damage_per_use` {d} out of range"));
            }
            d as i32
        }
    };
    Ok(BlockTransformData {
        provider,
        sound,
        particle,
        disallowed_faces,
        loot,
        drop_strategy,
        update_from_neighbors,
        transform_type,
        consume_on_use,
        item_damage_per_use,
    })
}

/// `BlockStateProvider.TYPED_CODEC` dispatch,
/// plus the `STATE_OR_PROVIDER_CODEC` shorthand a bare state object uses
fn parse_provider(v: &Value) -> P<StateProvider> {
    let o = v.as_object().ok_or("state provider: not an object")?;
    match o.get("type").and_then(Value::as_str) {
        None => simple_state(o),
        Some(ty) => match ty.strip_prefix("minecraft:").unwrap_or(ty) {
            "rule_based" => {
                let mut rules = Vec::new();
                for r in o.get("rules").and_then(Value::as_array).ok_or("rule_based: missing `rules`")? {
                    let ro = r.as_object().ok_or("rule: not an object")?;
                    rules.push(Rule {
                        if_true: parse_predicate(ro.get("if_true").ok_or("rule: missing `if_true`")?)?,
                        then: parse_provider(ro.get("then").ok_or("rule: missing `then`")?)?,
                    });
                }
                let fallback = match o.get("fallback") {
                    None | Some(Value::Null) => None,
                    Some(f) => Some(Box::new(parse_provider(f)?)),
                };
                Ok(StateProvider::RuleBased { rules, fallback })
            }
            "copy_properties" => {
                let source = parse_state_or_provider(o.get("source").ok_or("copy_properties: missing `source`")?)?;
                match source {
                    StateProvider::Simple { block, props } => Ok(StateProvider::CopyProperties { block, props }),
                    _ => Err("copy_properties: `source` must be a plain state".into()),
                }
            }
            "simple" => simple_state(o),
            other => Err(format!("unsupported block_state_provider type `{other}`")),
        },
    }
}

/// A `{"id": …, "properties": {…}}` state (`BlockState.FULL_CODEC`), with the
/// block and property names checked against the registry tables so a typo in a
/// datapack fails at load, as vanilla's registry resolve would.
fn simple_state(o: &serde_json::Map<String, Value>) -> P<StateProvider> {
    let id = o.get("id").and_then(Value::as_str).ok_or("state: missing `id`")?;
    let block = crate::block::Block::from_name(id).ok_or_else(|| format!("unknown block `{id}`"))?;
    let mut props = Vec::new();
    if let Some(p) = o.get("properties") {
        let po = p.as_object().ok_or("state: `properties` not an object")?;
        let rec = block.record();
        for (k, val) in po {
            let v = val.as_str().ok_or("state property not a string")?;
            if !rec.property_keys.iter().any(|key| *key == k.as_str()) {
                return Err(format!("block `{id}` has no property `{k}`"));
            }
            if !rec
                .property_keys
                .iter()
                .position(|key| *key == k.as_str())
                .is_some_and(|i| rec.property_values[i].iter().any(|pv| *pv == v))
            {
                return Err(format!("block `{id}` property `{k}` has no value `{v}`"));
            }
            props.push((k.clone(), v.to_string()));
        }
        props.sort_by(|a, b| a.0.cmp(&b.0));
    }
    Ok(StateProvider::Simple { block: block.name().to_string(), props })
}

/// A `copy_properties.source` is `BlockStateProvider.CODEC`, i.e. a bare state
/// or a nested provider; only the bare form is used by vanilla.
fn parse_state_or_provider(v: &Value) -> P<StateProvider> {
    let o = v.as_object().ok_or("source: not an object")?;
    if o.contains_key("type") {
        return Err("source: nested provider".into());
    }
    simple_state(o)
}

/// `BlockPredicate.CODEC` dispatch.
fn parse_predicate(v: &Value) -> P<BlockPredicate> {
    let o = v.as_object().ok_or("block predicate: not an object")?;
    let ty = o.get("type").and_then(Value::as_str).ok_or("block predicate: missing `type`")?;
    // `StateTestingPredicate.stateTestingCodec`.
    let offset = match o.get("offset") {
        None | Some(Value::Null) => [0, 0, 0],
        Some(off) => {
            let a = off.as_array().ok_or("predicate: `offset` not a list")?;
            if a.len() != 3 {
                return Err("predicate: `offset` needs three components".into());
            }
            let mut out = [0i32; 3];
            for (i, e) in a.iter().enumerate() {
                out[i] = e.as_i64().ok_or("predicate: offset component not an int")? as i32;
            }
            out
        }
    };
    let short = ty.strip_prefix("minecraft:").unwrap_or(ty);
    match short {
        "matching_blocks" => {
            // `RegistryCodecs.holderSet(BLOCK)` — one id or a list.
            let mut blocks = Vec::new();
            match o.get("blocks").ok_or("matching_blocks: missing `blocks`")? {
                Value::String(s) => blocks.push(block_name(s)?),
                Value::Array(a) => {
                    for e in a {
                        blocks.push(block_name(e.as_str().ok_or("blocks entry not a string")?)?);
                    }
                }
                _ => return Err("matching_blocks: `blocks` not a string/list".into()),
            }
            Ok(BlockPredicate::MatchingBlocks { offset, blocks })
        }
        "matching_block_tag" => {
            let tag = o.get("tag").and_then(Value::as_str).ok_or("matching_block_tag: missing `tag`")?;
            // `TagKey.codec` normalizes a bare path to `minecraft:<path>`.
            let full = if tag.contains(':') { tag.to_string() } else { format!("minecraft:{tag}") };
            if crate::tags::sorted("minecraft:block", &full).is_none() {
                return Err(format!("unknown block tag `{full}`"));
            }
            Ok(BlockPredicate::MatchingBlockTag { offset, tag: full })
        }
        "all_of" | "any_of" => {
            let list = o
                .get("predicates")
                .and_then(Value::as_array)
                .ok_or("all_of/any_of: missing `predicates`")?;
            let mut out = Vec::with_capacity(list.len());
            for p in list {
                out.push(parse_predicate(p)?);
            }
            Ok(if short == "all_of" { BlockPredicate::AllOf(out) } else { BlockPredicate::AnyOf(out) })
        }
        "not" => Ok(BlockPredicate::Not(Box::new(parse_predicate(
            o.get("predicate").ok_or("not: missing `predicate`")?,
        )?))),
        other => Err(format!("unsupported block predicate `{other}`")),
    }
}

fn block_name(s: &str) -> P<String> {
    crate::block::Block::from_name(s)
        .map(|b| b.name().to_string())
        .ok_or_else(|| format!("unknown block `{s}`"))
}

/// `Direction.CODEC` name → our `u8` ordinal (`beichen_world::blocks::dir` order:
/// 0=down 1=up 2=north 3=south 4=west 5=east).
pub fn face_ordinal(name: &str) -> Option<u8> {
    Some(match name.strip_prefix("minecraft:").unwrap_or(name) {
        "down" => 0,
        "up" => 1,
        "north" => 2,
        "south" => 3,
        "west" => 4,
        "east" => 5,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// The three vanilla entries.
pub const AXE: &str = "minecraft:axe";
pub const HOE: &str = "minecraft:hoe";
pub const SHOVEL: &str = "minecraft:shovel";

/// Every `minecraft:block_transformer` entry, parsed once on first use
/// (`RegistryDataLoader` loads them at boot in vanilla; the port parses lazily).
static REGISTRY: LazyLock<Vec<(String, BlockTransformer)>> = LazyLock::new(|| {
    let mut out = Vec::new();
    for (name, json) in crate::blob::store().block_transformer_json.iter() {
        let v: Value = serde_json::from_str(json)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let t = parse_transformer(&v).unwrap_or_else(|e| panic!("{name}: {e}"));
        out.push(((*name).to_string(), t));
    }
    out
});

/// The parsed entry for a registry name (`minecraft:axe` / `axe`).
pub fn get(name: &str) -> Option<&'static BlockTransformer> {
    let full = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
    REGISTRY.iter().find(|(n, _)| *n == full).map(|(_, t)| t)
}

/// Every parsed entry as `(name, transformer)`, in registry order.
pub fn all() -> &'static [(String, BlockTransformer)] {
    &REGISTRY
}

/// Registry names in registry order (`minecraft:axe`, `minecraft:hoe`,
/// `minecraft:shovel` — the `synced_registries.json` order).
pub fn names() -> impl Iterator<Item = &'static str> {
    REGISTRY.iter().map(|(n, _)| n.as_str())
}

/// The `BlockTransformer` an item's `minecraft:block_transformer` component
/// names (`Item.useOn`): read from the item's default
/// component patch. `None` = the item has no transformer, so `useOn` is
/// `InteractionResult.PASS`.
pub fn of_item(item: crate::item::Item) -> Option<&'static BlockTransformer> {
    let snbt = item.components_snbt()?;
    let Ok(mc_nbt::Tag::Compound(c)) = snbt::parse(snbt) else { return None };
    let name = c.get_str("minecraft:block_transformer")?;
    get(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four vanilla 26.4 entries decode (`axe`, `hoe`, `honeycomb`, `shovel`).
    #[test]
    fn vanilla_entries_decode() {
        assert_eq!(all().len(), 4, "four block_transformer entries");
        let names: Vec<&str> = all().iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec!["minecraft:axe", "minecraft:hoe", "minecraft:honeycomb", "minecraft:shovel"],
            "entry order"
        );
        for (name, t) in all() {
            assert!(!t.transforms.is_empty(), "{name} should have transforms");
        }
    }

    /// `Item.useOn` resolves the component for every tool the generated items
    /// table gives one.
    #[test]
    fn tools_resolve_their_transformer() {
        let mut seen = std::collections::BTreeSet::new();
        for id in 0..crate::item::Item::count() {
            let item = crate::item::Item(id as u16);
            if let Some(t) = of_item(item) {
                assert!(!t.transforms.is_empty(), "{} has an empty transformer", item.name());
                let key = if std::ptr::eq(t, get(AXE).unwrap()) {
                    AXE
                } else if std::ptr::eq(t, get(HOE).unwrap()) {
                    HOE
                } else if std::ptr::eq(t, get(SHOVEL).unwrap()) {
                    SHOVEL
                } else {
                    panic!("{} resolved to an unknown transformer", item.name())
                };
                seen.insert(key);
            }
        }
        assert_eq!(seen.len(), 3, "every transformer is attached to some item: {seen:?}");
    }

    /// The hoe entry's second step is the rooted-dirt one: loot outside the
    /// block, `clicked_face` drops.
    #[test]
    fn hoe_rooted_dirt_step_is_the_loot_one() {
        let hoe = get(HOE).expect("hoe");
        let rooted = hoe
            .transforms
            .iter()
            .find(|t| t.loot.is_some())
            .expect("one step carries a loot table");
        assert_eq!(rooted.loot.as_deref(), Some("minecraft:till/rooted_dirt"));
        assert_eq!(rooted.drop_strategy, DropStrategy::ClickedFace);
        assert!(rooted.disallowed_faces.is_empty(), "rooted dirt works from any face");
        match &rooted.provider {
            StateProvider::RuleBased { rules, .. } => {
                assert_eq!(rules.len(), 1);
                assert!(matches!(&rules[0].if_true, BlockPredicate::MatchingBlocks { blocks, .. }
                    if blocks == &vec!["minecraft:rooted_dirt".to_string()]));
            }
            other => panic!("rooted dirt provider {other:?}"),
        }
    }

    /// The shovel entry is one `all_of(tag, offset-air)` rule into `dirt_path`,
    /// down-face disallowed.
    #[test]
    fn shovel_entry_matches_vanilla() {
        let shovel = get(SHOVEL).expect("shovel");
        assert_eq!(shovel.transforms.len(), 1);
        let step = &shovel.transforms[0];
        assert_eq!(step.disallowed_faces, vec![0], "down");
        assert_eq!(step.sound, "minecraft:item.shovel.flatten");
        assert_eq!(step.item_damage_per_use, 1);
        assert_eq!(step.particle, TransformParticle::None);
    }

    /// The axe entry's scrape/wax-off steps carry the particles that produce
    /// level events 3005/3004.
    #[test]
    fn axe_entry_has_scrape_and_wax_off_particles() {
        let axe = get(AXE).expect("axe");
        assert!(axe.transforms.iter().any(|t| t.particle == TransformParticle::Scrape && t.sound == "minecraft:item.axe.scrape"));
        assert!(axe.transforms.iter().any(|t| t.particle == TransformParticle::WaxOff && t.sound == "minecraft:item.axe.wax_off"));
        assert!(axe.transforms.iter().any(|t| t.sound == "minecraft:item.axe.strip"));
        // The copper-chest steps are the ones that walk to the neighbour half.
        let chests: Vec<&BlockTransformData> = axe
            .transforms
            .iter()
            .filter(|t| t.transform_type == TransformType::CopperChest)
            .collect();
        assert_eq!(chests.len(), 2, "one scrape step and one wax-off step");
        assert!(chests.iter().all(|t| !t.update_from_neighbors));
    }
}
