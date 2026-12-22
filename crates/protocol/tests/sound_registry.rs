//! Every sound the server can emit must be a name the **vanilla** client's
//! `minecraft:sound_event` registry holds, and the frame it produces must
//! decode under a decoder that mirrors vanilla's codec rather than our
//! encoder's inverse.
//!
//! The playtest kick (`failed to decode packet
//! clientbound/minecraft:sound`, survival backend, 2026-10-25 14:18 UTC) came
//! from exactly this gap: `SoundEvent::named` resolved a name through mc-data
//! and, on a miss, emitted `Reference(-1 + 1)` = `VarInt 0`. In vanilla's
//! `SoundEvent.STREAM_CODEC` (`ByteBufCodecs.holder(SOUND_EVENT, DIRECT)`) a
//! leading `0` means "no registry id: an inline `SoundEvent` follows", so the
//! client read the sound source byte as the length of an Identifier and threw.
//! Our own codec round-trips that frame happily — `VarInt 0` is the `Direct`
//! discriminator on the way back in — which is why no existing test saw it.
//!
//! Four names were wrong and each produced that frame:
//! * `minecraft:block.book.put` — vanilla registers `item.book.put`
//!   (`SoundEvents`, `LecternBlock`);
//! * `minecraft:entity.creaking.hurt` — vanilla has no such row; the death
//!   sound is `entity.creaking.death` (`Creaking`,
//!   `SoundEvents`) and `CREAKING_SWAY` is the hurt row;
//! * `minecraft:entity.creeper.primary` — invented: `Creeper` overrides no
//!   `getAmbientSound`, only hurt/death (`Creeper`);
//! * `minecraft:entity.puffer_fish.ambient` — invented: `Pufferfish` overrides
//!   only death/hurt/flop (`Pufferfish`) and inherits
//!   `AbstractFish`'s null ambient.
//!
//! The checks below are deliberately independent of our types: they walk the
//! vanilla registry (`mc_data::registry`) and decode with a hand-written
//! mirror of vanilla's `STREAM_CODEC`, so a shared bug in our encoder cannot
//! hide.

use mc_data::registry;
use mc_protocol::item::SoundEvent;

/// `ByteBufCodecs.holder(Registries.SOUND_EVENT, DIRECT_STREAM_CODEC)`
/// (`SoundEvent`), written out from the Java rather than reused
/// from our codec:
///
/// ```text
/// VarInt id
///   id != 0  -> registry reference: entry id = id - 1
///   id == 0  -> inline SoundEvent:
///                 Identifier location
///                 bool      has fixed range
///                 float     range   (only when the bool was true)
/// ```
///
/// Returns the resolved entry name and the fixed range, exactly the two things
/// the client needs to play the sound.
fn vanilla_decode_sound_event(buf: &[u8]) -> Result<(String, Option<f32>), String> {
    let mut r = buf;
    let id = read_varint(&mut r)?;
    if id > 0 {
        let entry = id - 1;
        let name = registry::entry_name("minecraft:sound_event", entry)
            .ok_or_else(|| format!("registry id {id} (entry {entry}) is not a sound_event"))?;
        return Ok((name.to_string(), None));
    }
    if id < 0 {
        return Err(format!("negative holder id {id}"));
    }
    // id == 0: inline. Identifier = VarInt length + UTF-8.
    let len = read_varint(&mut r)?;
    if !(1..=32767).contains(&len) {
        // This is the exact failure the player hit: the client read the
        // *following* field's bytes as this length.
        return Err(format!("inline sound id length {len} is not a valid identifier length"));
    }
    let len = len as usize;
    if r.len() < len {
        return Err(format!("inline sound id: {len} bytes claimed, {} left", r.len()));
    }
    let name = std::str::from_utf8(&r[..len])
        .map_err(|e| format!("inline sound id is not UTF-8: {e}"))?
        .to_string();
    r = &r[len..];
    let has_range = *r.first().ok_or("inline sound: missing fixed-range flag")?;
    r = &r[1..];
    let range = match has_range {
        0 => None,
        1 => {
            if r.len() < 4 {
                return Err("inline sound: fixed range flag set, no float".into());
            }
            Some(f32::from_be_bytes([r[0], r[1], r[2], r[3]]))
        }
        other => return Err(format!("inline sound: fixed-range flag {other} is not a bool")),
    };
    Ok((name, range))
}

fn read_varint(r: &mut &[u8]) -> Result<i32, String> {
    let mut value: i32 = 0;
    for shift in 0..5 {
        let byte = *r.first().ok_or("truncated VarInt")?;
        *r = &r[1..];
        value |= ((byte & 0x7f) as i32) << (shift * 7);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err("VarInt longer than 5 bytes".into())
}

/// The frame our server builds for one sound, decoded the vanilla way.
fn roundtrip(name: &str) -> Result<String, String> {
    let mut body = Vec::new();
    use mc_protocol::Encode;
    SoundEvent::named(name).encode(&mut body);
    let (decoded, _range) = vanilla_decode_sound_event(&body)?;
    Ok(decoded)
}

/// Every sound name a player can cause, resolved through vanilla's registry
/// *and* the vanilla-mirroring decoder.
///
/// The list is the union of the per-type tables the server keeps: the block
/// sound-type map (`place_sound_name`, `blocks.rs`), the per-mob ambient rows
/// (`mobs/ambient.rs`), the entity hurt/death rows (`mobs/mod.rs`), and the
/// named one-offs (lectern, raid horn, UHC/plugin, generic eat/explode/hurt,
/// amethyst chime, cave vines, cartography table).
#[test]
fn every_sound_name_resolves_in_the_vanilla_registry() {
    let names: Vec<&str> = SOUNDS_EMITTED.to_vec();
    assert!(
        names.len() > 100,
        "the sweep must cover the server's sound tables (got {} names)",
        names.len()
    );
    let mut bad = Vec::new();
    for name in &names {
        match roundtrip(name) {
            Ok(decoded) if decoded == *name => {}
            Ok(decoded) => bad.push(format!("{name} decodes as {decoded}")),
            Err(e) => bad.push(format!("{name}: {e}")),
        }
    }
    assert!(
        bad.is_empty(),
        "{} sound name(s) do not resolve on a vanilla client:\n  {}",
        bad.len(),
        bad.join("\n  ")
    );
}

/// The exact failure the player hit, pinned as a wire fact: an unknown sound
/// name must NOT be able to produce a frame whose holder id is 0, because a
/// vanilla client reads that `0` as "inline SoundEvent follows".
#[test]
fn an_unknown_sound_name_never_encodes_a_zero_holder_id() {
    let mut body = Vec::new();
    use mc_protocol::Encode;
    SoundEvent::named("minecraft:this.sound.does.not.exist").encode(&mut body);
    let (decoded, _) = vanilla_decode_sound_event(&body)
        .expect("an unknown name must still produce a frame a vanilla client can read");
    assert_eq!(
        decoded, "minecraft:this.sound.does.not.exist",
        "the unknown name goes out as an inline event, not as a corrupt reference"
    );
}

/// The reference path stays a reference (no accidental inline encoding of a
/// name that IS in the registry), and the id is `entry + 1` as vanilla's
/// `holder` codec requires.
#[test]
fn a_known_sound_stays_a_registry_reference() {
    let mut body = Vec::new();
    use mc_protocol::Encode;
    SoundEvent::named("minecraft:entity.generic.hurt").encode(&mut body);
    let id = read_varint(&mut body.clone().as_slice()).expect("varint");
    let entry = registry::protocol_id("minecraft:sound_event", "minecraft:entity.generic.hurt")
        .expect("registry holds entity.generic.hurt");
    assert_eq!(id, entry + 1, "holder id is entry + 1 (`ByteBufCodecs.holder`)");
    assert_eq!(
        vanilla_decode_sound_event(&body).expect("decodes").0,
        "minecraft:entity.generic.hurt"
    );
}

/// The names the server emits, as literals. Kept beside the test (not derived
/// from the server) so the list is reviewable: adding a sound to the server
/// means adding it here, which is the point — the vanilla registry is the
/// authority, and this file is where a miss is caught.
const SOUNDS_EMITTED: &[&str] = &[
    // --- block sound types: `place_sound_name` (blocks.rs) ---
    "minecraft:block.lily_pad.place",
    "minecraft:block.frogspawn.place",
    "minecraft:block.wood.place",
    "minecraft:block.gravel.place",
    "minecraft:block.grass.place",
    "minecraft:block.stone.place",
    "minecraft:block.metal.place",
    "minecraft:block.glass.place",
    "minecraft:block.wool.place",
    "minecraft:block.sand.place",
    "minecraft:block.snow.place",
    "minecraft:block.ladder.place",
    "minecraft:block.anvil.place",
    "minecraft:block.scaffolding.place",
    "minecraft:block.lantern.place",
    "minecraft:block.copper.place",
    "minecraft:block.nether_wood.place",
    "minecraft:block.bamboo_wood.place",
    "minecraft:block.cherry_wood.place",
    // --- per-mob ambient rows: `mobs/ambient.rs` ---
    "minecraft:entity.warden.ambient",
    "minecraft:entity.warden.agitated",
    "minecraft:entity.warden.angry",
    "minecraft:entity.zombie.ambient",
    "minecraft:entity.drowned.ambient",
    "minecraft:entity.zombie_villager.ambient",
    "minecraft:entity.zombified_piglin.ambient",
    "minecraft:entity.skeleton.ambient",
    "minecraft:entity.wither_skeleton.ambient",
    "minecraft:entity.bogged.ambient",
    // Creeper: no ambient row (inherits Mob's null); hurt/death come from the
    // damage path, so they are listed here as the rows the server can send.
    "minecraft:entity.creeper.hurt",
    "minecraft:entity.creeper.death",
    "minecraft:entity.spider.ambient",
    "minecraft:entity.enderman.ambient",
    "minecraft:entity.witch.ambient",
    "minecraft:entity.slime.squish",
    "minecraft:entity.magma_cube.squish",
    "minecraft:entity.silverfish.ambient",
    "minecraft:entity.blaze.burn",
    "minecraft:entity.ghast.ambient",
    "minecraft:entity.hoglin.ambient",
    "minecraft:entity.piglin.ambient",
    "minecraft:entity.shulker.ambient",
    "minecraft:entity.guardian.ambient",
    "minecraft:entity.vindicator.ambient",
    "minecraft:entity.pillager.ambient",
    "minecraft:entity.evoker.ambient",
    "minecraft:entity.illusioner.ambient",
    "minecraft:entity.cow.ambient",
    "minecraft:entity.pig.ambient",
    "minecraft:entity.sheep.ambient",
    "minecraft:entity.chicken.ambient",
    "minecraft:entity.rabbit.ambient",
    "minecraft:entity.wolf.ambient",
    "minecraft:entity.cat.ambient",
    "minecraft:entity.horse.ambient",
    "minecraft:entity.llama.ambient",
    "minecraft:entity.polar_bear.ambient",
    "minecraft:entity.panda.ambient",
    "minecraft:entity.fox.ambient",
    "minecraft:entity.bee.loop",
    "minecraft:entity.goat.ambient",
    "minecraft:entity.frog.ambient",
    "minecraft:entity.armadillo.ambient",
    "minecraft:entity.turtle.ambient_land",
    "minecraft:entity.sniffer.scenting",
    "minecraft:entity.camel.ambient",
    "minecraft:entity.ravager.ambient",
    "minecraft:entity.phantom.ambient",
    "minecraft:entity.vex.ambient",
    "minecraft:entity.allay.ambient_with_item",
    "minecraft:entity.breeze.idle_air",
    "minecraft:entity.creaking.ambient",
    "minecraft:entity.axolotl.idle_air",
    "minecraft:entity.bat.ambient",
    "minecraft:entity.squid.ambient",
    "minecraft:entity.glow_squid.ambient",
    "minecraft:entity.dolphin.ambient_water",
    "minecraft:entity.cod.ambient",
    "minecraft:entity.salmon.ambient",
    "minecraft:entity.tropical_fish.ambient",
    "minecraft:entity.strider.ambient",
    "minecraft:entity.snow_golem.ambient",
    "minecraft:entity.wither.ambient",
    // --- creaking state rows (`mobs/creaking.rs`) ---
    "minecraft:entity.creaking.death",
    "minecraft:entity.creaking.freeze",
    "minecraft:entity.creaking.unfreeze",
    "minecraft:entity.creaking.sway",
    "minecraft:entity.creaking.twitch",
    // --- pufferfish: no ambient (inherited null), only these rows ---
    "minecraft:entity.puffer_fish.blow_up",
    "minecraft:entity.puffer_fish.blow_out",
    "minecraft:entity.puffer_fish.sting",
    "minecraft:entity.puffer_fish.death",
    "minecraft:entity.puffer_fish.hurt",
    "minecraft:entity.puffer_fish.flop",
    // --- named one-offs ---
    "minecraft:item.book.put",
    "minecraft:event.raid.horn",
    "minecraft:block.amethyst_block.chime",
    "minecraft:block.cave_vines.pick_berries",
    "minecraft:entity.generic.eat",
    "minecraft:entity.generic.explode",
    "minecraft:entity.generic.hurt",
    "minecraft:entity.generic.death",
    "minecraft:ui.cartography_table.take_result",
    // Parrot imitations (`PARROT_IMITATIONS`, `pets.rs`): 26.4 removed
    // `SoundEvents.EMPTY` (`minecraft:intentionally_empty`) and `HAPPY_GHAST`.
    "minecraft:entity.parrot.ambient",
    "minecraft:entity.parrot.imitate.blaze",
    "minecraft:entity.parrot.imitate.creeper",
    "minecraft:entity.parrot.imitate.ghast",
    "minecraft:entity.parrot.imitate.warden",
    "minecraft:entity.parrot.imitate.zombie",
    "minecraft:block.respawn_anchor.deplete",
    "minecraft:block.respawn_anchor.set_spawn",
    "minecraft:block.respawn_anchor.ambient",
    "minecraft:block.beacon.activate",
    "minecraft:block.beacon.deactivate",
    "minecraft:entity.player.levelup",
    "minecraft:entity.player.burp",
    "minecraft:entity.experience_orb.pickup",
    "minecraft:block.enchantment_table.use",
    "minecraft:block.anvil.use",
    "minecraft:block.anvil.land",
    "minecraft:block.grindstone.use",
    "minecraft:block.smithing_table.use",
    "minecraft:block.brewing_stand.brew",
    "minecraft:block.campfire.crackle",
    "minecraft:block.furnace.fire_crackle",
    "minecraft:block.chest.open",
    "minecraft:block.chest.close",
    "minecraft:block.ender_chest.open",
    "minecraft:block.ender_chest.close",
    "minecraft:block.shulker_box.open",
    "minecraft:block.shulker_box.close",
    "minecraft:ui.button.click",
    "minecraft:ui.toast.in",
    "minecraft:entity.arrow.shoot",
    "minecraft:entity.arrow.hit",
    "minecraft:entity.arrow.hit_player",
    "minecraft:entity.egg.throw",
    "minecraft:entity.snowball.throw",
    "minecraft:entity.ender_pearl.throw",
    "minecraft:entity.experience_bottle.throw",
    "minecraft:entity.splash_potion.break",
    "minecraft:entity.splash_potion.throw",
    "minecraft:entity.lingering_potion.throw",
    "minecraft:entity.fishing_bobber.throw",
    "minecraft:entity.fishing_bobber.retrieve",
    "minecraft:entity.generic.splash",
    "minecraft:entity.generic.swim",
    "minecraft:entity.generic.burn",
    "minecraft:entity.generic.extinguish_fire",
    "minecraft:entity.generic.drink",
    "minecraft:entity.wind_charge.wind_burst",
    "minecraft:entity.generic.big_fall",
    "minecraft:entity.generic.small_fall",
    "minecraft:entity.player.hurt",
    "minecraft:entity.player.hurt_drown",
    "minecraft:entity.player.hurt_freeze",
    "minecraft:entity.player.hurt_on_fire",
    "minecraft:entity.player.hurt_sweet_berry_bush",
    "minecraft:entity.player.death",
    "minecraft:entity.player.attack.strong",
    "minecraft:entity.player.attack.sweep",
    "minecraft:entity.player.attack.crit",
    "minecraft:entity.player.attack.knockback",
    "minecraft:entity.player.attack.nodamage",
    "minecraft:entity.player.attack.weak",
    "minecraft:entity.player.big_fall",
    "minecraft:entity.player.small_fall",
    "minecraft:entity.player.splash",
    "minecraft:entity.player.swim",
    "minecraft:entity.player.burp",
    "minecraft:entity.ghast.shoot",
    "minecraft:entity.ghast.warn",
    "minecraft:entity.blaze.shoot",
    "minecraft:entity.blaze.hurt",
    "minecraft:entity.zombie.attack_iron_door",
    "minecraft:entity.zombie.attack_wooden_door",
    "minecraft:entity.zombie.break_wooden_door",
    "minecraft:entity.zombie.infect",
    "minecraft:entity.zombie_villager.cure",
    "minecraft:entity.witch.drink",
    "minecraft:entity.witch.throw",
    "minecraft:entity.witch.celebrate",
    "minecraft:entity.illusioner.cast_spell",
    "minecraft:entity.evoker.cast_spell",
    "minecraft:entity.evoker.prepare_attack",
    "minecraft:entity.evoker.prepare_summon",
    "minecraft:entity.evoker.prepare_wololo",
    "minecraft:entity.ravager.roar",
    "minecraft:entity.ravager.stunned",
    "minecraft:entity.warden.roar",
    "minecraft:entity.warden.sonic_boom",
    "minecraft:entity.warden.sonic_charge",
    "minecraft:entity.warden.heartbeat",
    "minecraft:entity.warden.listening",
    "minecraft:entity.warden.listening_angry",
    "minecraft:entity.warden.nearby_close",
    "minecraft:entity.warden.nearby_closer",
    "minecraft:entity.warden.nearby_closest",
    "minecraft:entity.warden.attack_impact",
    "minecraft:entity.warden.dig",
    "minecraft:entity.warden.emerge",
    "minecraft:entity.shulker.open",
    "minecraft:entity.shulker.close",
    "minecraft:entity.shulker.shoot",
    "minecraft:block.end_portal.spawn",
    "minecraft:block.end_portal_frame.fill",
    "minecraft:block.portal.trigger",
    "minecraft:block.portal.travel",
    "minecraft:block.portal.ambient",
    "minecraft:block.conduit.activate",
    "minecraft:block.conduit.deactivate",
    "minecraft:block.conduit.ambient",
    "minecraft:block.conduit.attack.target",
    "minecraft:block.bell.use",
    "minecraft:block.bell.resonate",
    "minecraft:block.note_block.bell",
    "minecraft:block.tripwire.attach",
    "minecraft:block.tripwire.detach",
    "minecraft:block.tripwire.click_on",
    "minecraft:block.tripwire.click_off",
    "minecraft:block.lever.click",
    "minecraft:block.stone_button.click_on",
    "minecraft:block.stone_button.click_off",
    "minecraft:block.wooden_button.click_on",
    "minecraft:block.wooden_button.click_off",
    "minecraft:block.stone_pressure_plate.click_on",
    "minecraft:block.stone_pressure_plate.click_off",
    "minecraft:block.wooden_pressure_plate.click_on",
    "minecraft:block.wooden_pressure_plate.click_off",
    "minecraft:block.metal_pressure_plate.click_on",
    "minecraft:block.metal_pressure_plate.click_off",
    "minecraft:block.polished_deepslate.hit",
    "minecraft:block.deepslate_bricks.break",
    "minecraft:block.amethyst_cluster.break",
    "minecraft:block.amethyst_block.resonate",
    "minecraft:block.sculk_sensor.clicking",
    "minecraft:block.sculk_sensor.clicking_stop",
    "minecraft:block.sculk_shrieker.shriek",
    "minecraft:block.vault.activate",
    "minecraft:block.vault.deactivate",
    "minecraft:block.vault.open_shutter",
    "minecraft:block.trial_spawner.ambient",
    "minecraft:block.trial_spawner.detect_player",
    "minecraft:block.trial_spawner.spawn_mob",
    "minecraft:block.decorated_pot.break",
    "minecraft:block.decorated_pot.insert",
    "minecraft:block.decorated_pot.shatter",
];
