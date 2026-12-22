//! Equivalence of the streaming chunk decoder (`nbt_conv::chunk_from_nbt_bytes`)
//! with the DOM decoder (`mc_nbt::read_named` + `chunk_from_nbt`): identical
//! `Chunk`s on real region files — judged by byte-identical `chunk_to_nbt`
//! re-encodes plus the non-serialized `sky_sources` — and identical
//! Ok/Err verdicts on malformed inputs. Environment-gated sweeps (region
//! directories in `BEICHEN_REGION_DIRS`, `;`-separated) run with
//! `cargo test -p mc-world --test chunk_stream_26_3 -- --ignored`.

use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};
use mc_world::chunk::HeightRange;
use mc_world::nbt_conv::{chunk_from_nbt, chunk_from_nbt_bytes, chunk_from_nbt_bytes_path, chunk_to_nbt};
use mc_world::{ReadScratch, RegionFile};

fn dom_decode(bytes: &[u8], range: HeightRange) -> Result<Option<mc_world::Chunk>, String> {
    let (_name, tag) = mc_nbt::read_named(bytes).map_err(|e| format!("{e}"))?;
    chunk_from_nbt(&tag, range).map_err(|e| format!("{e}"))
}

/// The observable result of decoding one chunk: the re-encoded NBT bytes
/// plus the `sky_sources` debug dump (the only load-computed state that is
/// not serialized). `None` chunks and errors compare by shape + message.
fn verdict(bytes: &[u8], range: HeightRange) -> (Result<Option<(Vec<u8>, String)>, String>, bool) {
    let dom = dom_decode(bytes, range);
    let (streamed_result, used_stream) = chunk_from_nbt_bytes_path(bytes, range);
    let stream = streamed_result.map_err(|e| format!("{e}"));
    let encode = |r: &Result<Option<mc_world::Chunk>, String>| -> Result<Option<(Vec<u8>, String)>, String> {
        r.as_ref()
            .map(|c| {
                c.as_ref().map(|c| {
                    let mut out = Vec::new();
                    mc_nbt::write_named("", &chunk_to_nbt(c), &mut out).expect("write");
                    (out, format!("{:?}", c.sky_sources))
                })
            })
            .map_err(|e| e.clone())
    };
    assert_eq!(
        encode(&dom),
        encode(&stream),
        "DOM and streaming decode disagree on a chunk"
    );
    (encode(&stream), used_stream)
}

/// Every chunk payload of every region in `dir` decodes identically through
/// both readers. Returns (chunks compared, chunks the fast path decoded).
fn compare_region_dir(dir: &std::path::Path, range: HeightRange) -> (usize, usize) {
    let mut compared = 0usize;
    let mut streamed = 0usize;
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "mca"))
        .collect();
    entries.sort();
    let mut scratch = ReadScratch::new();
    for path in entries {
        let mut rf = RegionFile::open(&path, dir, false)
            .unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
        for z in 0..32i32 {
            for x in 0..32i32 {
                let pos = ChunkPos::new(
                    region_coord(&path, 1) * 32 + x,
                    region_coord(&path, 2) * 32 + z,
                );
                let bytes = rf
                    .read_chunk(pos, &mut scratch)
                    .unwrap_or_else(|e| panic!("read {pos:?} of {}: {e}", path.display()));
                let Some(bytes) = bytes else { continue };
                let (_v, used_stream) = verdict(bytes, range);
                compared += 1;
                streamed += usize::from(used_stream);
            }
        }
    }
    (compared, streamed)
}

/// `r.<x>.<z>.mca` coordinate by name-part index (1 = x, 2 = z).
fn region_coord(path: &std::path::Path, i: usize) -> i32 {
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split('.').nth(i))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

fn encode(tag: &Compound) -> Vec<u8> {
    let mut out = Vec::new();
    mc_nbt::write_named("", tag, &mut out).unwrap();
    out
}

/// A minimal canonical chunk tag the way `chunk_to_nbt` writes it.
fn canonical_chunk_tag() -> Compound {
    let mut tag = Compound::new();
    tag.put_int("DataVersion", mc_world::nbt_conv::DATA_VERSION);
    tag.put_int("xPos", 3);
    tag.put_int("yPos", -4);
    tag.put_int("zPos", -2);
    tag.put_long("LastUpdate", 12345);
    tag.put_long("InhabitedTime", 678);
    tag.put_str("Status", "minecraft:full");
    let mut sections = List(Vec::new());
    let mut sec = Compound::new();
    sec.put_byte("Y", 0);
    let mut bs = Compound::new();
    bs.insert(
        "palette",
        Tag::List(List(vec![
            Tag::String("minecraft:air".into()),
            Tag::String("minecraft:stone".into()),
        ])),
    );
    // 4096 entries at 4 bits (palette size 2 → bits_storage 4) → 256 longs.
    bs.put_long_array("data", vec![0x1111_1111_1111_1111i64; 256]);
    sec.put_compound("block_states", bs);
    let mut bi = Compound::new();
    bi.insert(
        "palette",
        Tag::List(List(vec![Tag::String("minecraft:plains".into())])),
    );
    sec.put_compound("biomes", bi);
    sec.put_byte_array("SkyLight", vec![0xFFu8 as i8; 2048]);
    sec.put_byte_array("BlockLight", vec![0i8; 2048]);
    sections.0.push(Tag::Compound(sec));
    tag.insert("sections", Tag::List(sections));
    tag.put_byte("isLightOn", 1);
    let mut bes = List(Vec::new());
    let mut be = Compound::new();
    be.put_str("id", "minecraft:chest");
    be.put_int("x", 3);
    be.put_int("y", 64);
    be.put_int("z", 5);
    bes.0.push(Tag::Compound(be));
    tag.insert("block_entities", Tag::List(bes));
    tag.insert(
        "PostProcessing",
        Tag::List(List(
            (0..24)
                .map(|_| Tag::List(List(vec![Tag::Short(0x123), Tag::Short(-4)])))
                .collect(),
        )),
    );
    let mut hm = Compound::new();
    for key in [
        "WORLD_SURFACE",
        "OCEAN_FLOOR",
        "MOTION_BLOCKING",
        "MOTION_BLOCKING_NO_LEAVES",
    ] {
        hm.put_long_array(key, vec![0i64; 37]);
    }
    tag.put_compound("Heightmaps", hm);
    let mut structures = Compound::new();
    structures.insert("starts", Tag::Compound(Compound::new()));
    structures.insert("References", Tag::Compound(Compound::new()));
    tag.put_compound("structures", structures);
    tag
}

/// Hand-serialized document with a duplicated root key (`Compound`'s writer
/// cannot emit one — its map collapses duplicates).
fn with_duplicate_root_key(tag: &Compound, key: &str, dup_id: u8, dup_payload: &[u8]) -> Vec<u8> {
    let mut inner = Vec::new();
    mc_nbt::write_named("", tag, &mut inner).unwrap();
    // inner = [0x0A, u16 len, name, ...entries..., 0x00]. Insert the duplicate
    // before the terminator.
    let term = inner.len() - 1;
    let mut out = inner[..term].to_vec();
    out.push(dup_id);
    out.extend_from_slice(&(key.len() as u16).to_be_bytes());
    out.extend_from_slice(key.as_bytes());
    out.extend_from_slice(dup_payload);
    out.push(0);
    out
}

#[test]
fn canonical_chunk_stream_matches_dom() {
    let bytes = encode(&canonical_chunk_tag());
    let (_v, used_stream) = verdict(&bytes, HeightRange::OVERWORLD);
    assert!(used_stream, "canonical chunk must take the streaming path");
}

#[test]
fn vanilla_26_4_and_legacy_chunks_save_a_single_current_status() {
    for legacy in [false, true] {
        let mut tag = canonical_chunk_tag();
        if !legacy {
            tag.remove("Status");
            tag.put_str("status", "minecraft:full");
        }
        let bytes = encode(&tag);
        let chunk = mc_world::anvil::decode_stored_chunk(
            &bytes, HeightRange::OVERWORLD, ChunkPos { x: 3, z: -2 },
        ).expect("stored terrain must not be quarantined");
        let dom = chunk_to_nbt(&chunk);
        assert_eq!(dom.get_str("status"), Some("minecraft:full"));
        assert!(!dom.contains_key("Status"));
        let mut stream = Vec::new();
        mc_world::nbt_conv::write_chunk_nbt_bytes(&chunk, &mut stream).unwrap();
        assert_eq!(stream, encode(&dom));
        let reloaded = dom_decode(&stream, HeightRange::OVERWORLD).unwrap().unwrap();
        assert_eq!(reloaded.status.as_str(), "minecraft:full");
    }
}

#[test]
fn old_dataversion_falls_back_identically() {
    // DataVersion < current runs the DOM + datafix path; the result must be
    // identical (here the fixer drops `block_states` on a `noise` chunk).
    let mut tag = canonical_chunk_tag();
    tag.put_int("DataVersion", 4790);
    tag.put_str("Status", "minecraft:noise");
    let bytes = encode(&tag);
    let (_v, used_stream) = verdict(&bytes, HeightRange::OVERWORLD);
    assert!(!used_stream, "old DataVersion must fall back to DOM+datafix");
}

#[test]
fn malformed_inputs_verdicts_match() {
    let canonical = encode(&canonical_chunk_tag());
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0x0A],
        vec![0x0A, 0, 0],
        vec![0x09, 0, 0, 0], // root is a list, not a compound
        vec![0x0A, 0, 0, 0x63, 0, 0], // invalid tag id 0x63 entry
        vec![0x0A, 0, 0, 0x0A, 0xFF, 0xFF, 0], // invalid MUTF-8 entry name
        canonical[..3].to_vec(),           // truncated in name
        canonical[..canonical.len() / 2].to_vec(), // truncated mid-payload
        canonical[..canonical.len() - 1].to_vec(), // missing end byte (ok)
        [canonical.clone(), vec![0xDE, 0xAD]].concat(), // trailing garbage (ok)
    ];
    // Duplicate modeled root keys: DOM keeps the last; streaming bails.
    cases.push(with_duplicate_root_key(
        &canonical_chunk_tag(),
        "Status",
        3,
        &123i32.to_be_bytes(),
    ));
    cases.push(with_duplicate_root_key(
        &canonical_chunk_tag(),
        "sections",
        9,
        &[8, 0, 0, 0, 0],
    ));
    cases.push(with_duplicate_root_key(
        &canonical_chunk_tag(),
        "Heightmaps",
        10,
        &[0], // An empty replacement compound must re-prime every heightmap.
    ));
    // Wrong wire types on modeled keys (DOM accessors read them as absent).
    let mut wrong = canonical_chunk_tag();
    wrong.insert("xPos", Tag::String("not an int".into()));
    wrong.insert("sections", Tag::String("not a list".into()));
    cases.push(encode(&wrong));
    // Non-compound `sections` elements are skipped by both readers.
    let mut noncompound = canonical_chunk_tag();
    noncompound.insert("sections", Tag::List(List(vec![Tag::Int(7), Tag::Int(8)])));
    cases.push(encode(&noncompound));
    // A `{"": v}`-wrapped list element → `addAndUnwrap` → DOM decides.
    let mut wrapped = canonical_chunk_tag();
    let mut wrap = Compound::new();
    wrap.put_int("", 42);
    wrapped.insert("sections", Tag::List(List(vec![Tag::Compound(wrap)])));
    cases.push(encode(&wrapped));
    // `Status` with the wrong type → `Ok(None)` on both.
    let mut nostatus = canonical_chunk_tag();
    nostatus.put_int("Status", 3);
    cases.push(encode(&nostatus));

    for (i, bytes) in cases.iter().enumerate() {
        let dom = dom_decode(bytes, HeightRange::OVERWORLD);
        let (stream, _used) = chunk_from_nbt_bytes_path(bytes, HeightRange::OVERWORLD);
        let stream = stream.map_err(|e| format!("{e}"));
        match (&dom, &stream) {
            (Err(_), Err(_)) => {}
            (Ok(a), Ok(b)) => assert_eq!(
                a.is_some(),
                b.is_some(),
                "case {i}: Option shape differs"
            ),
            _ => panic!("case {i}: verdict differs (dom ok={}, stream ok={})", dom.is_ok(), stream.is_ok()),
        }
        // Full equality wherever both decode.
        if let (Ok(Some(d)), Ok(Some(s))) = (&dom, &stream) {
            let mut a = Vec::new();
            let mut b = Vec::new();
            mc_nbt::write_named("", &chunk_to_nbt(d), &mut a).unwrap();
            mc_nbt::write_named("", &chunk_to_nbt(s), &mut b).unwrap();
            assert_eq!(a, b, "case {i}: chunks differ");
        }
    }
}

/// Compares both decoders on every chunk of every region directory in
/// `BEICHEN_REGION_DIRS` (`;`-separated). Run with
/// `cargo test -p mc-world --test chunk_stream_26_3 -- --ignored region`.
#[test]
#[ignore = "needs region directories in BEICHEN_REGION_DIRS"]
fn region_dirs_dom_stream_equivalence() {
    let dirs = std::env::var("BEICHEN_REGION_DIRS").expect("BEICHEN_REGION_DIRS");
    let (mut total, mut streamed) = (0usize, 0usize);
    for dir in dirs.split(';').filter(|d| !d.is_empty()) {
        let (n, s) = compare_region_dir(std::path::Path::new(dir), HeightRange::OVERWORLD);
        println!("{}: {n} chunks compared, {s} streamed", dir);
        total += n;
        streamed += s;
    }
    println!("total: {total} chunks compared, {streamed} on the streaming path");
    assert!(total > 0, "no chunks found in {dirs}");
}

/// Median per-chunk decode time: DOM (`read_named` + `chunk_from_nbt`) vs
/// streaming (`chunk_from_nbt_bytes`), plus region `read_chunk` with a fresh
/// decoder/buffer per chunk vs `ReadScratch`. Run with
/// `cargo test -p mc-world --test chunk_stream_26_3 -- --ignored bench`.
#[test]
#[ignore = "needs region directories in BEICHEN_REGION_DIRS"]
fn region_dirs_decode_bench() {
    use std::time::Instant;
    let dirs = std::env::var("BEICHEN_REGION_DIRS").expect("BEICHEN_REGION_DIRS");
    let mut payloads: Vec<Vec<u8>> = Vec::new();
    for dir in dirs.split(';').filter(|d| !d.is_empty()) {
        let dir = std::path::Path::new(dir);
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "mca"))
            .collect();
        entries.sort();
        let mut scratch = ReadScratch::new();
        for path in entries {
            let mut rf = RegionFile::open(&path, dir, false).unwrap();
            for z in 0..32i32 {
                for x in 0..32i32 {
                    let pos = ChunkPos::new(
                        region_coord(&path, 1) * 32 + x,
                        region_coord(&path, 2) * 32 + z,
                    );
                    if let Ok(Some(bytes)) = rf.read_chunk(pos, &mut scratch) {
                        payloads.push(bytes.to_vec());
                    }
                }
            }
        }
    }
    assert!(!payloads.is_empty());

    let mut dom_ns = Vec::with_capacity(payloads.len());
    let mut stream_ns = Vec::with_capacity(payloads.len());
    // Warm both paths once, then alternate per chunk to share cache effects.
    for bytes in &payloads {
        let _ = dom_decode(bytes, HeightRange::OVERWORLD);
        let _ = chunk_from_nbt_bytes(bytes, HeightRange::OVERWORLD);
    }
    let mut streamed = 0usize;
    for bytes in &payloads {
        let (_r, used) = chunk_from_nbt_bytes_path(bytes, HeightRange::OVERWORLD);
        if !used {
            continue;
        }
        streamed += 1;
        let t = Instant::now();
        std::hint::black_box(dom_decode(bytes, HeightRange::OVERWORLD)).unwrap();
        dom_ns.push(t.elapsed().as_nanos() as u64);
        let t = Instant::now();
        std::hint::black_box(chunk_from_nbt_bytes(bytes, HeightRange::OVERWORLD)).unwrap();
        stream_ns.push(t.elapsed().as_nanos() as u64);
    }
    dom_ns.sort();
    stream_ns.sort();
    let median = |v: &[u64]| v[v.len() / 2];
    println!(
        "decode/chunk over {streamed} streamed chunks (of {}): DOM {} ns, streaming {} ns ({:.1}× faster)",
        payloads.len(),
        median(&dom_ns),
        median(&stream_ns),
        median(&dom_ns) as f64 / median(&stream_ns).max(1) as f64,
    );
}
