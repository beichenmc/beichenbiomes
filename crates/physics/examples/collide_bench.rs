//! `collide` microbenchmark + parity hash.
//!
//! Usage: `collide_bench [iters]` — runs a seeded mix of player-sized sweeps
//! (walking on flat ground, into walls, up stairs/slabs, against fences,
//! falling, flying fast, with and without other-entity boxes) over a small
//! synthetic world and prints ns/call per scenario plus an FNV hash of every
//! result (movement bits + flags). Two builds are parity-equal iff the hashes
//! match.

use std::time::Instant;

use mc_data::block::{Block, BlockState};
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::{collide, EntityCtx, FnGetter};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
}

struct Fnv(u64);
impl Fnv {
    fn word(&mut self, w: u64) {
        for b in w.to_le_bytes() {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn st(name: &str) -> BlockState {
    Block::from_name(name).unwrap_or_else(|| panic!("block {name}")).default_state()
}

fn main() {
    let iters: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(400_000);
    let stone = st("minecraft:stone");
    let stairs = st("minecraft:oak_stairs");
    let slab = st("minecraft:oak_slab");
    let fence = st("minecraft:oak_fence");
    let wall = st("minecraft:cobblestone_wall");
    let trapdoor = st("minecraft:oak_trapdoor");
    let chest = st("minecraft:chest");
    let carpet = st("minecraft:white_carpet");
    // 32x32 arena: floor at y<=63, a wall ring, stairs / slab / fence / wall
    // clusters, a staircase, scattered pillars.
    let world = FnGetter(move |p: BlockPos| -> BlockState {
        let (x, y, z) = (p.x, p.y, p.z);
        if y <= 63 {
            return stone;
        }
        if !(0..32).contains(&x) || !(0..32).contains(&z) {
            return stone;
        }
        if y == 64 {
            // ground clutter
            let h = (x * 31 + z * 17) % 11;
            return match h {
                0 => slab,
                1 => stairs,
                2 => fence,
                3 => wall,
                4 => trapdoor,
                5 => chest,
                6 => carpet,
                _ => BlockState::AIR,
            };
        }
        // walls along x=20 and z=20 (3 high), staircase at x 8..12
        if (x == 20 || z == 20) && y <= 66 {
            return stone;
        }
        if (8..12).contains(&x) && z == 5 && y == 65 + 0 && (x - 8) as i32 >= (y - 64) as i32 {
            return stairs;
        }
        if (x * 7 + z * 3) % 29 == 0 && y <= 67 {
            return stone;
        }
        BlockState::AIR
    });

    let player = |x: f64, y: f64, z: f64| Aabb::new(x - 0.3, y, z - 0.3, x + 0.3, y + 1.8, z + 0.3);
    let mut rng = Rng(0xB1E5_5ED0_1234_5678);
    let mut hash = Fnv(0xcbf2_9ce4_8422_2325);
    let mut total_ns = 0u128;

    // (name, step height, extra boxes?, ctx?)
    struct Scenario {
        name: &'static str,
        walk: bool,
    }
    let scenarios = [
        Scenario { name: "walk-random", walk: true },
        Scenario { name: "walk-into-wall", walk: true },
        Scenario { name: "fall/fast", walk: false },
    ];
    let extras = [
        Aabb::new(14.0, 64.0, 14.0, 14.6, 65.8, 14.6),
        Aabb::new(15.0, 64.0, 14.0, 15.6, 65.8, 14.6),
    ];
    for (si, sc) in scenarios.iter().enumerate() {
        let mut sink = 0u64;
        let t = Instant::now();
        for i in 0..iters {
            // Positions on / near the ground; scenario 1 hugs the x=20 wall.
            let (x, z) = if si == 1 {
                (rng.range(19.0, 19.7), rng.range(1.0, 30.0))
            } else {
                (rng.range(1.0, 30.0), rng.range(1.0, 30.0))
            };
            let on_ground = rng.next() % 4 != 0;
            let y = if on_ground { 64.0 } else { 64.0 + rng.range(0.0, 3.0) };
            let (dx, dy, dz) = if sc.walk {
                let s = rng.range(0.05, 0.22);
                let a = rng.range(0.0, std::f64::consts::TAU);
                let dx = if si == 1 { s } else { s * a.cos() };
                (dx, if on_ground { -0.0784 } else { rng.range(-0.5, 0.42) }, s * a.sin())
            } else {
                (rng.range(-3.0, 3.0), rng.range(-6.0, 3.0), rng.range(-3.0, 3.0))
            };
            let bx = player(x, y, z);
            let extra: &[Aabb] = if i % 5 == 0 { &extras } else { &[] };
            let ctx = if i % 2 == 0 { Some(EntityCtx::moving(y, i % 7 == 0)) } else { None };
            let (m, f) = collide(bx, Vec3::new(dx, dy, dz), 0.6, on_ground, &world, extra, ctx);
            hash.word(m.x.to_bits());
            hash.word(m.y.to_bits());
            hash.word(m.z.to_bits());
            hash.word(
                f.horizontal as u64 | (f.vertical as u64) << 1 | (f.on_ground as u64) << 2 | (f.x_blocked as u64) << 3 | (f.z_blocked as u64) << 4,
            );
            sink ^= m.x.to_bits();
        }
        let ns = t.elapsed().as_nanos();
        total_ns += ns;
        println!("{:16} {:8.1} ns/call", sc.name, ns as f64 / iters as f64);
        std::hint::black_box(sink);
    }
    println!("TOTAL {:8.1} ns/call (avg of scenarios)", total_ns as f64 / (iters * scenarios.len()) as f64);
    println!("HASH {:#018x}", hash.0);
}
