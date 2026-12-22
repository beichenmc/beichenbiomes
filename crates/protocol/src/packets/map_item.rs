//! `ClientboundMapItemDataPacket` (`ClientboundMapItemDataPacket`)
//! and its two wire parts: `MapDecoration.STREAM_CODEC` (`MapDecoration`)
//! and `MapItemSavedData.MapPatch.STREAM_CODEC` (`MapItemSavedData`,
//! `MapPatch.write`/`read`).
//!
//! Wire order: `MapId` (VarInt), `scale` (byte), `locked` (bool),
//! `Optional<List<MapDecoration>>`, then the colour patch. An absent patch is a
//! single `0` byte, because the patch's width is never 0 when present.
//! A decoration's type is the plain registry id (`holderRegistry`), its name is an
//! optional text component in NBT form (a plain string tag for literal text).

use crate::nbt_helpers;
use crate::types::VarInt;
use crate::{Decode, DecodeError, Encode, PacketId};
use mc_nbt::Tag;

/// `ClientboundMapItemDataPacket`: the map's id, zoom, lock, optional icon list
/// (every 5th tick while dirty) and optional dirty colour rectangle.
#[derive(Debug, Clone, PartialEq)]
pub struct MapItemData {
    pub map_id: i32,
    pub scale: i8,
    pub locked: bool,
    pub decorations: Option<Vec<MapDecoration>>,
    pub color_patch: Option<MapPatch>,
}

impl MapItemData {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MAP_ITEM_DATA;
}

/// `MapDecoration` (`MapDecoration`): one icon. `x`/`y` are half-pixel
/// offsets from the map centre and `rot` is the 4-bit rotation.
#[derive(Debug, Clone, PartialEq)]
pub struct MapDecoration {
    /// `MapDecorationType` registry id.
    pub type_id: i32,
    pub x: i8,
    pub y: i8,
    pub rot: i8,
    pub name: Option<String>,
}

/// `MapItemSavedData.MapPatch`: a rectangle of the 128x128 colour bytes,
/// row-major (`mapColors[x + y * width]`).
#[derive(Debug, Clone, PartialEq)]
pub struct MapPatch {
    pub start_x: u8,
    pub start_y: u8,
    pub width: u8,
    pub height: u8,
    pub colors: Vec<u8>,
}

fn take<'a>(r: &mut &'a [u8], n: usize) -> Result<&'a [u8], DecodeError> {
    if r.len() < n {
        return Err(DecodeError::UnexpectedEof { needed: n, remaining: r.len() });
    }
    let (head, tail) = r.split_at(n);
    *r = tail;
    Ok(head)
}

fn nonneg(v: i32, what: &str) -> Result<usize, DecodeError> {
    usize::try_from(v).map_err(|_| DecodeError::Other(format!("negative {what}")))
}

impl Encode for MapItemData {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.map_id).encode(out);
        out.push(self.scale as u8);
        out.push(self.locked as u8);
        match &self.decorations {
            None => out.push(0),
            Some(list) => {
                out.push(1);
                VarInt(list.len() as i32).encode(out);
                for d in list {
                    d.encode(out);
                }
            }
        }
        match &self.color_patch {
            None => out.push(0),
            Some(p) => p.encode(out),
        }
    }
}

impl Decode<'_> for MapItemData {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let map_id = VarInt::decode(r)?.0;
        let scale = u8::decode(r)? as i8;
        let locked = u8::decode(r)? != 0;
        let decorations = if u8::decode(r)? != 0 {
            let n = nonneg(VarInt::decode(r)?.0, "decoration count")?;
            let mut list = Vec::with_capacity(n.min(r.len()));
            for _ in 0..n {
                list.push(MapDecoration::decode(r)?);
            }
            Some(list)
        } else {
            None
        };
        let width = u8::decode(r)?;
        let color_patch = if width > 0 {
            let height = u8::decode(r)?;
            let start_x = u8::decode(r)?;
            let start_y = u8::decode(r)?;
            let n = nonneg(VarInt::decode(r)?.0, "colour patch length")?;
            let colors = take(r, n)?.to_vec();
            Some(MapPatch { start_x, start_y, width, height, colors })
        } else {
            None
        };
        Ok(MapItemData { map_id, scale, locked, decorations, color_patch })
    }
}

impl Encode for MapPatch {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.width);
        out.push(self.height);
        out.push(self.start_x);
        out.push(self.start_y);
        VarInt(self.colors.len() as i32).encode(out);
        out.extend_from_slice(&self.colors);
    }
}

impl Encode for MapDecoration {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.type_id).encode(out);
        out.push(self.x as u8);
        out.push(self.y as u8);
        out.push(self.rot as u8);
        match &self.name {
            None => out.push(0),
            Some(name) => {
                out.push(1);
                nbt_helpers::write_tag(&Tag::String(name.clone()), out);
            }
        }
    }
}

impl Decode<'_> for MapDecoration {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let type_id = VarInt::decode(r)?.0;
        let x = u8::decode(r)? as i8;
        let y = u8::decode(r)? as i8;
        let rot = (u8::decode(r)? & 15) as i8;
        let name = if u8::decode(r)? != 0 {
            match nbt_helpers::read_tag(r)? {
                Tag::String(s) => Some(s),
                _ => return Err(DecodeError::Other("map decoration name: not a plain text component".into())),
            }
        } else {
            None
        };
        Ok(MapDecoration { type_id, x, y, rot, name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(p: &MapItemData) -> MapItemData {
        let mut buf = Vec::new();
        p.encode(&mut buf);
        let mut r = &buf[..];
        let back = MapItemData::decode(&mut r).expect("decodes");
        assert!(r.is_empty(), "no trailing bytes");
        back
    }

    #[test]
    fn full_packet_round_trips_with_decorations_and_patch() {
        let p = MapItemData {
            map_id: 300,
            scale: 2,
            locked: true,
            decorations: Some(vec![
                MapDecoration { type_id: 8, x: -5, y: 17, rot: 3, name: None },
                MapDecoration { type_id: 10, x: 0, y: -128, rot: 15, name: Some("Base".into()) },
            ]),
            color_patch: Some(MapPatch { start_x: 4, start_y: 9, width: 3, height: 2, colors: vec![1, 2, 3, 4, 5, 6] }),
        };
        assert_eq!(round_trip(&p), p);
    }

    #[test]
    fn absent_parts_encode_as_zero_bytes() {
        let p = MapItemData { map_id: 0, scale: 0, locked: false, decorations: None, color_patch: None };
        let mut buf = Vec::new();
        p.encode(&mut buf);
        // map id 0, scale 0, locked 0, decorations absent 0, patch width 0.
        assert_eq!(buf, vec![0, 0, 0, 0, 0]);
        assert_eq!(round_trip(&p), p);
    }

    #[test]
    fn an_empty_decoration_list_is_present_not_absent() {
        let p = MapItemData {
            map_id: 1,
            scale: 0,
            locked: false,
            decorations: Some(Vec::new()),
            color_patch: None,
        };
        let back = round_trip(&p);
        assert_eq!(back.decorations, Some(Vec::new()), "Some(empty) survives");
    }

    #[test]
    fn a_truncated_patch_is_an_error() {
        let p = MapItemData {
            map_id: 2,
            scale: 0,
            locked: false,
            decorations: None,
            color_patch: Some(MapPatch { start_x: 0, start_y: 0, width: 2, height: 2, colors: vec![9; 4] }),
        };
        let mut buf = Vec::new();
        p.encode(&mut buf);
        buf.truncate(buf.len() - 1);
        let mut r = &buf[..];
        assert!(MapItemData::decode(&mut r).is_err());
    }
}
