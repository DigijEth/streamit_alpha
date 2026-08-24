//! Placeholder tray icon: a filled circle rendered directly to an RGBA
//! pixel buffer at startup, handed to `tray_icon::Icon::from_rgba`. No
//! external image asset or codec crate needed for this — ported as-is from
//! the now-retired `apps/tray` crate's own `icon.rs` (see `tray/mod.rs`'s
//! doc comment for why this module merged in here); swap this out for a
//! real designed `.ico`/`.png` asset later without touching anything else
//! in this module.

const SIZE: u32 = 32;

pub(super) fn placeholder_icon() -> tray_icon::Icon {
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    let center = (SIZE as f32 - 1.0) / 2.0;
    let radius = center - 1.0;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            if (dx * dx + dy * dy).sqrt() <= radius {
                // Opaque blue-ish fill.
                rgba.extend_from_slice(&[0x2f, 0x6f, 0xeb, 0xff]);
            } else {
                // Transparent outside the circle.
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    tray_icon::Icon::from_rgba(rgba, SIZE, SIZE).expect("placeholder icon buffer is well-formed")
}
