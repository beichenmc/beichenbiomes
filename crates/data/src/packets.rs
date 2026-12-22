//! Packet protocol ids for every state/direction (Minecraft 26.4.1, protocol 779).
//!
//! Constants are named after the packet's resource path in upper snake case:
//! `minecraft:level_chunk_with_light` -> `packets::play::clientbound::LEVEL_CHUNK_WITH_LIGHT`.

#![allow(missing_docs)]

pub mod configuration {
pub mod clientbound {
pub const COOKIE_REQUEST: i32 = 0;
pub const CUSTOM_PAYLOAD: i32 = 1;
pub const DISCONNECT: i32 = 2;
pub const FINISH_CONFIGURATION: i32 = 3;
pub const KEEP_ALIVE: i32 = 4;
pub const PING: i32 = 5;
pub const RESET_CHAT: i32 = 6;
pub const REGISTRY_DATA: i32 = 7;
pub const RESOURCE_PACK_POP: i32 = 8;
pub const RESOURCE_PACK_PUSH: i32 = 9;
pub const POST_EFFECTS: i32 = 10;
pub const STORE_COOKIE: i32 = 11;
pub const TRANSFER: i32 = 12;
pub const UPDATE_ENABLED_FEATURES: i32 = 13;
pub const UPDATE_TAGS: i32 = 14;
pub const SELECT_KNOWN_PACKS: i32 = 15;
pub const CUSTOM_REPORT_DETAILS: i32 = 16;
pub const SERVER_LINKS: i32 = 17;
pub const CLEAR_DIALOG: i32 = 18;
pub const SHOW_DIALOG: i32 = 19;
pub const CODE_OF_CONDUCT: i32 = 20;
pub const COMMANDS: i32 = 21;
}
pub mod serverbound {
pub const CLIENT_INFORMATION: i32 = 0;
pub const COOKIE_RESPONSE: i32 = 1;
pub const CUSTOM_PAYLOAD: i32 = 2;
pub const FINISH_CONFIGURATION: i32 = 3;
pub const KEEP_ALIVE: i32 = 4;
pub const PONG: i32 = 5;
pub const RESOURCE_PACK: i32 = 6;
pub const SELECT_KNOWN_PACKS: i32 = 7;
pub const CUSTOM_CLICK_ACTION: i32 = 8;
pub const ACCEPT_CODE_OF_CONDUCT: i32 = 9;
}
}
pub mod handshake {
pub mod clientbound {
}
pub mod serverbound {
pub const INTENTION: i32 = 0;
}
}
pub mod login {
pub mod clientbound {
pub const LOGIN_DISCONNECT: i32 = 0;
pub const KEY: i32 = 1;
pub const LOGIN_FINISHED: i32 = 2;
pub const SETUP_COMPRESSION: i32 = 3;
pub const CUSTOM_QUERY: i32 = 4;
pub const COOKIE_REQUEST: i32 = 5;
pub const APPLY_OPTIONS: i32 = 6;
}
pub mod serverbound {
pub const HELLO: i32 = 0;
pub const KEY: i32 = 1;
pub const CUSTOM_QUERY_ANSWER: i32 = 2;
pub const LOGIN_ACKNOWLEDGED: i32 = 3;
pub const COOKIE_RESPONSE: i32 = 4;
pub const OPTIONS_APPLIED: i32 = 5;
}
}
pub mod play {
pub mod clientbound {
pub const BUNDLE_DELIMITER: i32 = 0;
pub const ADD_ENTITY: i32 = 1;
pub const ADD_ENTITY_MOTION: i32 = 2;
pub const ANIMATE: i32 = 3;
pub const AWARD_STATS: i32 = 4;
pub const BLOCK_CHANGED_ACK: i32 = 5;
pub const BLOCK_DESTRUCTION: i32 = 6;
pub const BLOCK_ENTITY_DATA: i32 = 7;
pub const BLOCK_EVENT: i32 = 8;
pub const BLOCK_UPDATE: i32 = 9;
pub const BOSS_EVENT: i32 = 10;
pub const CHANGE_DIFFICULTY: i32 = 11;
pub const CHUNK_BATCH_FINISHED: i32 = 12;
pub const CHUNK_BATCH_START: i32 = 13;
pub const CHUNKS_BIOMES: i32 = 14;
pub const CLEAR_TITLES: i32 = 15;
pub const COMMAND_SUGGESTIONS: i32 = 16;
pub const COMMANDS: i32 = 17;
pub const CONTAINER_CLOSE: i32 = 18;
pub const CONTAINER_SET_CONTENT: i32 = 19;
pub const CONTAINER_SET_DATA: i32 = 20;
pub const CONTAINER_SET_SLOT: i32 = 21;
pub const COOKIE_REQUEST: i32 = 22;
pub const COOLDOWN: i32 = 23;
pub const CUSTOM_CHAT_COMPLETIONS: i32 = 24;
pub const CUSTOM_PAYLOAD: i32 = 25;
pub const DAMAGE_EVENT: i32 = 26;
pub const DEBUG_BLOCK_VALUE: i32 = 27;
pub const DEBUG_CHUNK_VALUE: i32 = 28;
pub const DEBUG_ENTITY_VALUE: i32 = 29;
pub const DEBUG_EVENT: i32 = 30;
pub const DEBUG_SAMPLE: i32 = 31;
pub const DELETE_CHAT: i32 = 32;
pub const DISCONNECT: i32 = 33;
pub const DISGUISED_CHAT: i32 = 34;
pub const ENTITY_EVENT: i32 = 35;
pub const ENTITY_POSITION_SYNC: i32 = 36;
pub const EXPLODE: i32 = 37;
pub const ADD_TRANSIENT_BLOCK: i32 = 38;
pub const FORGET_LEVEL_CHUNK: i32 = 39;
pub const GAME_EVENT: i32 = 40;
pub const GAME_RULE_VALUES: i32 = 41;
pub const GAME_TEST_HIGHLIGHT_POS: i32 = 42;
pub const MOUNT_SCREEN_OPEN: i32 = 43;
pub const HURT_ANIMATION: i32 = 44;
pub const INITIALIZE_BORDER: i32 = 45;
pub const KEEP_ALIVE: i32 = 46;
pub const LEVEL_CHUNK_WITH_LIGHT: i32 = 47;
pub const LEVEL_EVENT: i32 = 48;
pub const LEVEL_PARTICLES: i32 = 49;
pub const LIGHT_UPDATE: i32 = 50;
pub const LOGIN: i32 = 51;
pub const LOW_DISK_SPACE_WARNING: i32 = 52;
pub const MAP_ITEM_DATA: i32 = 53;
pub const MERCHANT_OFFERS: i32 = 54;
pub const MOVE_ENTITY_POS: i32 = 55;
pub const MOVE_ENTITY_POS_ROT: i32 = 56;
pub const MOVE_MINECART_ALONG_TRACK: i32 = 57;
pub const MOVE_ENTITY_ROT: i32 = 58;
pub const MOVE_VEHICLE: i32 = 59;
pub const OPEN_BOOK: i32 = 60;
pub const OPEN_SCREEN: i32 = 61;
pub const OPEN_SIGN_EDITOR: i32 = 62;
pub const PING: i32 = 63;
pub const PONG_RESPONSE: i32 = 64;
pub const PLACE_GHOST_RECIPE: i32 = 65;
pub const PLAYER_ABILITIES: i32 = 66;
pub const PLAYER_CHAT: i32 = 67;
pub const PLAYER_COMBAT_END: i32 = 68;
pub const PLAYER_COMBAT_ENTER: i32 = 69;
pub const PLAYER_COMBAT_KILL: i32 = 70;
pub const PLAYER_INFO_REMOVE: i32 = 71;
pub const PLAYER_INFO_UPDATE: i32 = 72;
pub const PLAYER_LOOK_AT: i32 = 73;
pub const PLAYER_POSITION: i32 = 74;
pub const PLAYER_ROTATION: i32 = 75;
pub const RECIPE_BOOK_ADD: i32 = 76;
pub const RECIPE_BOOK_REMOVE: i32 = 77;
pub const RECIPE_BOOK_SETTINGS: i32 = 78;
pub const REMOVE_ENTITIES: i32 = 79;
pub const REMOVE_MOB_EFFECT: i32 = 80;
pub const RESET_SCORE: i32 = 81;
pub const RESOURCE_PACK_POP: i32 = 82;
pub const RESOURCE_PACK_PUSH: i32 = 83;
pub const POST_EFFECTS: i32 = 84;
pub const RESPAWN: i32 = 85;
pub const ROTATE_HEAD: i32 = 86;
pub const SECTION_BLOCKS_UPDATE: i32 = 87;
pub const SELECT_ADVANCEMENTS_TAB: i32 = 88;
pub const SERVER_DATA: i32 = 89;
pub const SET_ACTION_BAR_TEXT: i32 = 90;
pub const SET_BORDER_CENTER: i32 = 91;
pub const SET_BORDER_LERP_SIZE: i32 = 92;
pub const SET_BORDER_SIZE: i32 = 93;
pub const SET_BORDER_WARNING_DELAY: i32 = 94;
pub const SET_BORDER_WARNING_DISTANCE: i32 = 95;
pub const SET_CAMERA: i32 = 96;
pub const SET_CHUNK_CACHE_CENTER: i32 = 97;
pub const SET_CHUNK_CACHE_RADIUS: i32 = 98;
pub const SET_CURSOR_ITEM: i32 = 99;
pub const SET_DEFAULT_SPAWN_POSITION: i32 = 100;
pub const SET_DISPLAY_OBJECTIVE: i32 = 101;
pub const SET_ENTITY_DATA: i32 = 102;
pub const SET_ENTITY_LINK: i32 = 103;
pub const SET_ENTITY_MOTION: i32 = 104;
pub const SET_EQUIPMENT: i32 = 105;
pub const SET_EXPERIENCE: i32 = 106;
pub const SET_HEALTH: i32 = 107;
pub const SET_HELD_SLOT: i32 = 108;
pub const SET_OBJECTIVE: i32 = 109;
pub const SET_PASSENGERS: i32 = 110;
pub const SET_PLAYER_INVENTORY: i32 = 111;
pub const SET_PLAYER_TEAM: i32 = 112;
pub const SET_SCORE: i32 = 113;
pub const SET_SIMULATION_DISTANCE: i32 = 114;
pub const SET_SUBTITLE_TEXT: i32 = 115;
pub const SET_TIME: i32 = 116;
pub const SET_TITLE_TEXT: i32 = 117;
pub const SET_TITLES_ANIMATION: i32 = 118;
pub const SOUND_ENTITY: i32 = 119;
pub const SOUND: i32 = 120;
pub const START_CONFIGURATION: i32 = 121;
pub const STOP_SOUND: i32 = 122;
pub const STORE_COOKIE: i32 = 123;
pub const SWING_ANIMATION: i32 = 124;
pub const SYSTEM_CHAT: i32 = 125;
pub const TAB_LIST: i32 = 126;
pub const TAG_QUERY: i32 = 127;
pub const TAKE_ITEM_ENTITY: i32 = 128;
pub const TELEPORT_ENTITY: i32 = 129;
pub const TEST_INSTANCE_BLOCK_STATUS: i32 = 130;
pub const TICKING_STATE: i32 = 131;
pub const TICKING_STEP: i32 = 132;
pub const TRANSFER: i32 = 133;
pub const UPDATE_ADVANCEMENTS: i32 = 134;
pub const UPDATE_ATTRIBUTES: i32 = 135;
pub const UPDATE_MOB_EFFECT: i32 = 136;
pub const UPDATE_RECIPES: i32 = 137;
pub const UPDATE_TAGS: i32 = 138;
pub const PROJECTILE_POWER: i32 = 139;
pub const CUSTOM_REPORT_DETAILS: i32 = 140;
pub const SERVER_LINKS: i32 = 141;
pub const WAYPOINT: i32 = 142;
pub const CLEAR_DIALOG: i32 = 143;
pub const SHOW_DIALOG: i32 = 144;
}
pub mod serverbound {
pub const ACCEPT_TELEPORTATION: i32 = 0;
pub const ATTACK: i32 = 1;
pub const BLOCK_ENTITY_TAG_QUERY: i32 = 2;
pub const BUNDLE_ITEM_SELECTED: i32 = 3;
pub const CHANGE_DIFFICULTY: i32 = 4;
pub const CHANGE_GAME_MODE: i32 = 5;
pub const CHAT_ACK: i32 = 6;
pub const CHAT_COMMAND: i32 = 7;
pub const CHAT_COMMAND_SIGNED: i32 = 8;
pub const CHAT: i32 = 9;
pub const CHAT_SESSION_UPDATE: i32 = 10;
pub const CHUNK_BATCH_RECEIVED: i32 = 11;
pub const CLIENT_COMMAND: i32 = 12;
pub const CLIENT_TICK_END: i32 = 13;
pub const CLIENT_INFORMATION: i32 = 14;
pub const COMMAND_SUGGESTION: i32 = 15;
pub const CONFIGURATION_ACKNOWLEDGED: i32 = 16;
pub const CONTAINER_BUTTON_CLICK: i32 = 17;
pub const CONTAINER_CLICK: i32 = 18;
pub const CONTAINER_CLOSE: i32 = 19;
pub const CONTAINER_SLOT_STATE_CHANGED: i32 = 20;
pub const COOKIE_RESPONSE: i32 = 21;
pub const CUSTOM_PAYLOAD: i32 = 22;
pub const DEBUG_SUBSCRIPTION_REQUEST: i32 = 23;
pub const EDIT_BOOK: i32 = 24;
pub const ENTITY_TAG_QUERY: i32 = 25;
pub const INTERACT: i32 = 26;
pub const JIGSAW_GENERATE: i32 = 27;
pub const KEEP_ALIVE: i32 = 28;
pub const LOCK_DIFFICULTY: i32 = 29;
pub const MOVE_PLAYER_POS: i32 = 30;
pub const MOVE_PLAYER_POS_ROT: i32 = 31;
pub const MOVE_PLAYER_ROT: i32 = 32;
pub const MOVE_PLAYER_STATUS_ONLY: i32 = 33;
pub const MOVE_VEHICLE: i32 = 34;
pub const PADDLE_BOAT: i32 = 35;
pub const PICK_ITEM_FROM_BLOCK: i32 = 36;
pub const PICK_ITEM_FROM_ENTITY: i32 = 37;
pub const PING_REQUEST: i32 = 38;
pub const PLACE_RECIPE: i32 = 39;
pub const PLAYER_ABILITIES: i32 = 40;
pub const PLAYER_ACTION: i32 = 41;
pub const PLAYER_COMMAND: i32 = 42;
pub const PLAYER_INPUT: i32 = 43;
pub const PLAYER_LOADED: i32 = 44;
pub const PONG: i32 = 45;
pub const PUNCH: i32 = 46;
pub const RECIPE_BOOK_CHANGE_SETTINGS: i32 = 47;
pub const RECIPE_BOOK_SEEN_RECIPE: i32 = 48;
pub const RENAME_ITEM: i32 = 49;
pub const RESOURCE_PACK: i32 = 50;
pub const SEEN_ADVANCEMENTS: i32 = 51;
pub const SELECT_TRADE: i32 = 52;
pub const SET_BEACON: i32 = 53;
pub const SET_CARRIED_ITEM: i32 = 54;
pub const SET_COMMAND_BLOCK: i32 = 55;
pub const SET_COMMAND_MINECART: i32 = 56;
pub const SET_CREATIVE_MODE_SLOT: i32 = 57;
pub const SET_GAME_RULE: i32 = 58;
pub const SET_JIGSAW_BLOCK: i32 = 59;
pub const SET_STRUCTURE_BLOCK: i32 = 60;
pub const SET_TEST_BLOCK: i32 = 61;
pub const SIGN_UPDATE: i32 = 62;
pub const SPECTATOR_ACTION: i32 = 63;
pub const TELEPORT_TO_ENTITY: i32 = 64;
pub const TEST_INSTANCE_BLOCK_ACTION: i32 = 65;
pub const USE_ITEM_ON: i32 = 66;
pub const USE_ITEM: i32 = 67;
pub const CUSTOM_CLICK_ACTION: i32 = 68;
}
}
pub mod status {
pub mod clientbound {
pub const STATUS_RESPONSE: i32 = 0;
pub const PONG_RESPONSE: i32 = 1;
}
pub mod serverbound {
pub const STATUS_REQUEST: i32 = 0;
pub const PING_REQUEST: i32 = 1;
}
}
