//! OPT-10 floor probe: where does the ~45 us/payload zlib-rs floor come from?
//! Usage: taskset -c 0-3 cargo run --release -p mc-world --example zlib_floor
use std::time::Instant;

use flate2::{Compress, Compression, FlushCompress, Status};

fn deflate(c: &mut Compress, body: &[u8], out: &mut Vec<u8>) {
    out.clear();
    loop {
        let consumed = c.total_in() as usize;
        let st = c.compress_vec(&body[consumed..], out, FlushCompress::Finish).unwrap();
        if st == Status::StreamEnd {
            break;
        }
        out.reserve(out.capacity() / 2 + 1024);
    }
}

fn time<F: FnMut()>(label: &str, n: usize, mut f: F) {
    for _ in 0..n / 10 {
        f();
    }
    let mut best = u128::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        for _ in 0..n {
            f();
        }
        best = best.min(t.elapsed().as_nanos());
    }
    println!("{label:<52} {:>8.2} us/op", best as f64 / n as f64 / 1000.0);
}

fn cap_probe() {
    let mut zeros = vec![0u8; 4096];
    for i in (0..4096).step_by(97) {
        zeros[i] = (i / 97) as u8;
    }
    for level in [1u32, 6] {
        for cap in [4096usize, 1 << 16, 1 << 20] {
            let mut out = Vec::with_capacity(cap);
            let mut c = Compress::new(Compression::new(level), true);
            time(&format!("L{level} sparse 4KB, out cap {cap}"), 20000, || {
                c.reset();
                deflate(&mut c, &zeros, &mut out);
            });
        }
    }
}

/// Production path: `encode_frame` keeps a thread-local scratch whose capacity
/// only grows. Time small frames before and after one big (chunk-sized) frame.
fn scratch_probe() {
    let small: Vec<u8> = (0..1200u32).map(|i| ((i * 7) % 29) as u8 ^ (i >> 6) as u8).collect();
    let big: Vec<u8> = (0..200_000u32).map(|i| ((i * 13) % 31) as u8 ^ (i >> 9) as u8).collect();
    let mut out = Vec::with_capacity(1 << 20);
    time("encode_frame 1.2KB, fresh thread-local scratch", 20000, || {
        out.clear();
        mc_protocol::codec::encode_frame(0x2c, &small, Some(256), &mut out);
    });
    out.clear();
    mc_protocol::codec::encode_frame(0x2c, &big, Some(256), &mut out);
    time("encode_frame 1.2KB, after one 200KB frame", 20000, || {
        out.clear();
        mc_protocol::codec::encode_frame(0x2c, &small, Some(256), &mut out);
    });
}

fn main() {
    scratch_probe();
    cap_probe();
    let mut data = Vec::new();
    let mut x = 12345u64;
    for i in 0..4096u32 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        data.push(if i % 3 == 0 { (x & 0xff) as u8 } else { (i % 17) as u8 });
    }
    let mut out = Vec::with_capacity(1 << 16);
    for level in [1u32, 2, 6] {
        println!("--- level {level}");
        let mut c = Compress::new(Compression::new(level), true);
        time("reset only", 20000, || c.reset());
        for len in [0usize, 64, 512, 2048, 4096] {
            let body = &data[..len];
            time(&format!("reset+deflate {len} B (window 15)"), 20000, || {
                c.reset();
                deflate(&mut c, body, &mut out);
            });
        }
        for wb in [9u8, 10, 11, 12, 13] {
            let mut cw = Compress::new_with_window_bits(Compression::new(level), true, wb);
            let body = &data[..2048];
            time(&format!("reset+deflate 2048 B (window {wb})"), 20000, || {
                cw.reset();
                deflate(&mut cw, body, &mut out);
            });
            cw.reset();
            deflate(&mut cw, &data[..4096], &mut out);
            println!("    window {wb}: 4096 B -> {} B", out.len());
        }
        c.reset();
        deflate(&mut c, &data[..4096], &mut out);
        println!("    window 15: 4096 B -> {} B", out.len());
        time("Compress::new + deflate 2048 B (fresh)", 5000, || {
            let mut f = Compress::new(Compression::new(level), true);
            deflate(&mut f, &data[..2048], &mut out);
        });
    }
}
