//! Pairing (registration) crypto: the one-time exchange that gives StreamIt
//! a console's registration key and companion key (spec §2.0).
//!
//! Two routes:
//!
//! - **PIN**: the user types the 8-digit code the console shows under
//!   Settings › System › Remote Play › Link Device.
//! - **Account (no PIN)**: authorised by the PSN account ID. On a
//!   jailbroken console that never signs in to PSN, this is the account ID
//!   its offline activation set, entered by hand.
//!
//! Both send a 0x1e0-byte request context. The per-pairing material (16
//! random bytes the client picks) is wrapped through a table and scattered
//! into the context at two offsets; the transport key comes from another
//! table, picked by a context byte, mixed with the PIN or the account seed.
//! The request and reply fields are then encrypted like session-control
//! fields ([`crate::control`]) with that key.

use crate::constants::{entry, InteropConstants, Table};
use crate::control::{ContextKey, SessionKeys};
use crate::discovery::ConsoleFamily;

/// Length of the request context.
pub const CONTEXT_LENGTH: usize = 0x1e0;
/// Where the wrapped material's first 8 bytes go.
pub const WRAPPED_LOW: usize = 0x191;
/// Where its last 8 bytes go.
pub const WRAPPED_HIGH: usize = 0x0c7;

/// PIN-route material bias: subtracted on PS5, added on PS4.
const PS5_PIN_BIAS: u8 = 0x2d;
const PS4_PIN_BIAS: u8 = 0x29;
/// Account-route bias, both families.
const ACCOUNT_BIAS: u8 = 0x2b;

fn key_table(family: ConsoleFamily, c: &InteropConstants) -> Option<&Table> {
    match family {
        ConsoleFamily::Ps5 => c.registration_table.as_ref(),
        ConsoleFamily::Ps4 => c.ps4_registration_table.as_ref(),
    }
}

/// The material-wrap entry, picked by `context[0] >> 3`.
fn wrap_entry<'a>(family: ConsoleFamily, context: &[u8], c: &'a InteropConstants) -> Option<&'a [u8; 16]> {
    let table = match family {
        ConsoleFamily::Ps5 => c.material_wrap_table.as_ref()?,
        ConsoleFamily::Ps4 => c.ps4_material_wrap_table.as_ref()?,
    };
    Some(entry(table, usize::from(*context.first()? >> 3)))
}

/// The registration-field context key: PS5 uses the session selector-one
/// key, PS4 selector-zero.
fn family_context_key(family: ConsoleFamily, c: &InteropConstants) -> Option<ContextKey> {
    match family {
        ConsoleFamily::Ps5 => c.ctx_selector_one,
        ConsoleFamily::Ps4 => c.ctx_selector_zero,
    }
    .map(ContextKey)
}

/// The PIN route's transport key: the table entry picked by
/// `context[selector_offset] & 0x1f`, with the PIN as a big-endian u32
/// XORed into its last four bytes. A wrong byte order here looks exactly
/// like a mistyped PIN.
pub fn pin_transport_key(family: ConsoleFamily, context: &[u8], pin: u32, c: &InteropConstants) -> Option<[u8; 16]> {
    let index = usize::from(*context.get(c.selector_offset?)? & 0x1f);
    let mut key = *entry(key_table(family, c)?, index);
    for (k, p) in key[12..].iter_mut().zip(pin.to_be_bytes()) {
        *k ^= p;
    }
    Some(key)
}

/// The account route's transport key: the bare table entry (no PIN)
/// XORed with the 16-byte account seed.
pub fn account_transport_key(
    family: ConsoleFamily,
    context: &[u8],
    seed: &[u8; 16],
    c: &InteropConstants,
) -> Option<[u8; 16]> {
    let raw = pin_transport_key(family, context, 0, c)?;
    Some(std::array::from_fn(|i| raw[i] ^ seed[i]))
}

/// PIN route: `wrapped[i] = (material[i] ^ t[i]) ∓ bias + i`
/// (minus 0x2d on PS5, plus 0x29 on PS4).
pub fn wrap_pin_material(
    family: ConsoleFamily,
    material: &[u8; 16],
    context: &[u8],
    c: &InteropConstants,
) -> Option<[u8; 16]> {
    let t = wrap_entry(family, context, c)?;
    Some(std::array::from_fn(|i| {
        let x = material[i] ^ t[i];
        let biased = match family {
            ConsoleFamily::Ps5 => x.wrapping_sub(PS5_PIN_BIAS),
            ConsoleFamily::Ps4 => x.wrapping_add(PS4_PIN_BIAS),
        };
        biased.wrapping_add(i as u8)
    }))
}

/// The inverse of [`wrap_pin_material`].
pub fn unwrap_pin_material(
    family: ConsoleFamily,
    wrapped: &[u8; 16],
    context: &[u8],
    c: &InteropConstants,
) -> Option<[u8; 16]> {
    let t = wrap_entry(family, context, c)?;
    Some(std::array::from_fn(|i| {
        let x = wrapped[i].wrapping_sub(i as u8);
        let unbiased = match family {
            ConsoleFamily::Ps5 => x.wrapping_add(PS5_PIN_BIAS),
            ConsoleFamily::Ps4 => x.wrapping_sub(PS4_PIN_BIAS),
        };
        unbiased ^ t[i]
    }))
}

/// Account route: `wrapped[i] = ((material[i] - i) + 0x2b) ^ t[i]`. The
/// operations run in the opposite order to the PIN route; using the PIN
/// transform here makes the console refuse the request.
pub fn wrap_account_material(
    family: ConsoleFamily,
    material: &[u8; 16],
    context: &[u8],
    c: &InteropConstants,
) -> Option<[u8; 16]> {
    let t = wrap_entry(family, context, c)?;
    Some(std::array::from_fn(|i| material[i].wrapping_sub(i as u8).wrapping_add(ACCOUNT_BIAS) ^ t[i]))
}

/// The inverse of [`wrap_account_material`].
pub fn unwrap_account_material(
    family: ConsoleFamily,
    wrapped: &[u8; 16],
    context: &[u8],
    c: &InteropConstants,
) -> Option<[u8; 16]> {
    let t = wrap_entry(family, context, c)?;
    Some(std::array::from_fn(|i| (wrapped[i] ^ t[i]).wrapping_sub(ACCOUNT_BIAS).wrapping_add(i as u8)))
}

/// Writes wrapped material into the context: bytes 0..8 at
/// [`WRAPPED_LOW`], 8..16 at [`WRAPPED_HIGH`]. `false` if it is too short.
pub fn scatter(wrapped: &[u8; 16], context: &mut [u8]) -> bool {
    if context.len() < WRAPPED_LOW + 8 {
        return false;
    }
    context[WRAPPED_LOW..WRAPPED_LOW + 8].copy_from_slice(&wrapped[..8]);
    context[WRAPPED_HIGH..WRAPPED_HIGH + 8].copy_from_slice(&wrapped[8..]);
    true
}

/// Reads wrapped material back out of a context.
pub fn gather(context: &[u8]) -> Option<[u8; 16]> {
    if context.len() < WRAPPED_LOW + 8 {
        return None;
    }
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&context[WRAPPED_LOW..WRAPPED_LOW + 8]);
    out[8..].copy_from_slice(&context[WRAPPED_HIGH..WRAPPED_HIGH + 8]);
    Some(out)
}

/// The field cipher keys for a registration exchange: the transport key in
/// place of `out1`, the client's material in place of `out2`, and the
/// family's context key. Use with [`crate::control::ControlFieldCipher`].
pub fn registration_field_keys(
    family: ConsoleFamily,
    transport_key: [u8; 16],
    material: [u8; 16],
    c: &InteropConstants,
) -> Option<(SessionKeys, ContextKey)> {
    Some((SessionKeys { out1: transport_key, out2: material }, family_context_key(family, c)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::tests::synthetic;

    fn context() -> Vec<u8> {
        (0..CONTEXT_LENGTH).map(|i| (i * 7 + 1) as u8).collect()
    }

    #[test]
    fn wraps_invert_for_both_routes_and_families() {
        let c = synthetic();
        let ctx = context();
        let material: [u8; 16] = std::array::from_fn(|i| (i * 13 + 5) as u8);
        for family in [ConsoleFamily::Ps5, ConsoleFamily::Ps4] {
            let pin = wrap_pin_material(family, &material, &ctx, &c).unwrap();
            assert_eq!(unwrap_pin_material(family, &pin, &ctx, &c), Some(material));
            let account = wrap_account_material(family, &material, &ctx, &c).unwrap();
            assert_ne!(account, pin, "the account wrap is a different transform");
            assert_eq!(unwrap_account_material(family, &account, &ctx, &c), Some(material));
        }
        assert_ne!(
            wrap_pin_material(ConsoleFamily::Ps5, &material, &ctx, &c),
            wrap_pin_material(ConsoleFamily::Ps4, &material, &ctx, &c)
        );
    }

    #[test]
    fn the_pin_goes_big_endian_into_the_last_four_key_bytes() {
        let c = synthetic();
        let ctx = context();
        let bare = pin_transport_key(ConsoleFamily::Ps5, &ctx, 0, &c).unwrap();
        let index = usize::from(ctx[c.selector_offset.unwrap()] & 0x1f);
        assert_eq!(&bare, entry(c.registration_table.as_ref().unwrap(), index));

        let keyed = pin_transport_key(ConsoleFamily::Ps5, &ctx, 0x0102_0304, &c).unwrap();
        assert_eq!(keyed[..12], bare[..12]);
        assert_eq!(keyed[12..], [bare[12] ^ 1, bare[13] ^ 2, bare[14] ^ 3, bare[15] ^ 4]);

        let seed = [0x5a; 16];
        let account = account_transport_key(ConsoleFamily::Ps5, &ctx, &seed, &c).unwrap();
        assert_eq!(account, std::array::from_fn(|i| bare[i] ^ 0x5a));
    }

    #[test]
    fn scatter_and_gather_use_the_two_offsets() {
        let mut ctx = vec![0u8; CONTEXT_LENGTH];
        let wrapped: [u8; 16] = std::array::from_fn(|i| i as u8 + 1);
        assert!(scatter(&wrapped, &mut ctx));
        assert_eq!(ctx[WRAPPED_LOW], 1);
        assert_eq!(ctx[WRAPPED_HIGH], 9);
        assert_eq!(gather(&ctx), Some(wrapped));
        assert!(!scatter(&wrapped, &mut [0; 100]));
        assert_eq!(gather(&[0; 100]), None);
    }

    #[test]
    fn missing_tables_or_a_short_context_are_refused() {
        let empty = InteropConstants::default();
        let ctx = context();
        assert_eq!(pin_transport_key(ConsoleFamily::Ps5, &ctx, 1, &empty), None);
        assert_eq!(wrap_pin_material(ConsoleFamily::Ps4, &[0; 16], &ctx, &empty), None);
        assert_eq!(pin_transport_key(ConsoleFamily::Ps5, &[0; 10], 1, &synthetic()), None);
        assert_eq!(registration_field_keys(ConsoleFamily::Ps4, [0; 16], [0; 16], &empty), None);
    }
}
