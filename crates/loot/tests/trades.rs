//! Trade registry + offer-generation acceptance (M6).
//!
//! Vanilla anchors: `VillagerTrade.getOffer` (`VillagerTrade`),
//! `AbstractVillager.addOffersFromItemListingsWithoutDuplicates`
//! (`AbstractVillager`), `MerchantOffer.STREAM_CODEC`
//! (`MerchantOffer`).

use mc_loot::trade_registry;
use mc_protocol::item::{DataComponent, MerchantOffer, MerchantOffers};
use mc_protocol::{Decode, Encode};
use rand::rngs::StdRng;
use rand::SeedableRng;

fn rng(seed: u64) -> StdRng {
    StdRng::seed_from_u64(seed)
}

fn reg() -> &'static mc_loot::TradeRegistry {
    match trade_registry() {
        Some(r) => r,
        None => panic!(
            "trade registry parses every trade file: {}",
            mc_loot::trade_registry_error().unwrap_or("(no error recorded)")
        ),
    }
}

/// Every vanilla trade file parses (388 trades, 68 sets) — a parse failure in
/// any single one is a hard error in `TradeRegistry::parse`.
#[test]
fn trade_registry_covers_every_vanilla_trade() {
    let reg = reg();
    let mut sets = 0;
    for profession in [
        "armorer", "butcher", "cartographer", "cleric", "farmer", "fisherman",
        "fletcher", "leatherworker", "librarian", "mason", "shepherd", "toolsmith",
        "weaponsmith",
    ] {
        for level in 1..=5 {
            let name = format!("minecraft:{profession}/level_{level}");
            assert!(
                reg.offers(&name, None, &mut rng(1), &mut mc_loot::NoOrigin).len() <= 5,
                "{name} resolves"
            );
            sets += 1;
        }
    }
    assert_eq!(sets, 65, "13 professions x 5 levels");
    for set in [
        "minecraft:wandering_trader/buying",
        "minecraft:wandering_trader/common",
        "minecraft:wandering_trader/uncommon",
    ] {
        let offers = reg.offers(set, None, &mut rng(2), &mut mc_loot::NoOrigin);
        assert!(!offers.is_empty(), "{set} offers generated");
    }
}

/// A librarian's level-1 set: two of the three vanilla trades, both
/// generatable, deterministic for a fixed seed.
#[test]
fn librarian_level_1_offers_two_trades() {
    let reg = reg();
    let mut a = rng(11);
    let mut b = rng(11);
    let offers = reg.offers("minecraft:librarian/level_1", Some("minecraft:plains"), &mut a, &mut mc_loot::NoOrigin);
    let again = reg.offers("minecraft:librarian/level_1", Some("minecraft:plains"), &mut b, &mut mc_loot::NoOrigin);
    assert_eq!(offers.len(), 2, "trade_set amount = 2, no duplicates");
    assert_eq!(
        offers.iter().map(offer_key).collect::<Vec<_>>(),
        again.iter().map(offer_key).collect::<Vec<_>>(),
        "same seed → same offers"
    );
    for offer in offers.iter() {
        assert!(!offer.result.is_empty(), "result non-empty");
        assert!(offer.get_cost_a().count >= 1, "cost >= 1");
        assert!(offer.max_uses >= 1);
    }
    // Every librarian level-1 trade either buys paper or costs emeralds.
    for offer in offers.iter() {
        let a = offer.get_cost_a().item.name();
        assert!(
            a == "minecraft:emerald" || a == "minecraft:paper",
            "unexpected level-1 cost item {a}"
        );
    }
}

/// The enchanted-book trade (`enchant_randomly` + `filtered`
/// `stored_enchantments` + `discard`): when it is offered, the book carries
/// `stored_enchantments` (not `enchantments`) and an `additional_trade_cost`
/// emerald price.
#[test]
fn enchanted_book_trade_uses_stored_enchantments() {
    let reg = reg();
    let book_offer = (0..64)
        .find_map(|seed| {
            let offers = reg.offers("minecraft:librarian/level_1", Some("minecraft:plains"), &mut rng(seed), &mut mc_loot::NoOrigin);
            offers
                .iter()
                .find(|o| o.result.item.name() == "minecraft:enchanted_book")
                .cloned()
        })
        .expect("the enchanted-book trade is offered for some seed");
    let stored = book_offer
        .result
        .patch
        .get_named("stored_enchantments");
    assert!(
        matches!(stored, Some(DataComponent::Enchantments(list)) if !list.is_empty()),
        "enchanted book carries stored_enchantments: {stored:?}"
    );
    assert!(
        book_offer.result.patch.get_named("enchantments").is_none(),
        "an enchanted book must not use the plain `enchantments` component"
    );
    assert_eq!(
        book_offer.get_cost_a().item.name(),
        "minecraft:emerald",
        "the book trade's cost is the additional-trade-cost emeralds"
    );
    assert!(
        book_offer.get_cost_a().count >= 5,
        "additional cost 2 + r(5 + level*10) + 3*level, got {}",
        book_offer.get_cost_a().count
    );
    assert_eq!(book_offer.get_cost_b().item.name(), "minecraft:book", "buyB is a book");
}

/// `enchant_with_levels` (weaponsmith level 1's enchanted iron sword): the
/// result carries `enchantments` and the emerald cost includes the rolled
/// level cost (`2 + levels`, levels uniform 5..=19).
#[test]
fn enchant_with_levels_trade_prices_by_rolled_level() {
    let reg = reg();
    let sword = (0..64)
        .find_map(|seed| {
            let offers = reg.offers("minecraft:weaponsmith/level_1", Some("minecraft:plains"), &mut rng(seed), &mut mc_loot::NoOrigin);
            offers
                .iter()
                .find(|o| o.result.item.name() == "minecraft:iron_sword")
                .cloned()
        })
        .expect("enchanted iron sword offered for some seed");
    assert!(
        matches!(sword.result.patch.get_named("enchantments"), Some(DataComponent::Enchantments(l)) if !l.is_empty()),
        "sword carries enchantments: {:?}",
        sword.result.patch.get_named("enchantments")
    );
    assert!(sword.result.patch.get_named("stored_enchantments").is_none());
    let cost = sword.get_cost_a().count;
    assert!(
        (7..=21).contains(&cost),
        "cost = 2 (base) + levels(5..=19), got {cost}"
    );
}

/// `merchant_predicate` filtering: the cartographer swamp banner is offered
/// only to swamp villagers (and the plains variant picks other trades).
#[test]
fn merchant_predicate_limits_trades_by_villager_variant() {
    let reg = reg();
    let mut seen_black_banner_desert = false;
    let mut seen_black_banner_swamp = false;
    for seed in 0..32 {
        for (variant, seen) in [
            ("minecraft:desert", &mut seen_black_banner_desert),
            ("minecraft:swamp", &mut seen_black_banner_swamp),
        ] {
            let offers = reg.offers("minecraft:cartographer/level_4", Some(variant), &mut rng(seed), &mut mc_loot::NoOrigin);
            for o in offers.iter() {
                if o.result.item.name() == "minecraft:black_banner" {
                    *seen = true;
                }
            }
        }
    }
    assert!(
        seen_black_banner_swamp,
        "swamp villagers are offered the black banner"
    );
    assert!(
        !seen_black_banner_desert,
        "desert villagers must never be offered the swamp-only black banner"
    );
}

/// `MerchantOffer.STREAM_CODEC` round trip (the packet body the client
/// decodes), and `MerchantOffers` list framing.
#[test]
fn merchant_offer_stream_round_trip() {
    let reg = reg();
    let offers = reg.offers("minecraft:librarian/level_1", Some("minecraft:plains"), &mut rng(3), &mut mc_loot::NoOrigin);
    let mut bytes = Vec::new();
    offers.encode(&mut bytes);
    let mut r = bytes.as_slice();
    let decoded = MerchantOffers::decode(&mut r).expect("decode");
    assert!(r.is_empty(), "whole payload consumed");
    assert_eq!(decoded.len(), offers.len());
    for (a, b) in offers.iter().zip(decoded.iter()) {
        assert_eq!(a.result.item, b.result.item);
        assert_eq!(a.result.count, b.result.count);
        assert_eq!(a.get_cost_a().count, b.get_cost_a().count);
        let mut single = Vec::new();
        a.encode(&mut single);
        let mut rs = single.as_slice();
        let one = MerchantOffer::decode(&mut rs).expect("single decode");
        assert_eq!(one.result.count, a.result.count);
        assert_eq!(one.max_uses, a.max_uses);
        assert_eq!(one.xp, a.xp);
    }
}

/// Offer identity for determinism comparisons.
fn offer_key(offer: &MerchantOffer) -> String {
    format!(
        "{}x{}|{}x{}->{}x{}|uses{}|xp{}",
        offer.get_cost_a().item.name(),
        offer.get_cost_a().count,
        offer.get_cost_b().item.name(),
        offer.get_cost_b().count,
        offer.result.item.name(),
        offer.result.count,
        offer.max_uses,
        offer.xp
    )
}

const PROFESSIONS: [&str; 13] = [
    "armorer", "butcher", "cartographer", "cleric", "farmer", "fisherman", "fletcher",
    "leatherworker", "librarian", "mason", "shepherd", "toolsmith", "weaponsmith",
];

const VILLAGER_VARIANTS: [&str; 7] = [
    "minecraft:plains",
    "minecraft:desert",
    "minecraft:jungle",
    "minecraft:savanna",
    "minecraft:snow",
    "minecraft:swamp",
    "minecraft:taiga",
];

/// Every `tags/villager_trade/**` pool exactly as 26.2 defines it — with
/// `#tag` references flattened (`TagLoader` expands nested tag references in
/// place before the `HolderSet` reaches `TradeSet.getTrades()`), every member
/// resolving to a registered `villager_trade`, and no raw reference left in
/// any list. The counts come from the vanilla 26.2 data-generator output
/// (`data/minecraft/tags/villager_trade/**` + `villager_trade/**`).
#[test]
fn every_level_tag_pool_matches_26_2() {
    let reg = reg();
    let golden: &[(&str, usize)] = &[
        ("minecraft:armorer/level_1", 5),
        ("minecraft:armorer/level_2", 4),
        ("minecraft:armorer/level_3", 5),
        ("minecraft:armorer/level_4", 2),
        ("minecraft:armorer/level_5", 2),
        ("minecraft:butcher/level_1", 4),
        ("minecraft:butcher/level_2", 3),
        ("minecraft:butcher/level_3", 2),
        ("minecraft:butcher/level_4", 1),
        ("minecraft:butcher/level_5", 1),
        ("minecraft:cartographer/level_1", 2),
        ("minecraft:cartographer/level_2", 8),
        ("minecraft:cartographer/level_3", 3),
        ("minecraft:cartographer/level_4", 16),
        ("minecraft:cartographer/level_5", 2),
        ("minecraft:cleric/level_1", 2),
        ("minecraft:cleric/level_2", 2),
        ("minecraft:cleric/level_3", 2),
        ("minecraft:cleric/level_4", 3),
        ("minecraft:cleric/level_5", 2),
        ("minecraft:common_smith/level_1", 1),
        ("minecraft:common_smith/level_2", 2),
        ("minecraft:common_smith/level_3", 0),
        ("minecraft:common_smith/level_4", 0),
        ("minecraft:common_smith/level_5", 0),
        ("minecraft:farmer/level_1", 5),
        ("minecraft:farmer/level_2", 3),
        ("minecraft:farmer/level_3", 2),
        ("minecraft:farmer/level_4", 2),
        ("minecraft:farmer/level_5", 2),
        ("minecraft:fisherman/level_1", 4),
        ("minecraft:fisherman/level_2", 3),
        ("minecraft:fisherman/level_3", 2),
        ("minecraft:fisherman/level_4", 1),
        ("minecraft:fisherman/level_5", 6),
        ("minecraft:fletcher/level_1", 3),
        ("minecraft:fletcher/level_2", 2),
        ("minecraft:fletcher/level_3", 2),
        ("minecraft:fletcher/level_4", 2),
        ("minecraft:fletcher/level_5", 3),
        ("minecraft:leatherworker/level_1", 3),
        ("minecraft:leatherworker/level_2", 3),
        ("minecraft:leatherworker/level_3", 2),
        ("minecraft:leatherworker/level_4", 2),
        ("minecraft:leatherworker/level_5", 2),
        ("minecraft:librarian/level_1", 3),
        ("minecraft:librarian/level_2", 3),
        ("minecraft:librarian/level_3", 3),
        ("minecraft:librarian/level_4", 4),
        ("minecraft:librarian/level_5", 2),
        ("minecraft:mason/level_1", 2),
        ("minecraft:mason/level_2", 2),
        ("minecraft:mason/level_3", 7),
        ("minecraft:mason/level_4", 33),
        ("minecraft:mason/level_5", 2),
        ("minecraft:shepherd/level_1", 5),
        ("minecraft:shepherd/level_2", 37),
        ("minecraft:shepherd/level_3", 21),
        ("minecraft:shepherd/level_4", 22),
        ("minecraft:shepherd/level_5", 1),
        ("minecraft:toolsmith/level_1", 5),
        ("minecraft:toolsmith/level_2", 2),
        ("minecraft:toolsmith/level_3", 5),
        ("minecraft:toolsmith/level_4", 3),
        ("minecraft:toolsmith/level_5", 1),
        // 26.4: the wandering trader's `common` pool grew 78 -> 80.
        ("minecraft:wandering_trader/buying", 6),
        ("minecraft:wandering_trader/common", 80),
        ("minecraft:wandering_trader/uncommon", 16),
        ("minecraft:weaponsmith/level_1", 3),
        ("minecraft:weaponsmith/level_2", 2),
        ("minecraft:weaponsmith/level_3", 1),
        ("minecraft:weaponsmith/level_4", 2),
        ("minecraft:weaponsmith/level_5", 1),
    ];
    assert_eq!(golden.len(), 73, "13 professions x 5 levels + 5 common_smith + 3 wandering_trader");
    for (tag, want) in golden {
        let members = reg.tag_names(tag).unwrap_or_else(|| panic!("{tag} tag is registered"));
        assert_eq!(members.len(), *want, "{tag} pool size");
        for m in &members {
            assert!(!m.starts_with('#'), "{tag} holds an unflattened reference: {m}");
            assert!(reg.has_trade(m), "{tag} member {m} resolves to a trade");
        }
    }
}

/// The smith professions share the `common_smith/level_N` trades through tag
/// references (`tags/villager_trade/armorer/level_1.json`:
/// `"#minecraft:common_smith/level_1"`), expanded in place like the vanilla
/// tag loader — the shared `smith/1/coal_emerald` is part of every smith
/// level-1 pool and generates its offer.
#[test]
fn smith_level_pools_include_the_common_smith_trades() {
    let reg = reg();
    for prof in ["armorer", "toolsmith", "weaponsmith"] {
        let members = reg
            .tag_names(&format!("minecraft:{prof}/level_1"))
            .unwrap_or_else(|| panic!("{prof} level-1 tag"));
        assert!(
            members.iter().any(|m| m == "minecraft:smith/1/coal_emerald"),
            "{prof} level-1 pool carries the common_smith trade: {members:?}"
        );
    }
    let offer = reg
        .offer_for("minecraft:smith/1/coal_emerald", Some("minecraft:plains"), &mut rng(7), &mut mc_loot::NoOrigin)
        .expect("the shared coal trade generates");
    assert_eq!(offer.get_cost_a().item.name(), "minecraft:coal");
    assert_eq!(offer.get_cost_a().count, 15);
    assert_eq!(offer.result.item.name(), "minecraft:emerald");
}

/// The wandering trader's lists (`WanderingTrader.updateTrades`,
/// `WanderingTrader`): the six-item buying pool first, then the
/// uncommon pool, then the common one — drawn with `TradeSets` amounts 2, 2
/// and 5 (`TradeSets`). Every pool member generates, so the
/// draws are exact.
#[test]
fn wandering_trader_lists_match_26_2() {
    let reg = reg();
    let buying: Vec<&str> = [
        "minecraft:wandering_trader/water_bottle_emerald",
        "minecraft:wandering_trader/water_bucket_emerald",
        "minecraft:wandering_trader/milk_bucket_emerald",
        "minecraft:wandering_trader/fermented_spider_eye_emerald",
        "minecraft:wandering_trader/baked_potato_emerald",
        "minecraft:wandering_trader/hay_block_emerald",
    ]
    .to_vec();
    let pool = reg
        .tag_names("minecraft:wandering_trader/buying")
        .expect("buying tag");
    assert_eq!(pool, buying.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    for (set, want) in [
        ("minecraft:wandering_trader/buying", 2),
        ("minecraft:wandering_trader/uncommon", 2),
        ("minecraft:wandering_trader/common", 5),
    ] {
        for seed in 0..16 {
            let offers = reg.offers(set, None, &mut rng(seed), &mut mc_loot::NoOrigin);
            assert_eq!(offers.len(), want, "{set} draws its TradeSet amount (seed {seed})");
        }
    }
}

/// Every profession × level set draws offers (the `amount`-bounded pick from
/// its pool; `TradeSets` registers amount 2 for every level, 3 for
/// librarian level 5).
#[test]
fn every_profession_level_set_generates_offers() {
    let reg = reg();
    for prof in PROFESSIONS {
        for level in 1..=5 {
            let name = format!("minecraft:{prof}/level_{level}");
            let mut generated = 0;
            for seed in 0..8 {
                for variant in VILLAGER_VARIANTS {
                    generated += reg.offers(&name, Some(variant), &mut rng(seed), &mut mc_loot::NoOrigin).len();
                }
            }
            assert!(generated > 0, "{name} generates offers");
        }
    }
}

/// The exploration-map offers are a documented omission (MapItem /
/// `filled_map` is unported): `exploration_map` + `set_name` +
/// `filtered → discard` runs vanilla's "no structure found" path
/// (`ExplorationMapFunction.run` returns an empty stack → `getOffer` drops
/// the offer), so every village/explorer map trade never generates. The
/// plain empty-map trade (`EmptyMapItem`) is unaffected.
#[test]
fn exploration_map_offers_are_dropped() {
    let reg = reg();
    for trade in [
        "minecraft:cartographer/2/emerald_and_compass_explorer_jungle_map",
        "minecraft:cartographer/2/emerald_and_compass_village_plains_map",
        "minecraft:cartographer/5/emerald_and_compass_woodland_mansion_map",
    ] {
        for seed in 0..8 {
            assert!(
                reg.offer_for(trade, Some("minecraft:plains"), &mut rng(seed), &mut mc_loot::NoOrigin).is_none(),
                "{trade} is dropped (MapItem omission)"
            );
        }
    }
    assert!(
        reg.offer_for("minecraft:cartographer/1/emerald_map", Some("minecraft:plains"), &mut rng(0), &mut mc_loot::NoOrigin)
            .is_some(),
        "the empty-map trade still generates"
    );
}

