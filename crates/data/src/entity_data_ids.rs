//! Synched-entity-data accessor and serializer wire IDs (Minecraft 26.4.1, protocol 779).
#![allow(non_snake_case, missing_docs)]

#[allow(non_snake_case)]
pub mod AbstractArrow {
pub const ID_FLAGS: u8 = 8;
pub const PIERCE_LEVEL: u8 = 9;
pub const IN_GROUND: u8 = 10;
}
#[allow(non_snake_case)]
pub mod AbstractBoat {
pub const DATA_ID_PADDLE_LEFT: u8 = 11;
pub const DATA_ID_PADDLE_RIGHT: u8 = 12;
pub const DATA_ID_BUBBLE_TIME: u8 = 13;
}
#[allow(non_snake_case)]
pub mod AbstractChestBoat {
}
#[allow(non_snake_case)]
pub mod AbstractChestedHorse {
pub const DATA_ID_CHEST: u8 = 19;
}
#[allow(non_snake_case)]
pub mod AbstractCow {
}
#[allow(non_snake_case)]
pub mod AbstractCubeMob {
pub const ID_SIZE: u8 = 18;
}
#[allow(non_snake_case)]
pub mod AbstractFish {
pub const FROM_BUCKET: u8 = 16;
}
#[allow(non_snake_case)]
pub mod AbstractGolem {
}
#[allow(non_snake_case)]
pub mod AbstractHorse {
pub const DATA_ID_FLAGS: u8 = 18;
}
#[allow(non_snake_case)]
pub mod AbstractHurtingProjectile {
}
#[allow(non_snake_case)]
pub mod AbstractIllager {
}
#[allow(non_snake_case)]
pub mod AbstractMinecart {
pub const DATA_ID_CUSTOM_DISPLAY_BLOCK: u8 = 11;
pub const DATA_ID_DISPLAY_OFFSET: u8 = 12;
}
#[allow(non_snake_case)]
pub mod AbstractMinecartContainer {
}
#[allow(non_snake_case)]
pub mod AbstractNautilus {
pub const DASH: u8 = 20;
}
#[allow(non_snake_case)]
pub mod AbstractPiglin {
pub const DATA_IMMUNE_TO_ZOMBIFICATION: u8 = 16;
}
#[allow(non_snake_case)]
pub mod AbstractSchoolingFish {
}
#[allow(non_snake_case)]
pub mod AbstractSkeleton {
}
#[allow(non_snake_case)]
pub mod AbstractThrownPotion {
}
#[allow(non_snake_case)]
pub mod AbstractVillager {
pub const DATA_UNHAPPY_COUNTER: u8 = 18;
}
#[allow(non_snake_case)]
pub mod AbstractWindCharge {
}
#[allow(non_snake_case)]
pub mod AgeableMob {
pub const DATA_BABY_ID: u8 = 16;
pub const AGE_LOCKED: u8 = 17;
}
#[allow(non_snake_case)]
pub mod AgeableWaterCreature {
}
#[allow(non_snake_case)]
pub mod Allay {
pub const DATA_DANCING: u8 = 16;
pub const DATA_CAN_DUPLICATE: u8 = 17;
}
#[allow(non_snake_case)]
pub mod AmbientCreature {
}
#[allow(non_snake_case)]
pub mod Animal {
}
#[allow(non_snake_case)]
pub mod AreaEffectCloud {
pub const DATA_RADIUS: u8 = 8;
pub const DATA_WAITING: u8 = 9;
pub const DATA_PARTICLE: u8 = 10;
}
#[allow(non_snake_case)]
pub mod Armadillo {
pub const ARMADILLO_STATE: u8 = 18;
}
#[allow(non_snake_case)]
pub mod ArmorStand {
pub const DATA_CLIENT_FLAGS: u8 = 15;
pub const DATA_HEAD_POSE: u8 = 16;
pub const DATA_BODY_POSE: u8 = 17;
pub const DATA_LEFT_ARM_POSE: u8 = 18;
pub const DATA_RIGHT_ARM_POSE: u8 = 19;
pub const DATA_LEFT_LEG_POSE: u8 = 20;
pub const DATA_RIGHT_LEG_POSE: u8 = 21;
}
#[allow(non_snake_case)]
pub mod Arrow {
pub const ID_EFFECT_COLOR: u8 = 11;
}
#[allow(non_snake_case)]
pub mod Avatar {
pub const DATA_PLAYER_MAIN_HAND: u8 = 15;
pub const DATA_PLAYER_MODE_CUSTOMISATION: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Axolotl {
pub const DATA_VARIANT: u8 = 18;
pub const DATA_PLAYING_DEAD: u8 = 19;
pub const FROM_BUCKET: u8 = 20;
}
#[allow(non_snake_case)]
pub mod Bat {
pub const DATA_ID_FLAGS: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Bee {
pub const DATA_FLAGS_ID: u8 = 18;
pub const DATA_ANGER_END_TIME: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Blaze {
pub const DATA_FLAGS_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod BlockAttachedEntity {
}
#[allow(non_snake_case)]
pub mod BlockDisplay {
pub const DATA_BLOCK_STATE_ID: u8 = 23;
}
#[allow(non_snake_case)]
pub mod Boat {
}
#[allow(non_snake_case)]
pub mod Bogged {
pub const DATA_SHEARED: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Breeze {
}
#[allow(non_snake_case)]
pub mod BreezeWindCharge {
}
#[allow(non_snake_case)]
pub mod Camel {
pub const DASH: u8 = 19;
pub const LAST_POSE_CHANGE_TICK: u8 = 20;
}
#[allow(non_snake_case)]
pub mod CamelHusk {
}
#[allow(non_snake_case)]
pub mod Cat {
pub const DATA_VARIANT_ID: u8 = 20;
pub const IS_LYING: u8 = 21;
pub const RELAX_STATE_ONE: u8 = 22;
pub const DATA_COLLAR_COLOR: u8 = 23;
pub const DATA_SOUND_VARIANT_ID: u8 = 24;
}
#[allow(non_snake_case)]
pub mod CaveSpider {
}
#[allow(non_snake_case)]
pub mod ChestBoat {
}
#[allow(non_snake_case)]
pub mod ChestRaft {
}
#[allow(non_snake_case)]
pub mod Chicken {
pub const DATA_VARIANT_ID: u8 = 18;
pub const DATA_SOUND_VARIANT_ID: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Cod {
}
#[allow(non_snake_case)]
pub mod CopperGolem {
pub const DATA_WEATHER_STATE: u8 = 16;
pub const COPPER_GOLEM_STATE: u8 = 17;
}
#[allow(non_snake_case)]
pub mod Cow {
pub const DATA_VARIANT_ID: u8 = 18;
pub const DATA_SOUND_VARIANT_ID: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Creaking {
pub const CAN_MOVE: u8 = 16;
pub const IS_ACTIVE: u8 = 17;
pub const IS_TEARING_DOWN: u8 = 18;
pub const HOME_POS: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Creeper {
pub const DATA_SWELL_DIR: u8 = 16;
pub const DATA_IS_POWERED: u8 = 17;
pub const DATA_IS_IGNITED: u8 = 18;
}
#[allow(non_snake_case)]
pub mod Cushion {
pub const DATA_COLOR: u8 = 8;
}
#[allow(non_snake_case)]
pub mod Display {
pub const DATA_TRANSFORMATION_INTERPOLATION_START_DELTA_TICKS_ID: u8 = 8;
pub const DATA_TRANSFORMATION_INTERPOLATION_DURATION_ID: u8 = 9;
pub const DATA_POS_ROT_INTERPOLATION_DURATION_ID: u8 = 10;
pub const DATA_TRANSLATION_ID: u8 = 11;
pub const DATA_SCALE_ID: u8 = 12;
pub const DATA_LEFT_ROTATION_ID: u8 = 13;
pub const DATA_RIGHT_ROTATION_ID: u8 = 14;
pub const DATA_BILLBOARD_RENDER_CONSTRAINTS_ID: u8 = 15;
pub const DATA_BRIGHTNESS_OVERRIDE_ID: u8 = 16;
pub const DATA_VIEW_RANGE_ID: u8 = 17;
pub const DATA_SHADOW_RADIUS_ID: u8 = 18;
pub const DATA_SHADOW_STRENGTH_ID: u8 = 19;
pub const DATA_WIDTH_ID: u8 = 20;
pub const DATA_HEIGHT_ID: u8 = 21;
pub const DATA_GLOW_COLOR_OVERRIDE_ID: u8 = 22;
}
#[allow(non_snake_case)]
pub mod Dolphin {
pub const GOT_FISH: u8 = 18;
pub const MOISTNESS_LEVEL: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Donkey {
}
#[allow(non_snake_case)]
pub mod DragonFireball {
}
#[allow(non_snake_case)]
pub mod Drowned {
}
#[allow(non_snake_case)]
pub mod ElderGuardian {
}
#[allow(non_snake_case)]
pub mod EndCrystal {
pub const DATA_BEAM_TARGET: u8 = 8;
pub const DATA_SHOW_BOTTOM: u8 = 9;
}
#[allow(non_snake_case)]
pub mod EnderDragon {
pub const DATA_PHASE: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Enderman {
pub const DATA_CARRY_STATE: u8 = 16;
pub const DATA_CREEPY: u8 = 17;
pub const DATA_STARED_AT: u8 = 18;
}
#[allow(non_snake_case)]
pub mod Endermite {
}
#[allow(non_snake_case)]
pub mod Entity {
pub const DATA_SHARED_FLAGS_ID: u8 = 0;
pub const DATA_AIR_SUPPLY_ID: u8 = 1;
pub const DATA_CUSTOM_NAME: u8 = 2;
pub const DATA_CUSTOM_NAME_VISIBLE: u8 = 3;
pub const DATA_SILENT: u8 = 4;
pub const DATA_NO_GRAVITY: u8 = 5;
pub const DATA_POSE: u8 = 6;
pub const DATA_TICKS_FROZEN: u8 = 7;
}
#[allow(non_snake_case)]
pub mod Evoker {
}
#[allow(non_snake_case)]
pub mod EvokerFangs {
}
#[allow(non_snake_case)]
pub mod ExperienceOrb {
pub const DATA_VALUE: u8 = 8;
}
#[allow(non_snake_case)]
pub mod EyeOfEnder {
pub const DATA_ITEM_STACK: u8 = 8;
}
#[allow(non_snake_case)]
pub mod FallingBlockEntity {
pub const DATA_START_POS: u8 = 8;
}
#[allow(non_snake_case)]
pub mod Fireball {
pub const DATA_ITEM_STACK: u8 = 8;
}
#[allow(non_snake_case)]
pub mod FireworkRocketEntity {
pub const DATA_ID_FIREWORKS_ITEM: u8 = 8;
pub const DATA_ATTACHED_TO_TARGET: u8 = 9;
pub const DATA_SHOT_AT_ANGLE: u8 = 10;
}
#[allow(non_snake_case)]
pub mod FishingHook {
pub const DATA_HOOKED_ENTITY: u8 = 8;
pub const DATA_BITING: u8 = 9;
}
#[allow(non_snake_case)]
pub mod Fox {
pub const DATA_TYPE_ID: u8 = 18;
pub const DATA_FLAGS_ID: u8 = 19;
pub const DATA_TRUSTED_ID_0: u8 = 20;
pub const DATA_TRUSTED_ID_1: u8 = 21;
}
#[allow(non_snake_case)]
pub mod Frog {
pub const DATA_VARIANT_ID: u8 = 18;
pub const DATA_TONGUE_TARGET_ID: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Frostbite {
}
#[allow(non_snake_case)]
pub mod Ghast {
pub const DATA_IS_CHARGING: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Giant {
}
#[allow(non_snake_case)]
pub mod GlowItemFrame {
}
#[allow(non_snake_case)]
pub mod GlowSquid {
pub const DATA_DARK_TICKS_REMAINING: u8 = 18;
}
#[allow(non_snake_case)]
pub mod Goat {
pub const DATA_IS_SCREAMING_GOAT: u8 = 18;
pub const DATA_HAS_LEFT_HORN: u8 = 19;
pub const DATA_HAS_RIGHT_HORN: u8 = 20;
}
#[allow(non_snake_case)]
pub mod Guardian {
pub const DATA_ID_MOVING: u8 = 16;
pub const DATA_ID_ATTACK_TARGET: u8 = 17;
}
#[allow(non_snake_case)]
pub mod HangingEntity {
pub const DATA_DIRECTION: u8 = 8;
}
#[allow(non_snake_case)]
pub mod HappyGhast {
pub const IS_LEASH_HOLDER: u8 = 18;
pub const STAYS_STILL: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Hoglin {
pub const DATA_IMMUNE_TO_ZOMBIFICATION: u8 = 18;
}
#[allow(non_snake_case)]
pub mod Horse {
pub const DATA_ID_TYPE_VARIANT: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Husk {
}
#[allow(non_snake_case)]
pub mod IceBall {
}
#[allow(non_snake_case)]
pub mod Illusioner {
}
#[allow(non_snake_case)]
pub mod Interaction {
pub const DATA_WIDTH_ID: u8 = 8;
pub const DATA_HEIGHT_ID: u8 = 9;
pub const DATA_RESPONSE_ID: u8 = 10;
}
#[allow(non_snake_case)]
pub mod IronGolem {
pub const DATA_FLAGS_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod ItemDisplay {
pub const DATA_ITEM_STACK_ID: u8 = 23;
pub const DATA_ITEM_DISPLAY_ID: u8 = 24;
}
#[allow(non_snake_case)]
pub mod ItemEntity {
pub const DATA_ITEM: u8 = 8;
}
#[allow(non_snake_case)]
pub mod ItemFrame {
pub const DATA_ITEM: u8 = 9;
pub const DATA_ROTATION: u8 = 10;
}
#[allow(non_snake_case)]
pub mod LargeFireball {
}
#[allow(non_snake_case)]
pub mod LeashFenceKnotEntity {
}
#[allow(non_snake_case)]
pub mod LightningBolt {
}
#[allow(non_snake_case)]
pub mod LivingEntity {
pub const DATA_LIVING_ENTITY_FLAGS: u8 = 8;
pub const DATA_HEALTH_ID: u8 = 9;
pub const DATA_EFFECT_PARTICLES: u8 = 10;
pub const DATA_EFFECT_AMBIENCE_ID: u8 = 11;
pub const DATA_ARROW_COUNT_ID: u8 = 12;
pub const DATA_STINGER_COUNT_ID: u8 = 13;
pub const SLEEPING_POS_ID: u8 = 14;
}
#[allow(non_snake_case)]
pub mod Llama {
pub const DATA_STRENGTH_ID: u8 = 20;
pub const DATA_VARIANT_ID: u8 = 21;
}
#[allow(non_snake_case)]
pub mod LlamaSpit {
}
#[allow(non_snake_case)]
pub mod MagmaCube {
}
#[allow(non_snake_case)]
pub mod Mannequin {
pub const DATA_PROFILE: u8 = 17;
pub const DATA_IMMOVABLE: u8 = 18;
pub const DATA_DESCRIPTION: u8 = 19;
}
#[allow(non_snake_case)]
pub mod Marker {
}
#[allow(non_snake_case)]
pub mod Minecart {
}
#[allow(non_snake_case)]
pub mod MinecartChest {
}
#[allow(non_snake_case)]
pub mod MinecartCommandBlock {
pub const DATA_ID_COMMAND_NAME: u8 = 13;
pub const DATA_ID_LAST_OUTPUT: u8 = 14;
}
#[allow(non_snake_case)]
pub mod MinecartFurnace {
pub const DATA_ID_FUEL: u8 = 13;
}
#[allow(non_snake_case)]
pub mod MinecartHopper {
}
#[allow(non_snake_case)]
pub mod MinecartSpawner {
}
#[allow(non_snake_case)]
pub mod MinecartTNT {
}
#[allow(non_snake_case)]
pub mod Mob {
pub const DATA_MOB_FLAGS_ID: u8 = 15;
}
#[allow(non_snake_case)]
pub mod Monster {
}
#[allow(non_snake_case)]
pub mod Mule {
}
#[allow(non_snake_case)]
pub mod MushroomCow {
pub const DATA_TYPE: u8 = 18;
}
#[allow(non_snake_case)]
pub mod Nautilus {
}
#[allow(non_snake_case)]
pub mod Ocelot {
pub const DATA_TRUSTING: u8 = 18;
}
#[allow(non_snake_case)]
pub mod OminousItemSpawner {
pub const DATA_ITEM: u8 = 8;
}
#[allow(non_snake_case)]
pub mod Painting {
pub const DATA_PAINTING_VARIANT_ID: u8 = 9;
}
#[allow(non_snake_case)]
pub mod Panda {
pub const UNHAPPY_COUNTER: u8 = 18;
pub const SNEEZE_COUNTER: u8 = 19;
pub const EAT_COUNTER: u8 = 20;
pub const MAIN_GENE_ID: u8 = 21;
pub const HIDDEN_GENE_ID: u8 = 22;
pub const DATA_ID_FLAGS: u8 = 23;
}
#[allow(non_snake_case)]
pub mod Parched {
}
#[allow(non_snake_case)]
pub mod Parrot {
pub const DATA_VARIANT_ID: u8 = 20;
}
#[allow(non_snake_case)]
pub mod PathfinderMob {
}
#[allow(non_snake_case)]
pub mod PatrollingMonster {
}
#[allow(non_snake_case)]
pub mod Phantom {
pub const ID_SIZE: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Pig {
pub const DATA_BOOST_TIME: u8 = 18;
pub const DATA_VARIANT_ID: u8 = 19;
pub const DATA_SOUND_VARIANT_ID: u8 = 20;
}
#[allow(non_snake_case)]
pub mod Piglin {
pub const DATA_BABY_ID: u8 = 17;
pub const DATA_IS_CHARGING_CROSSBOW: u8 = 18;
pub const DATA_IS_DANCING: u8 = 19;
}
#[allow(non_snake_case)]
pub mod PiglinBrute {
}
#[allow(non_snake_case)]
pub mod Pillager {
pub const IS_CHARGING_CROSSBOW: u8 = 17;
}
#[allow(non_snake_case)]
pub mod Player {
pub const DATA_PLAYER_ABSORPTION_ID: u8 = 17;
pub const DATA_SCORE_ID: u8 = 18;
pub const DATA_SHOULDER_PARROT_LEFT: u8 = 19;
pub const DATA_SHOULDER_PARROT_RIGHT: u8 = 20;
}
#[allow(non_snake_case)]
pub mod PolarBear {
pub const DATA_STANDING_ID: u8 = 18;
}
#[allow(non_snake_case)]
pub mod PrimedTnt {
pub const DATA_FUSE_ID: u8 = 8;
pub const DATA_BLOCK_STATE_ID: u8 = 9;
}
#[allow(non_snake_case)]
pub mod Projectile {
}
#[allow(non_snake_case)]
pub mod Pufferfish {
pub const PUFF_STATE: u8 = 17;
}
#[allow(non_snake_case)]
pub mod Rabbit {
pub const DATA_TYPE_ID: u8 = 18;
}
#[allow(non_snake_case)]
pub mod Raft {
}
#[allow(non_snake_case)]
pub mod Raider {
pub const IS_CELEBRATING: u8 = 16;
}
#[allow(non_snake_case)]
pub mod RangedZombie {
}
#[allow(non_snake_case)]
pub mod Ravager {
}
#[allow(non_snake_case)]
pub mod Salmon {
pub const DATA_TYPE: u8 = 17;
}
#[allow(non_snake_case)]
pub mod Sheep {
pub const DATA_WOOL_ID: u8 = 18;
}
#[allow(non_snake_case)]
pub mod ShoulderRidingEntity {
}
#[allow(non_snake_case)]
pub mod Shulker {
pub const DATA_ATTACH_FACE_ID: u8 = 16;
pub const DATA_PEEK_ID: u8 = 17;
pub const DATA_COLOR_ID: u8 = 18;
}
#[allow(non_snake_case)]
pub mod ShulkerBullet {
}
#[allow(non_snake_case)]
pub mod Silverfish {
}
#[allow(non_snake_case)]
pub mod Skeleton {
pub const DATA_STRAY_CONVERSION_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod SkeletonHorse {
}
#[allow(non_snake_case)]
pub mod Slime {
}
#[allow(non_snake_case)]
pub mod SmallFireball {
}
#[allow(non_snake_case)]
pub mod Sniffer {
pub const DATA_STATE: u8 = 18;
pub const DATA_DROP_SEED_AT_TICK: u8 = 19;
}
#[allow(non_snake_case)]
pub mod SnowGolem {
pub const DATA_PUMPKIN_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Snowball {
}
#[allow(non_snake_case)]
pub mod SpectralArrow {
}
#[allow(non_snake_case)]
pub mod SpellcasterIllager {
pub const DATA_SPELL_CASTING_ID: u8 = 17;
}
#[allow(non_snake_case)]
pub mod Spider {
pub const DATA_FLAGS_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Squid {
}
#[allow(non_snake_case)]
pub mod Stray {
}
#[allow(non_snake_case)]
pub mod Strider {
pub const DATA_BOOST_TIME: u8 = 18;
pub const DATA_SUFFOCATING: u8 = 19;
}
#[allow(non_snake_case)]
pub mod SulfurCube {
pub const MAX_FUSE: u8 = 19;
pub const FROM_BUCKET: u8 = 20;
}
#[allow(non_snake_case)]
pub mod Tadpole {
pub const AGE_LOCKED: u8 = 17;
}
#[allow(non_snake_case)]
pub mod TamableAnimal {
pub const DATA_FLAGS_ID: u8 = 18;
pub const DATA_OWNERUUID_ID: u8 = 19;
}
#[allow(non_snake_case)]
pub mod TextDisplay {
pub const DATA_TEXT_ID: u8 = 23;
pub const DATA_LINE_WIDTH_ID: u8 = 24;
pub const DATA_BACKGROUND_COLOR_ID: u8 = 25;
pub const DATA_TEXT_OPACITY_ID: u8 = 26;
pub const DATA_STYLE_FLAGS_ID: u8 = 27;
}
#[allow(non_snake_case)]
pub mod ThrowableBallProjectile {
}
#[allow(non_snake_case)]
pub mod ThrowableItemProjectile {
pub const DATA_ITEM_STACK: u8 = 8;
}
#[allow(non_snake_case)]
pub mod ThrowableProjectile {
}
#[allow(non_snake_case)]
pub mod ThrownEgg {
}
#[allow(non_snake_case)]
pub mod ThrownEnderpearl {
}
#[allow(non_snake_case)]
pub mod ThrownExperienceBottle {
}
#[allow(non_snake_case)]
pub mod ThrownLingeringPotion {
}
#[allow(non_snake_case)]
pub mod ThrownSplashPotion {
}
#[allow(non_snake_case)]
pub mod ThrownTrident {
pub const ID_LOYALTY: u8 = 11;
pub const ID_FOIL: u8 = 12;
}
#[allow(non_snake_case)]
pub mod TraderLlama {
}
#[allow(non_snake_case)]
pub mod TropicalFish {
pub const DATA_ID_TYPE_VARIANT: u8 = 17;
}
#[allow(non_snake_case)]
pub mod Turtle {
pub const HAS_EGG: u8 = 18;
pub const LAYING_EGG: u8 = 19;
}
#[allow(non_snake_case)]
pub mod VehicleEntity {
pub const DATA_ID_HURT: u8 = 8;
pub const DATA_ID_HURTDIR: u8 = 9;
pub const DATA_ID_DAMAGE: u8 = 10;
}
#[allow(non_snake_case)]
pub mod Vex {
pub const DATA_FLAGS_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Villager {
pub const DATA_VILLAGER_DATA: u8 = 19;
pub const DATA_VILLAGER_DATA_FINALIZED: u8 = 20;
}
#[allow(non_snake_case)]
pub mod Vindicator {
}
#[allow(non_snake_case)]
pub mod WanderingTrader {
}
#[allow(non_snake_case)]
pub mod Warden {
pub const CLIENT_ANGER_LEVEL: u8 = 16;
}
#[allow(non_snake_case)]
pub mod WaterAnimal {
}
#[allow(non_snake_case)]
pub mod WindCharge {
}
#[allow(non_snake_case)]
pub mod Witch {
pub const DATA_USING_ITEM: u8 = 17;
}
#[allow(non_snake_case)]
pub mod WitherBoss {
pub const DATA_TARGET_A: u8 = 16;
pub const DATA_TARGET_B: u8 = 17;
pub const DATA_TARGET_C: u8 = 18;
pub const DATA_ID_INV: u8 = 19;
}
#[allow(non_snake_case)]
pub mod WitherSkeleton {
}
#[allow(non_snake_case)]
pub mod WitherSkull {
pub const DATA_DANGEROUS: u8 = 8;
}
#[allow(non_snake_case)]
pub mod Wolf {
pub const DATA_INTERESTED_ID: u8 = 20;
pub const DATA_COLLAR_COLOR: u8 = 21;
pub const DATA_ANGER_END_TIME: u8 = 22;
pub const DATA_VARIANT_ID: u8 = 23;
pub const DATA_SOUND_VARIANT_ID: u8 = 24;
}
#[allow(non_snake_case)]
pub mod Zoglin {
pub const DATA_BABY_ID: u8 = 16;
}
#[allow(non_snake_case)]
pub mod Zombie {
pub const DATA_BABY_ID: u8 = 16;
pub const DATA_SPECIAL_TYPE_ID: u8 = 17;
pub const DATA_DROWNED_CONVERSION_ID: u8 = 18;
pub const DATA_FROSTBITE_CONVERSION_ID: u8 = 19;
}
#[allow(non_snake_case)]
pub mod ZombieHorse {
}
#[allow(non_snake_case)]
pub mod ZombieNautilus {
pub const DATA_VARIANT_ID: u8 = 21;
}
#[allow(non_snake_case)]
pub mod ZombieVillager {
pub const DATA_CONVERTING_ID: u8 = 20;
pub const DATA_VILLAGER_DATA: u8 = 21;
pub const DATA_VILLAGER_DATA_FINALIZED: u8 = 22;
}
#[allow(non_snake_case)]
pub mod ZombifiedPiglin {
}
pub mod serializer {
pub const ARMADILLO_STATE: i32 = 36;
pub const BLOCK_POS: i32 = 10;
pub const BLOCK_STATE: i32 = 14;
pub const BOOLEAN: i32 = 8;
pub const BYTE: i32 = 0;
pub const CAT_SOUND_VARIANT: i32 = 22;
pub const CAT_VARIANT: i32 = 21;
pub const CHICKEN_SOUND_VARIANT: i32 = 31;
pub const CHICKEN_VARIANT: i32 = 30;
pub const COMPONENT: i32 = 5;
pub const COPPER_GOLEM_STATE: i32 = 37;
pub const COW_SOUND_VARIANT: i32 = 24;
pub const COW_VARIANT: i32 = 23;
pub const DIRECTION: i32 = 12;
pub const DYE_COLOR: i32 = 43;
pub const FLOAT: i32 = 3;
pub const FROG_VARIANT: i32 = 27;
pub const HUMANOID_ARM: i32 = 42;
pub const INT: i32 = 1;
pub const ITEM_STACK: i32 = 7;
pub const LONG: i32 = 2;
pub const OPTIONAL_BLOCK_POS: i32 = 11;
pub const OPTIONAL_BLOCK_STATE: i32 = 15;
pub const OPTIONAL_COMPONENT: i32 = 6;
pub const OPTIONAL_GLOBAL_POS: i32 = 33;
pub const OPTIONAL_LIVING_ENTITY_REFERENCE: i32 = 13;
pub const OPTIONAL_UNSIGNED_INT: i32 = 19;
pub const PAINTING_VARIANT: i32 = 34;
pub const PARTICLE: i32 = 16;
pub const PARTICLES: i32 = 17;
pub const PIG_SOUND_VARIANT: i32 = 29;
pub const PIG_VARIANT: i32 = 28;
pub const POSE: i32 = 20;
pub const QUATERNION: i32 = 40;
pub const RESOLVABLE_PROFILE: i32 = 41;
pub const ROTATIONS: i32 = 9;
pub const SNIFFER_STATE: i32 = 35;
pub const STRING: i32 = 4;
pub const VECTOR3: i32 = 39;
pub const VILLAGER_DATA: i32 = 18;
pub const WEATHERING_COPPER_STATE: i32 = 38;
pub const WOLF_SOUND_VARIANT: i32 = 26;
pub const WOLF_VARIANT: i32 = 25;
pub const ZOMBIE_NAUTILUS_VARIANT: i32 = 32;
}
