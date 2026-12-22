//! OPT-09 microbench: the item-component name lookup that `component_id` / `get_named` / `set_named` /
//! `remove_named` used to do (two registry probes + a heap `format!`) against the single-probe lookup and the
//! compile-time `mc_data::components` ids. Run:
//! `cargo run --release -p mc-protocol --example comp_bench`

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use mc_protocol::item::{comp, component_id, DataComponent, DataComponentPatch};

struct Counting;
static ALLOCS: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

/// The lookup before this change, verbatim.
fn old_component_id(name: &str) -> Option<i32> {
    mc_data::registry::protocol_id("minecraft:data_component_type", name).or_else(|| {
        if name.contains(':') {
            None
        } else {
            mc_data::registry::protocol_id("minecraft:data_component_type", &format!("minecraft:{name}"))
        }
    })
}

fn old_get_named<'a>(p: &'a DataComponentPatch, name: &str) -> Option<&'a DataComponent> {
    let id = old_component_id(name)?;
    p.get(id)
}

fn run(label: &str, n: u64, mut f: impl FnMut(u64) -> u64) {
    let mut best = f64::MAX;
    let mut allocs = 0;
    for _ in 0..7 {
        let a0 = ALLOCS.load(Ordering::Relaxed);
        let t = Instant::now();
        let mut acc = 0u64;
        for i in 0..n {
            acc = acc.wrapping_add(f(i));
        }
        black_box(acc);
        let ns = t.elapsed().as_secs_f64() * 1e9 / n as f64;
        allocs = ALLOCS.load(Ordering::Relaxed) - a0;
        best = best.min(ns);
    }
    println!("{label:58} {best:8.2} ns/op   {:5.2} allocs/op", allocs as f64 / n as f64);
}

fn main() {
    // Warm the lazily-built tables so the first call is not measured.
    let _ = (old_component_id("damage"), component_id("damage"));
    let n = 3_000_000;
    let names = ["damage", "max_damage", "enchantments", "custom_name", "repair_cost", "unbreakable", "cat/variant", "minecraft:lore"];

    println!("component name -> id");
    run("old component_id(name)", n, |i| old_component_id(black_box(names[(i & 7) as usize])).unwrap_or(0) as u64);
    run("new component_id(name)", n, |i| component_id(black_box(names[(i & 7) as usize])).unwrap_or(0) as u64);
    run("const comp::DAMAGE", n, |_| black_box(comp::DAMAGE) as u64);

    let empty = DataComponentPatch::default();
    let mut three = DataComponentPatch::default();
    three.set(comp::DAMAGE, DataComponent::Int(3));
    three.set(comp::REPAIR_COST, DataComponent::Int(1));
    three.set(comp::MAX_STACK_SIZE, DataComponent::Int(16));

    println!("get on an EMPTY patch (nearly every stack)");
    run("old get_named(\"damage\")", n, |_| old_get_named(black_box(&empty), black_box("damage")).is_some() as u64);
    run("new get_named(\"damage\")", n, |_| black_box(&empty).get_named(black_box("damage")).is_some() as u64);
    run("get(comp::DAMAGE)", n, |_| black_box(&empty).get(black_box(comp::DAMAGE)).is_some() as u64);

    println!("get on a 3-component patch (hit and miss)");
    run("old get_named(\"damage\") hit", n, |_| old_get_named(black_box(&three), black_box("damage")).is_some() as u64);
    run("new get_named(\"damage\") hit", n, |_| black_box(&three).get_named(black_box("damage")).is_some() as u64);
    run("get(comp::DAMAGE) hit", n, |_| black_box(&three).get(black_box(comp::DAMAGE)).is_some() as u64);
    run("old get_named(\"lore\") miss", n, |_| old_get_named(black_box(&three), black_box("lore")).is_some() as u64);
    run("new get_named(\"lore\") miss", n, |_| black_box(&three).get_named(black_box("lore")).is_some() as u64);
    run("get(comp::LORE) miss", n, |_| black_box(&three).get(black_box(comp::LORE)).is_some() as u64);

    println!("set_named / set on an existing patch");
    let mut p = three.clone();
    run("new set_named(\"damage\", Int)", n, |i| p.set_named(black_box("damage"), DataComponent::Int(i as i32)) as u64);
    let mut p = three.clone();
    run("set(comp::DAMAGE, Int)", n, |i| {
        p.set(black_box(comp::DAMAGE), DataComponent::Int(i as i32));
        1
    });
}
