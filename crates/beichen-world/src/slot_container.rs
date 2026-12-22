//! `SelectableSlotContainer` — the click-to-slot grid of a shelf-style block
//! (`SelectableSlotContainer`, 26.2).
//!
//! `getHitSlot` maps a click on the block's facing face to the slot
//! `column + row * columns`. `ChiseledBookShelfBlock` is a 2x3 grid
//! (`ChiseledBookShelfBlock`); `ShelfBlock` implements the same
//! interface. The host passes the block's facing as a direction id and the
//! clicked `BlockHitResult`; the arithmetic keeps vanilla's `double` location
//! and `float` section math so boundary clicks land on the same slot.

use mc_protocol::BlockHitResult;

use crate::blocks::dir;

/// `Direction.DOWN` / `Direction.UP` (the vertical faces never select a slot,
/// `SelectableSlotContainer`).
const DOWN: u8 = dir::DOWN;
const UP: u8 = dir::UP;

/// `SelectableSlotContainer.getSection`: which of `max_sections`
/// equal columns or rows a relative coordinate in `0..=1` falls in, clamped.
/// `Mth.floor` over the `float` quotient.
fn section(relative: f32, max_sections: i32) -> i32 {
    let targeted_pixel = relative * 16.0_f32;
    let section_size = 16.0_f32 / max_sections as f32;
    ((targeted_pixel / section_size).floor() as i32).clamp(0, max_sections - 1)
}

/// `SelectableSlotContainer.getRelativeHitCoordinatesForBlockFace`
/// : the hit's `(x, y)` on the facing face, mirrored per face the way
/// vanilla does (`NORTH` flips x, `EAST` flips the depth coordinate). `None`
/// when the click is on another face than the block's facing, or on
/// `DOWN`/`UP`.
fn relative_hit_coordinates(hit: &BlockHitResult, block_facing: u8) -> Option<(f32, f32)> {
    let hit_direction = hit.direction;
    if block_facing != hit_direction {
        return None;
    }
    if hit_direction == DOWN || hit_direction == UP {
        return None;
    }

    // `hitResult.getBlockPos().relative(hitDirection)`.
    let (dx, dy, dz) = dir::step(hit_direction);
    let hit_block_x = hit.pos.x + dx;
    let hit_block_y = hit.pos.y + dy;
    let hit_block_z = hit.pos.z + dz;

    // `hitResult.getLocation().subtract(x, y, z)`: the location is
    // `pos + cursor` in double (`FriendlyByteBuf.readBlockHitResult`,
    // `FriendlyByteBuf`).
    let relative_x = (hit.pos.x as f64 + hit.cursor.x) - hit_block_x as f64;
    let relative_y = (hit.pos.y as f64 + hit.cursor.y) - hit_block_y as f64;
    let relative_z = (hit.pos.z as f64 + hit.cursor.z) - hit_block_z as f64;

    Some(match hit_direction {
        // `NORTH -> Vec2(1.0 - x, y)`.
        2 => ((1.0 - relative_x) as f32, relative_y as f32),
        // `SOUTH -> Vec2(x, y)`.
        3 => (relative_x as f32, relative_y as f32),
        // `WEST -> Vec2(z, y)`.
        4 => (relative_z as f32, relative_y as f32),
        // `EAST -> Vec2(1.0 - z, y)`.
        5 => ((1.0 - relative_z) as f32, relative_y as f32),
        _ => return None,
    })
}

/// `SelectableSlotContainer.getHitSlot`: the slot a click on the
/// facing face selects in a `rows` x `columns` grid. Row 0 is the top;
/// `1.0F - hitCoords.y` flips the vertical axis.
pub fn hit_slot(hit: &BlockHitResult, block_facing: u8, rows: i32, columns: i32) -> Option<i32> {
    let (x, y) = relative_hit_coordinates(hit, block_facing)?;
    let row = section(1.0_f32 - y, rows);
    let column = section(x, columns);
    Some(column + row * columns)
}
