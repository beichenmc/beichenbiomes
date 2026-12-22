//! `ItemPredicate` (advancements/predicates/ItemPredicate) and the data-component predicates
//! with fields of 26.3 (`core/component/predicates/* Java`), plus the collection predicates
//! they are built from (`advancements/predicates/Collection{,Contents,Counts}Predicate`).
//!
//! Matching lives in `eval::predicates`. Each predicate type here is one codec: its JSON field
//! names, defaults and validation follow the vanilla `CODEC` of the matching class.

use mc_nbt::Tag;
use mc_protocol::item::DataComponent;
use mc_protocol::text::Text;
use serde_json::Value;

use super::{
    err, ns, opt_list, opt_str, parse_enchantment_preds, parse_f64_bounds, parse_int_bounds, parse_item_set,
    Bounds, EnchantmentSubPredicate, ItemSet, ParseError, P,
};

/// `ItemPredicate` (advancements/predicates/ItemPredicate): `items`, `count` and the
/// `DataComponentMatchers` (`components` exact map plus the partial `predicates`).
#[derive(Debug, Clone)]
pub struct ItemPredicate {
    /// `items` — optional holder-set (`ItemPredicate.items`).
    pub items: Option<ItemSet>,
    /// `count` — `MinMaxBounds.Ints` (bounds on the stack count).
    pub count: Bounds<i32>,
    /// `components` — `DataComponentMatchers.exact` (`DataComponentMatchers`): `(name, value)`,
    /// each an exact `DataComponent` equality on the stack's effective component.
    pub components: Vec<(String, DataComponent)>,
    /// `predicates` — `DataComponentMatchers.partial` (`DataComponentMatchers`): every entry
    /// must match the stack's components (`DataComponentMatchers.test`).
    pub predicates: Vec<ComponentPredicate>,
}

/// `CollectionPredicate<T, P>` (`advancements/predicates/CollectionPredicate`): the
/// `contains`, `count` and `size` fields. An absent field is always true, and an empty `contains`
/// or `count` list is true (`CollectionContentsPredicate.Zero`, `CollectionCountsPredicate.Zero`).
#[derive(Debug, Clone)]
pub struct CollectionPredicate<P> {
    /// `contains`: every predicate matches at least one element (`CollectionContentsPredicate`,
    /// `Single` and `Multiple` both reduce to this, `CollectionContentsPredicate`).
    pub contains: Vec<P>,
    /// `count`: for each entry, the number of elements its predicate matches lies in its bounds
    /// (`CollectionCountsPredicate.Entry.test`, `CollectionCountsPredicate`).
    pub counts: Vec<(P, Bounds<i32>)>,
    /// `size`: the element count lies in the bounds (`CollectionPredicate`).
    pub size: Option<Bounds<i32>>,
}

/// One data-component predicate (`DataComponentPredicate`). A bare component name (`AnyValueType`,
/// `DataComponentPredicate`) is `Present`, whatever its value.
#[derive(Debug, Clone)]
pub enum ComponentPredicate {
    /// `AnyValue`: the component is present on the stack (`AnyValue`).
    Present(String),
    /// `DamagePredicate` (`DamagePredicate`): `durability` is `maxDamage - damage`.
    Damage { durability: Bounds<i32>, damage: Bounds<i32> },
    /// `EnchantmentsPredicate.Enchantments` (`EnchantmentsPredicate`): every entry must hold.
    Enchantments(Vec<EnchantmentSubPredicate>),
    /// `EnchantmentsPredicate.StoredEnchantments`.
    StoredEnchantments(Vec<EnchantmentSubPredicate>),
    /// `PotionsPredicate` (`PotionsPredicate`) without `effects`: the potion id must be
    /// in `potions` (a stack with no potion never matches a present `potions` set).
    Potions { potions: Option<ItemSet> },
    /// `CustomDataPredicate` (`CustomDataPredicate`): `NbtPredicate.matches` over the
    /// `custom_data` compound (`NbtPredicate`), a subset comparison.
    CustomData(Tag),
    /// `ContainerPredicate` (`ContainerPredicate`): tested on the non-empty stacks.
    Container(Option<CollectionPredicate<ItemPredicate>>),
    /// `BundlePredicate` (`BundlePredicate`): tested on every stack the bundle holds.
    BundleContents(Option<CollectionPredicate<ItemPredicate>>),
    /// `FireworkExplosionPredicate` (`FireworkExplosionPredicate`).
    FireworkExplosion(FireworkPredicate),
    /// `FireworksPredicate` (`FireworksPredicate`).
    Fireworks {
        explosions: Option<CollectionPredicate<FireworkPredicate>>,
        flight_duration: Bounds<i32>,
    },
    /// `WritableBookPredicate` (`WritableBookPredicate`): each page's raw text.
    WritableBook(Option<CollectionPredicate<String>>),
    /// `WrittenBookPredicate` (`WrittenBookPredicate`).
    WrittenBook {
        pages: Option<CollectionPredicate<Text>>,
        author: Option<String>,
        title: Option<String>,
        generation: Bounds<i32>,
        resolved: Option<bool>,
    },
    /// `AttributeModifiersPredicate` (`AttributeModifiersPredicate`).
    AttributeModifiers(Option<CollectionPredicate<AttributeModifierPredicate>>),
    /// `TrimPredicate` (`TrimPredicate`): `material` and `pattern` holder sets.
    Trim { material: Option<ItemSet>, pattern: Option<ItemSet> },
    /// `JukeboxPlayablePredicate` (`JukeboxPlayablePredicate`): `song` holder set.
    JukeboxPlayable(Option<ItemSet>),
    /// `VillagerTypePredicate` (`VillagerTypePredicate`): the `villager/variant` holder set.
    VillagerVariant(ItemSet),
}

/// `FireworkExplosionPredicate.FireworkPredicate` (`FireworkExplosionPredicate`).
#[derive(Debug, Clone)]
pub struct FireworkPredicate {
    /// `shape`: the `FireworkExplosion.Shape` id (`small_ball`=0 … `burst`=4).
    pub shape: Option<i32>,
    /// `has_twinkle`.
    pub twinkle: Option<bool>,
    /// `has_trail`.
    pub trail: Option<bool>,
}

/// `AttributeModifiersPredicate.EntryPredicate` (`AttributeModifiersPredicate`).
#[derive(Debug, Clone)]
pub struct AttributeModifierPredicate {
    /// `attribute`: holder set over the `minecraft:attribute` registry.
    pub attribute: Option<ItemSet>,
    /// `id`: the modifier's `Identifier`, namespaced.
    pub id: Option<String>,
    /// `amount`: `MinMaxBounds.Doubles`.
    pub amount: Bounds<f64>,
    /// `operation`: `AttributeModifier.Operation` id (`add_value`=0, `add_multiplied_base`=1, `add_multiplied_total`=2).
    pub operation: Option<i32>,
    /// `slot`: `EquipmentSlotGroup` id (`EquipmentSlotGroup::to_id`).
    pub slot: Option<i32>,
}

/// `ItemPredicate.CODEC` (`ItemPredicate`). Unknown keys in `predicates` are errors,
/// as an unknown data-component type is in vanilla.
pub fn parse_item_predicate(v: &Value) -> P<ItemPredicate> {
    let obj = v.as_object().ok_or_else(|| ParseError("item predicate not an object".into()))?;
    let items = match obj.get("items") {
        None | Some(Value::Null) => None,
        Some(i) => Some(parse_item_set(i)?),
    };
    let count = match obj.get("count") {
        None | Some(Value::Null) => Bounds::any(),
        Some(c) => parse_int_bounds(c)?,
    };
    // `DataComponentMatchers.CODEC` (`DataComponentMatchers`): `components` is the
    // exact-match map, `predicates` the partial one.
    let mut components = Vec::new();
    if let Some(exact) = obj.get("components") {
        let m = exact.as_object().ok_or_else(|| ParseError("`components` not an object".into()))?;
        for (ck, cv) in m {
            components.push((ns(ck), super::parse_component_value(ck, cv)?));
        }
    }
    let mut predicates = Vec::new();
    if let Some(partial) = obj.get("predicates") {
        let m = partial.as_object().ok_or_else(|| ParseError("`predicates` not an object".into()))?;
        for (k, pv) in m {
            predicates.push(parse_component_predicate(k, pv)?);
        }
    }
    Ok(ItemPredicate { items, count, components, predicates })
}

/// `DataComponentPredicate.Type.CODEC` dispatch (`DataComponentPredicate`) for one
/// `predicates` entry: a predicate type (`DataComponentPredicates`, 26.3) parses its own codec, a
/// data-component type name is a presence check (`AnyValueType`), anything else is unknown.
fn parse_component_predicate(key: &str, v: &Value) -> P<ComponentPredicate> {
    let name = ns(key);
    let short = name.strip_prefix("minecraft:").unwrap_or(&name);
    Ok(match short {
        "damage" => {
            let o = fields(v, "damage")?;
            ComponentPredicate::Damage {
                durability: field_bounds(o, "durability")?,
                damage: field_bounds(o, "damage")?,
            }
        }
        "enchantments" => ComponentPredicate::Enchantments(parse_enchantment_preds(v)?),
        "stored_enchantments" => ComponentPredicate::StoredEnchantments(parse_enchantment_preds(v)?),
        "potion_contents" => {
            let o = fields(v, "potion_contents")?;
            if o.contains_key("effects") {
                return err("`potion_contents` `effects` predicate needs the potion effect table, which is not embedded");
            }
            let potions = match o.get("potions") {
                None | Some(Value::Null) => None,
                Some(p) => Some(parse_item_set(p)?),
            };
            ComponentPredicate::Potions { potions }
        }
        "custom_data" => match mc_nbt::json_to_nbt(v) {
            tag @ Tag::Compound(_) => ComponentPredicate::CustomData(tag),
            _ => return err("`custom_data` predicate is not a compound"),
        },
        "container" => {
            let o = fields(v, "container")?;
            ComponentPredicate::Container(opt_collection(o, "items", parse_item_predicate)?)
        }
        "bundle_contents" => {
            let o = fields(v, "bundle_contents")?;
            ComponentPredicate::BundleContents(opt_collection(o, "items", parse_item_predicate)?)
        }
        "firework_explosion" => ComponentPredicate::FireworkExplosion(parse_firework(v)?),
        "fireworks" => {
            let o = fields(v, "fireworks")?;
            ComponentPredicate::Fireworks {
                explosions: opt_collection(o, "explosions", parse_firework)?,
                flight_duration: field_bounds(o, "flight_duration")?,
            }
        }
        "writable_book_content" => {
            let o = fields(v, "writable_book_content")?;
            ComponentPredicate::WritableBook(opt_collection(o, "pages", |p| {
                p.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ParseError("writable book page predicate is not a string".into()))
            })?)
        }
        "written_book_content" => {
            let o = fields(v, "written_book_content")?;
            ComponentPredicate::WrittenBook {
                pages: opt_collection(o, "pages", |p| {
                    // `ComponentSerialization.CODEC` (the page's component JSON).
                    Text::from_nbt(&mc_nbt::json_to_nbt(p))
                        .map_err(|_| ParseError("written book page predicate is not a text component".into()))
                })?,
                author: opt_str(v, "author")?.map(str::to_owned),
                title: opt_str(v, "title")?.map(str::to_owned),
                generation: field_bounds(o, "generation")?,
                resolved: opt_bool(o, "resolved")?,
            }
        }
        "attribute_modifiers" => {
            let o = fields(v, "attribute_modifiers")?;
            ComponentPredicate::AttributeModifiers(opt_collection(o, "modifiers", parse_attribute_modifier)?)
        }
        "trim" => {
            let o = fields(v, "trim")?;
            ComponentPredicate::Trim {
                material: opt_set(o, "material")?,
                pattern: opt_set(o, "pattern")?,
            }
        }
        "jukebox_playable" => {
            let o = fields(v, "jukebox_playable")?;
            ComponentPredicate::JukeboxPlayable(opt_set(o, "song")?)
        }
        "villager/variant" => ComponentPredicate::VillagerVariant(parse_item_set(v)?),
        _ if mc_protocol::item::component_id(short).is_some() => ComponentPredicate::Present(name),
        other => return err(format!("unsupported item component predicate `{other}`")),
    })
}

/// `FireworkExplosionPredicate.FireworkPredicate.CODEC` (`FireworkExplosionPredicate`).
fn parse_firework(v: &Value) -> P<FireworkPredicate> {
    let o = fields(v, "firework")?;
    let shape = match o.get("shape") {
        None | Some(Value::Null) => None,
        Some(s) => {
            let name = s.as_str().ok_or_else(|| ParseError("firework `shape` not a string".into()))?;
            Some(firework_shape_id(name).ok_or_else(|| ParseError(format!("unknown firework shape `{name}`")))?)
        }
    };
    Ok(FireworkPredicate {
        shape,
        twinkle: opt_bool(o, "has_twinkle")?,
        trail: opt_bool(o, "has_trail")?,
    })
}

/// `FireworkExplosion.Shape` ids in declaration order (`FireworkExplosion`).
fn firework_shape_id(name: &str) -> Option<i32> {
    Some(match name {
        "small_ball" => 0,
        "large_ball" => 1,
        "star" => 2,
        "creeper" => 3,
        "burst" => 4,
        _ => return None,
    })
}

/// `AttributeModifiersPredicate.EntryPredicate.CODEC` (`AttributeModifiersPredicate`).
fn parse_attribute_modifier(v: &Value) -> P<AttributeModifierPredicate> {
    let o = fields(v, "attribute_modifier")?;
    let operation = match opt_str(v, "operation")? {
        None => None,
        Some("add_value") => Some(0),
        Some("add_multiplied_base") => Some(1),
        Some("add_multiplied_total") => Some(2),
        Some(other) => return err(format!("unknown attribute modifier operation `{other}`")),
    };
    let slot = match opt_str(v, "slot")? {
        None => None,
        Some(s) => Some(equipment_slot_group_id(s).ok_or_else(|| ParseError(format!("unknown equipment slot group `{s}`")))?),
    };
    Ok(AttributeModifierPredicate {
        attribute: opt_set(o, "attribute")?,
        id: opt_str(v, "id")?.map(|s| ns(s)),
        amount: match o.get("amount") {
            None | Some(Value::Null) => Bounds::any(),
            Some(a) => parse_f64_bounds(Some(a))?,
        },
        operation,
        slot,
    })
}

/// `EquipmentSlotGroup` names (`EquipmentSlotGroup.CODEC`) → `to_id`.
fn equipment_slot_group_id(name: &str) -> Option<i32> {
    use mc_protocol::item::EquipmentSlotGroup as G;
    Some(
        match name {
            "any" => G::Any,
            "mainhand" => G::MainHand,
            "offhand" => G::OffHand,
            "hand" => G::Hand,
            "feet" => G::Feet,
            "legs" => G::Legs,
            "chest" => G::Chest,
            "head" => G::Head,
            "armor" => G::Armor,
            "body" => G::Body,
            "saddle" => G::Saddle,
            _ => return None,
        }
        .to_id(),
    )
}

/// `CollectionPredicate.codec` (`CollectionPredicate`) over the object `v`, with the
/// element codec `elem`. `contains` and `count` are lists, `size` is `MinMaxBounds.Ints`.
fn parse_collection<T>(v: &Value, elem: impl Fn(&Value) -> P<T>) -> P<CollectionPredicate<T>> {
    let contains = opt_list(v, "contains")?.into_iter().map(&elem).collect::<P<Vec<T>>>()?;
    let mut counts = Vec::new();
    for entry in opt_list(v, "count")? {
        // `CollectionCountsPredicate.Entry.codec` (`CollectionCountsPredicate`).
        let test = elem(entry.get("test").ok_or_else(|| ParseError("collection count entry needs `test`".into()))?)?;
        let count = parse_int_bounds(entry.get("count").ok_or_else(|| ParseError("collection count entry needs `count`".into()))?)?;
        counts.push((test, count));
    }
    let size = match v.get("size") {
        None | Some(Value::Null) => None,
        Some(s) => Some(parse_int_bounds(s)?),
    };
    Ok(CollectionPredicate { contains, counts, size })
}

/// An optional collection field: `None` when absent or null.
fn opt_collection<T>(
    o: &serde_json::Map<String, Value>,
    key: &str,
    elem: impl Fn(&Value) -> P<T>,
) -> P<Option<CollectionPredicate<T>>> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(c) => Ok(Some(parse_collection(c, elem)?)),
    }
}

/// A predicate's JSON object (`{…}`), with the codec's name in the error.
fn fields<'a>(v: &'a Value, what: &str) -> P<&'a serde_json::Map<String, Value>> {
    v.as_object().ok_or_else(|| ParseError(format!("`{what}` predicate not an object")))
}

/// `MinMaxBounds.Ints` field with the `ANY` default.
fn field_bounds(o: &serde_json::Map<String, Value>, key: &str) -> P<Bounds<i32>> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(Bounds::any()),
        Some(b) => parse_int_bounds(b),
    }
}

/// An optional holder-set field.
fn opt_set(o: &serde_json::Map<String, Value>, key: &str) -> P<Option<ItemSet>> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(s) => Ok(Some(parse_item_set(s)?)),
    }
}

/// An optional boolean field.
fn opt_bool(o: &serde_json::Map<String, Value>, key: &str) -> P<Option<bool>> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(b) => Ok(Some(b.as_bool().ok_or_else(|| ParseError(format!("`{key}` not a boolean")))?)),
    }
}
