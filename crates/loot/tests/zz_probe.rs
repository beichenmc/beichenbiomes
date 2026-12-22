#[test]
fn probe_radius() {
    use rand::SeedableRng;
    let mut rng = rand::rngs::StdRng::seed_from_u64(1);
    let st = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
    let a = mc_loot::block_drops(st, None, Some(4.0), Some(&mc_loot::PRESENT_ENTITY), &mut rng);
    let mut n = 0;
    for _ in 0..100 {
        if !mc_loot::block_drops(st, None, Some(4.0), Some(&mc_loot::PRESENT_ENTITY), &mut rng).is_empty() { n += 1; }
    }
    println!("first={:?} nonzero_of_100={n}", a.iter().map(|s| (s.item.name(), s.count)).collect::<Vec<_>>());
}
