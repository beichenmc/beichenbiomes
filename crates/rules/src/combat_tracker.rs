//! `CombatTracker` (`CombatTracker`), `CombatEntry` and `FallLocation`
//! (`FallLocation`), the death-message attribution layer.
//!
//! Vanilla keeps a per-living-entity tracker: every hit appends a `CombatEntry` (`source`, `damage`, the fall
//! location at the hit, the fall distance), starts the combat timers when a living entity caused the damage, and
//! the death-message picker walks the entries:
//!
//! - `getDeathMessage` — `FALL_VARIANTS` sources consult `getMostSignificantFall` and then
//!   `getFallMessage`; `INTENTIONAL_GAME_DESIGN` builds the `death.attack.<msg>.message` pair with the
//!   bug-tracker link; everything else is `DamageSource.getLocalizedDeathMessage`
//!   (`DamageSource`).
//! - `getMostSignificantFall`: the best fall entry (fall or `ALWAYS_MOST_SIGNIFICANT_FALL`,
//!   `fallDistance > 0`, strictly increasing), else the alternative with the largest damage; a `> 5.0` threshold
//!   on either.
//! - `recordDamage` and `recheckStatus`: the 100-tick damage window / 300-tick combat
//!   window reset, the `takingDamage`/`inCombat` flags and `getCombatDuration`. The status recheck
//!   runs from `LivingEntity.tick` only when `tickCount % 20 == 0` (`LivingEntity`), and on death
//!   (`ServerPlayer`).
//!
//! Text is the repo's `Text` component model, the same tree `ClientboundPlayerCombatKillPacket` carries. Entity
//! and item names are built the way `Entity.getDisplayName` (`Entity`, `Player`)
//! and `ItemStack.getDisplayName` (`ItemStack`) build them, because the death message is the
//! component that reaches the players, hover and click events included.

use crate::damage::{DamageSource, DeathMessageType};
use mc_protocol::text::{ClickEvent, HoverEvent, Text, TextArg, TextColor};
use uuid::Uuid;

/// `CombatTracker.RESET_DAMAGE_STATUS_TIME`.
pub const RESET_DAMAGE_STATUS_TIME: i32 = 100;
/// `CombatTracker.RESET_COMBAT_STATUS_TIME`.
pub const RESET_COMBAT_STATUS_TIME: i32 = 300;
/// `getMostSignificantFall`'s threshold.
pub const SIGNIFICANT_FALL: f32 = 5.0;
/// `CommonLinks.INTENTIONAL_GAME_DESIGN_BUG` (`CommonLinks`).
pub const INTENTIONAL_GAME_DESIGN_BUG: &str = "https://bugs.mojang.com/browse/MCPE-28723";

/// `FallLocation` (`FallLocation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallLocation {
    Generic,
    Ladder,
    Vines,
    WeepingVines,
    TwistingVines,
    Scaffolding,
    OtherClimbable,
    Water,
}

impl FallLocation {
    /// `FallLocation.blockToFallLocation`: ladders and trapdoors report LADDER, `vine` VINES, the two
    /// nether vine pairs their own keys, scaffolding its own, everything else the climbable catch-all.
    pub fn of_climbable(block_name: &str, is_trapdoor: bool) -> FallLocation {
        match block_name {
            "minecraft:vines" | "minecraft:vine" => FallLocation::Vines,
            "minecraft:weeping_vines" | "minecraft:weeping_vines_plant" => FallLocation::WeepingVines,
            "minecraft:twisting_vines" | "minecraft:twisting_vines_plant" => FallLocation::TwistingVines,
            "minecraft:scaffolding" => FallLocation::Scaffolding,
            _ if block_name == "minecraft:ladder" || is_trapdoor => FallLocation::Ladder,
            _ => FallLocation::OtherClimbable,
        }
    }

    /// `FallLocation.languageKey`.
    pub fn language_key(self) -> &'static str {
        match self {
            FallLocation::Generic => "death.fell.accident.generic",
            FallLocation::Ladder => "death.fell.accident.ladder",
            FallLocation::Vines => "death.fell.accident.vines",
            FallLocation::WeepingVines => "death.fell.accident.weeping_vines",
            FallLocation::TwistingVines => "death.fell.accident.twisting_vines",
            FallLocation::Scaffolding => "death.fell.accident.scaffolding",
            FallLocation::OtherClimbable => "death.fell.accident.other_climbable",
            FallLocation::Water => "death.fell.accident.water",
        }
    }
}

/// A living or projectile entity as a death-message argument: `Entity.getDisplayName()`.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityName {
    /// The entity type's registry id (`minecraft:zombie`), the `ShowEntity` hover's `id`.
    pub type_id: String,
    /// `Entity.getUUID()`: the hover's `uuid`, and the insertion of a non-player.
    pub uuid: Uuid,
    /// `Entity.getName()`: the custom name with its click events removed (`Entity.removeAction`),
    /// or the type's translatable name (`EntityType.getDescription`).
    pub name: Text,
    /// `Some(name)` for a player: `Player.getDisplayName` suggests `/tell <name> ` on click and inserts the name.
    pub player_name: Option<String>,
}

impl EntityName {
    /// `Entity.createHoverEvent` (`Entity`).
    fn hover(&self) -> HoverEvent {
        HoverEvent::ShowEntity {
            entity_type: identifier(&self.type_id),
            uuid: self.uuid,
            name: Some(Box::new(match &self.player_name {
                // `Entity.getName()` (`Entity`): a player's tooltip is the plain name, without the
                // prefix and suffix `Player.getDisplayName` adds (`Player`).
                Some(plain) => Text::literal(plain.clone()),
                None => self.name.clone(),
            })),
        }
    }

    /// `Entity.getDisplayName` (`Entity`) and, for a player, `Player.decorateDisplayNameComponent`
    /// (`Player`). No team: `formatNameForTeam` returns a copy of the name.
    pub fn display(&self) -> Text {
        let mut text = self.name.clone();
        text.style.hover_event = Some(self.hover());
        match &self.player_name {
            Some(name) => {
                text.style.click_event = Some(ClickEvent::SuggestCommand(format!("/tell {name} ")));
                text.style.insertion = Some(name.clone());
            }
            None => text.style.insertion = Some(self.uuid.hyphenated().to_string()),
        }
        text
    }
}

/// `Entity.removeAction` (`Entity`): the component with every click event removed, siblings too.
pub fn remove_click_actions(component: &Text) -> Text {
    let mut out = component.clone();
    out.style.click_event = None;
    out.extra = component.extra.iter().map(remove_click_actions).collect();
    out
}

/// The team inputs of `PlayerTeam.getFormattedName` (`PlayerTeam`): the player prefix, the player suffix and
/// the team colour.
#[derive(Clone, Debug, PartialEq)]
pub struct TeamNameStyle {
    pub prefix: Text,
    pub suffix: Text,
    pub color: Option<TextColor>,
}

/// `PlayerTeam.formatNameForTeam` (`PlayerTeam`): no team copies the name; a team wraps it between its
/// prefix and suffix, with the colour on the root (`applyColor`, `PlayerTeam`).
pub fn format_name_for_team(team: Option<&TeamNameStyle>, name: Text) -> Text {
    let Some(team) = team else { return name };
    let mut root = Text::literal("").then(team.prefix.clone()).then(name).then(team.suffix.clone());
    root.style.color = team.color.clone();
    root
}

/// The main-hand item of a living attacker, when it is custom-named: the only case the death-message code reads
/// (`DamageSource`, `CombatTracker`).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemName {
    /// The item registry id (`minecraft:iron_sword`), the `ShowItem` hover's `id`.
    pub item_id: String,
    /// `DataComponents.CUSTOM_NAME` as stored on the stack.
    pub custom_name: Text,
    /// The rarity colour (`Rarity.color`, `ItemStack`): `white` for common items.
    pub rarity_color: &'static str,
}

impl ItemName {
    /// `ItemStack.getDisplayName` (`ItemStack`): `[` + the custom name, italic, + `]`, coloured by
    /// rarity, with a `ShowItem` hover.
    pub fn display(&self) -> Text {
        // `Component.empty().append(getHoverName())` with the custom name as its only child; the italic
        // applies to that wrapper.
        let mut wrapper = Text::literal("");
        wrapper.extra.push(self.custom_name.clone());
        wrapper.style.italic = Some(true);
        let mut bracketed = Text::translatable("chat.square_brackets").arg(TextArg::Component(Box::new(wrapper)));
        bracketed.style.color = TextColor::named(self.rarity_color);
        let mut show = mc_nbt::Compound::new();
        show.insert("id", mc_nbt::Tag::String(self.item_id.clone()));
        show.insert("count", mc_nbt::Tag::Int(1));
        bracketed.style.hover_event = Some(HoverEvent::ShowItem(show));
        bracketed
    }
}

/// `ComponentUtils.wrapInSquareBrackets` (`ComponentUtils`).
fn wrap_in_square_brackets(inner: Text) -> Text {
    Text::translatable("chat.square_brackets").arg(TextArg::Component(Box::new(inner)))
}

/// What one `recordDamage`/`recheckStatus` call did to the victim's packets: `onLeaveCombat` (the
/// `ClientboundPlayerCombatEndPacket` duration, `ServerPlayer`) and `onEnterCombat`
/// (`ClientboundPlayerCombatEnterPacket`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CombatEdges {
    /// `Some(duration)` when the combat ended during this call.
    pub left_combat: Option<i32>,
    /// `true` when the combat started during this call.
    pub entered_combat: bool,
}

/// `CombatTracker` (`CombatTracker`).
#[derive(Clone, Debug, Default)]
pub struct CombatTracker {
    pub entries: Vec<CombatEntryOwned>,
    /// `mob.tickCount` at the last recorded damage.
    pub last_damage_time: i32,
    pub combat_start_time: i32,
    pub combat_end_time: i32,
    pub in_combat: bool,
    pub taking_damage: bool,
}

/// A recorded hit (`CombatEntry`, `CombatEntry`), with the names the death message needs snapshotted.
#[derive(Clone, Debug)]
pub struct CombatEntryOwned {
    /// The damage type NAME (`minecraft:fall` …) — tag checks re-resolve it.
    pub type_name: &'static str,
    pub damage: f32,
    pub fall_location: Option<FallLocation>,
    pub fall_distance: f32,
    /// `source.getEntity()` (the causing entity) as a display name.
    pub causing: Option<EntityName>,
    /// `source.getDirectEntity()`.
    pub direct: Option<EntityName>,
    /// `causing` is a `LivingEntity` with a custom-named main-hand item (`DamageSource`,
    /// `CombatTracker`). `None` otherwise.
    pub causing_item: Option<ItemName>,
    /// `source.getEntity() instanceof LivingEntity` — `shouldEnterCombat` (`CombatTracker`).
    pub causing_living: bool,
    /// `source.getMsgId()` — the `death.attack.<msg_id>` key stem.
    pub msg_id: String,
    /// The damage type's `death_message_type`.
    pub death_message_type: DeathMessageType,
}

impl CombatEntryOwned {
    /// Snapshot one hit. The caller resolves the causing and direct entities and the causing living entity's
    /// custom-named main-hand item.
    pub fn record(
        source: &DamageSource<'_>,
        damage: f32,
        fall_location: Option<FallLocation>,
        fall_distance: f32,
        causing: Option<EntityName>,
        direct: Option<EntityName>,
        causing_item: Option<ItemName>,
        causing_living: bool,
    ) -> Self {
        Self {
            type_name: source.ty.name,
            damage,
            fall_location,
            fall_distance,
            causing,
            direct,
            causing_item: if causing_living { causing_item } else { None },
            causing_living,
            msg_id: source.ty.msg_id.clone(),
            death_message_type: source.ty.death_message_type,
        }
    }

    fn is_fall(&self) -> bool {
        crate::damage::damage_type_is("is_fall", type_id(self.type_name))
    }

    fn is_always_most_significant(&self) -> bool {
        crate::damage::damage_type_is("always_most_significant_fall", type_id(self.type_name))
    }
}

fn type_id(name: &str) -> u16 {
    crate::damage::damage_type(name).map(|t| t.id).unwrap_or(u16::MAX)
}

impl CombatTracker {
    /// `recordDamage`. Runs `recheckStatus` first, so a combat that timed out before this hit ends
    /// (its end edge is returned) and a new one starts on this hit (its enter edge is returned).
    pub fn record_damage(&mut self, at_tick: i32, alive: bool, entry: CombatEntryOwned) -> CombatEdges {
        let left_combat = self.recheck_status(at_tick, alive);
        let enters_combat = entry.causing_living;
        self.entries.push(entry);
        self.last_damage_time = at_tick;
        self.taking_damage = true;
        let mut entered_combat = false;
        if !self.in_combat && alive && enters_combat {
            self.in_combat = true;
            self.combat_start_time = at_tick;
            self.combat_end_time = at_tick;
            entered_combat = true;
        }
        CombatEdges { left_combat, entered_combat }
    }

    /// The `LivingEntity.tick` cadence (`LivingEntity`): `recheckStatus` only when
    /// `tickCount % 20 == 0`.
    pub fn tick_recheck(&mut self, at_tick: i32, alive: bool) -> Option<i32> {
        if at_tick % 20 == 0 {
            self.recheck_status(at_tick, alive)
        } else {
            None
        }
    }

    /// `getCombatDuration`.
    pub fn combat_duration(&self, at_tick: i32) -> i32 {
        if self.in_combat {
            at_tick - self.combat_start_time
        } else {
            self.combat_end_time - self.combat_start_time
        }
    }

    /// `recheckStatus`. Returns `Some(getCombatDuration())` when the combat ended, the
    /// `onLeaveCombat` edge.
    pub fn recheck_status(&mut self, at_tick: i32, alive: bool) -> Option<i32> {
        let reset = if self.in_combat { RESET_COMBAT_STATUS_TIME } else { RESET_DAMAGE_STATUS_TIME };
        if self.taking_damage && (!alive || at_tick - self.last_damage_time > reset) {
            let was_in_combat = self.in_combat;
            self.taking_damage = false;
            self.in_combat = false;
            self.combat_end_time = at_tick;
            let left = was_in_combat.then(|| self.combat_duration(at_tick));
            self.entries.clear();
            return left;
        }
        None
    }

    /// `getMostSignificantFall`.
    pub fn most_significant_fall(&self) -> Option<&CombatEntryOwned> {
        let mut result: Option<usize> = None;
        let mut alternative: Option<usize> = None;
        let mut alt_damage = 0.0f32;
        let mut best_fall = 0.0f32;
        for (i, entry) in self.entries.iter().enumerate() {
            let fake_fall = entry.is_always_most_significant();
            let fall_distance = if fake_fall { f32::MAX } else { entry.fall_distance };
            if (entry.is_fall() || fake_fall) && fall_distance > 0.0 && (result.is_none() || fall_distance > best_fall) {
                result = Some(if i > 0 { i - 1 } else { i });
                best_fall = fall_distance;
            }
            if entry.fall_location.is_some() && (alternative.is_none() || entry.damage > alt_damage) {
                alternative = Some(i);
                alt_damage = entry.damage;
            }
        }
        if best_fall > SIGNIFICANT_FALL {
            if let Some(i) = result {
                return self.entries.get(i);
            }
        }
        if alt_damage > SIGNIFICANT_FALL {
            if let Some(i) = alternative {
                return self.entries.get(i);
            }
        }
        None
    }

    /// `getDeathMessage`.
    pub fn death_message(&self, victim: &EntityName, kill_credit: Option<&EntityName>) -> Text {
        let Some(killing_blow) = self.entries.last() else {
            return Text::translatable("death.attack.generic").arg(TextArg::Component(Box::new(victim.display())));
        };
        if killing_blow.death_message_type == DeathMessageType::FallVariants {
            if let Some(knock_off) = self.most_significant_fall() {
                return fall_message(knock_off, killing_blow, victim);
            }
        }
        if killing_blow.death_message_type == DeathMessageType::IntentionalGameDesign {
            let key = format!("death.attack.{}", killing_blow.msg_id);
            let mut link = wrap_in_square_brackets(Text::translatable(format!("{key}.link")));
            link.style.click_event = Some(ClickEvent::OpenUrl(INTENTIONAL_GAME_DESIGN_BUG.to_string()));
            link.style.hover_event = Some(HoverEvent::ShowText(Box::new(Text::literal("MCPE-28723"))));
            return Text::translatable(format!("{key}.message"))
                .arg(TextArg::Component(Box::new(victim.display())))
                .arg(TextArg::Component(Box::new(link)));
        }
        localized_death_message(killing_blow, victim, kill_credit)
    }
}

/// `CombatTracker.getFallMessage`: the knock-off entry decides the message.
fn fall_message(knock_off: &CombatEntryOwned, killing_blow: &CombatEntryOwned, victim: &EntityName) -> Text {
    let victim_arg = TextArg::Component(Box::new(victim.display()));
    if !knock_off.is_fall() && !knock_off.is_always_most_significant() {
        let killer_name = killing_blow.causing.as_ref().map(EntityName::display);
        let attacker_name = knock_off.causing.as_ref().map(EntityName::display);
        return match (attacker_name, knock_off.causing.is_some()) {
            (Some(attacker_name), true) if Some(&attacker_name) != killer_name.as_ref() => {
                assisted_fall(victim_arg, attacker_name, knock_off.causing_item.as_ref(), "death.fell.assist")
            }
            _ => match (killer_name, killing_blow.causing.as_ref()) {
                (Some(killer_name), Some(_)) => {
                    assisted_fall(victim_arg, killer_name, killing_blow.causing_item.as_ref(), "death.fell.finish")
                }
                _ => Text::translatable("death.fell.killer").arg(victim_arg),
            },
        };
    }
    let location = knock_off.fall_location.unwrap_or(FallLocation::Generic);
    Text::translatable(location.language_key()).arg(victim_arg)
}

/// `CombatTracker.getMessageForAssistedFall`: the `.item` key when the entity holds a custom-named item.
fn assisted_fall(victim: TextArg, attacker: Text, item: Option<&ItemName>, key: &str) -> Text {
    match item {
        Some(item) => Text::translatable(format!("{key}.item"))
            .arg(victim)
            .arg(TextArg::Component(Box::new(attacker)))
            .arg(TextArg::Component(Box::new(item.display()))),
        None => Text::translatable(key).arg(victim).arg(TextArg::Component(Box::new(attacker))),
    }
}

/// `DamageSource.getLocalizedDeathMessage` (`DamageSource`) for the killing blow.
fn localized_death_message(killing: &CombatEntryOwned, victim: &EntityName, kill_credit: Option<&EntityName>) -> Text {
    let base = format!("death.attack.{}", killing.msg_id);
    let victim_arg = TextArg::Component(Box::new(victim.display()));
    if killing.causing.is_none() && killing.direct.is_none() {
        // `victim.getKillCredit()`: the `.player` key names the credited killer.
        return match kill_credit {
            Some(killer) => Text::translatable(format!("{base}.player"))
                .arg(victim_arg)
                .arg(TextArg::Component(Box::new(killer.display()))),
            None => Text::translatable(base).arg(victim_arg),
        };
    }
    // `causingEntity == null ? directEntity : causingEntity`.
    let name = killing.causing.as_ref().or(killing.direct.as_ref()).map(EntityName::display).unwrap_or_default();
    match &killing.causing_item {
        Some(item) => Text::translatable(format!("{base}.item"))
            .arg(victim_arg)
            .arg(TextArg::Component(Box::new(name)))
            .arg(TextArg::Component(Box::new(item.display()))),
        None => Text::translatable(base).arg(victim_arg).arg(TextArg::Component(Box::new(name))),
    }
}

/// The protocol identifier of a registry id (`minecraft:zombie`).
fn identifier(id: &str) -> mc_protocol::Identifier {
    match id.split_once(':') {
        Some((namespace, path)) => mc_protocol::Identifier::new(namespace, path),
        None => mc_protocol::Identifier::vanilla(id),
    }
}

/// `ItemStack.getRarity` (`ItemStack`) as its colour (`Rarity`), from the stack's
/// `minecraft:rarity` ordinal (`Rarity` order: common, uncommon, rare, epic) and whether it is enchanted: an
/// enchanted common or uncommon item reads as rare, an enchanted rare one as epic.
pub fn rarity_color(rarity: i32, enchanted: bool) -> &'static str {
    let rarity = match (enchanted, rarity) {
        (true, 0 | 1) => 2,
        (true, 2) => 3,
        (_, other) => other,
    };
    match rarity {
        1 => "yellow",
        2 => "aqua",
        3 => "light_purple",
        _ => "white",
    }
}

/// The item's default `minecraft:rarity` ordinal (`Item.Properties.rarity`, `DataComponents.RARITY`'s default; common
/// when the item does not set one). A stack's own `minecraft:rarity` overrides it.
pub fn item_default_rarity(item_id: &str) -> i32 {
    let Some(record) = mc_data::item::Item::from_name(item_id) else { return 0 };
    let Some(snbt) = record.components_snbt() else { return 0 };
    let Ok(tag) = mc_nbt::snbt::parse(snbt) else { return 0 };
    match tag.as_compound().and_then(|c| c.get("minecraft:rarity")) {
        Some(mc_nbt::Tag::String(name)) => match name.as_str() {
            "uncommon" => 1,
            "rare" => 2,
            "epic" => 3,
            _ => 0,
        },
        _ => 0,
    }
}
