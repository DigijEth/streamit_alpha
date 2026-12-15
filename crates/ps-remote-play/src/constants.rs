//! Sony's interoperability constants.
//!
//! Session control and pairing compute against fixed tables and keys from
//! Sony's own clients, identical for every console and account. They are
//! built in from `data/interop-constants.json` ([`InteropConstants::bundled`],
//! the default `bundled-constants` feature); a user can load their own file
//! instead ([`InteropConstants::load`]). The format, shared with Ripcord's
//! `halyard-v1-constants.json` plus the PS3 keys:
//!
//! ```json
//! {
//!   "kdfTable1": "<512 bytes, hex>",        "kdfTable2": "…",
//!   "ps4KdfTable1": "…",                    "ps4KdfTable2": "…",
//!   "registrationTable": "…",               "materialWrapTable": "…",
//!   "ps4RegistrationTable": "…",            "ps4MaterialWrapTable": "…",
//!   "selectorOffset": <number>,
//!   "contextKeys": { "codecInHigh": "<16 bytes, hex>", "selectorOne": "…",
//!                    "selectorZero": "…", "fallbackZero": "…" },
//!   "ps3SessionKeys": { "skey0": "<16 bytes, hex>", "skey1": "…", "skey2": "…" }
//! }
//! ```
//!
//! Every field is optional: a file without the PS4 tables pairs and connects
//! PS5s only, and the reverse. Other keys in the file are ignored.

use std::path::Path;

use serde::Deserialize;

/// One 32-entry × 16-byte table.
pub type Table = [u8; 512];

/// The loaded constants. A field is `None` when the file did not have it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteropConstants {
    pub kdf_table1: Option<Table>,
    pub kdf_table2: Option<Table>,
    pub ps4_kdf_table1: Option<Table>,
    pub ps4_kdf_table2: Option<Table>,
    pub registration_table: Option<Table>,
    pub material_wrap_table: Option<Table>,
    pub ps4_registration_table: Option<Table>,
    pub ps4_material_wrap_table: Option<Table>,
    /// Where in a registration context the transport key's table selector sits.
    pub selector_offset: Option<usize>,
    pub ctx_codec_in_high: Option<[u8; 16]>,
    pub ctx_selector_one: Option<[u8; 16]>,
    pub ctx_selector_zero: Option<[u8; 16]>,
    pub ctx_fallback_zero: Option<[u8; 16]>,
    /// PS3 Remote Play's three session keys.
    pub ps3_keys: Option<crate::ps3::Ps3SessionKeys>,
    /// The `Client-Type` value pairing declares: 64 hex digits, sent as text.
    pub client_type: Option<String>,
    /// The PSN sign-in client of Sony's Remote Play app (`psnOauth`), for
    /// "Sign in with PlayStation". `None`: sign-in is unavailable and the
    /// account id is typed in.
    pub psn_oauth: Option<PsnOauthClient>,
}

/// An OAuth client id and secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsnOauthClient {
    pub client_id: String,
    pub client_secret: String,
}

/// Why a constants file could not be used.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConstantsError {
    #[error("couldn't read the constants file: {0}")]
    Read(String),
    #[error("the constants file is not valid JSON: {0}")]
    Json(String),
    #[error("{field}: {problem}")]
    Field { field: &'static str, problem: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    kdf_table1: Option<String>,
    kdf_table2: Option<String>,
    ps4_kdf_table1: Option<String>,
    ps4_kdf_table2: Option<String>,
    registration_table: Option<String>,
    material_wrap_table: Option<String>,
    ps4_registration_table: Option<String>,
    ps4_material_wrap_table: Option<String>,
    selector_offset: Option<usize>,
    #[serde(default)]
    context_keys: RawContextKeys,
    ps3_session_keys: Option<RawPs3Keys>,
    client_type: Option<String>,
    psn_oauth: Option<RawOauth>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOauth {
    client_id: Option<String>,
    client_secret: Option<String>,
}

#[derive(Deserialize)]
struct RawPs3Keys {
    skey0: Option<String>,
    skey1: Option<String>,
    skey2: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawContextKeys {
    codec_in_high: Option<String>,
    selector_one: Option<String>,
    selector_zero: Option<String>,
    fallback_zero: Option<String>,
}

fn hex_bytes<const N: usize>(field: &'static str, value: &Option<String>) -> Result<Option<[u8; N]>, ConstantsError> {
    let Some(text) = value else { return Ok(None) };
    let text = text.trim();
    let problem = |problem: String| ConstantsError::Field { field, problem };
    if text.len() != N * 2 {
        return Err(problem(format!("expected {N} bytes ({} hex digits), found {} digits", N * 2, text.len())));
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| problem("not valid hex".into()))?;
    }
    Ok(Some(out))
}

impl InteropConstants {
    pub fn parse(json: &str) -> Result<Self, ConstantsError> {
        let raw: RawFile = serde_json::from_str(json).map_err(|e| ConstantsError::Json(e.to_string()))?;
        Ok(Self {
            kdf_table1: hex_bytes("kdfTable1", &raw.kdf_table1)?,
            kdf_table2: hex_bytes("kdfTable2", &raw.kdf_table2)?,
            ps4_kdf_table1: hex_bytes("ps4KdfTable1", &raw.ps4_kdf_table1)?,
            ps4_kdf_table2: hex_bytes("ps4KdfTable2", &raw.ps4_kdf_table2)?,
            registration_table: hex_bytes("registrationTable", &raw.registration_table)?,
            material_wrap_table: hex_bytes("materialWrapTable", &raw.material_wrap_table)?,
            ps4_registration_table: hex_bytes("ps4RegistrationTable", &raw.ps4_registration_table)?,
            ps4_material_wrap_table: hex_bytes("ps4MaterialWrapTable", &raw.ps4_material_wrap_table)?,
            selector_offset: raw.selector_offset,
            ctx_codec_in_high: hex_bytes("contextKeys.codecInHigh", &raw.context_keys.codec_in_high)?,
            ctx_selector_one: hex_bytes("contextKeys.selectorOne", &raw.context_keys.selector_one)?,
            ctx_selector_zero: hex_bytes("contextKeys.selectorZero", &raw.context_keys.selector_zero)?,
            ctx_fallback_zero: hex_bytes("contextKeys.fallbackZero", &raw.context_keys.fallback_zero)?,
            ps3_keys: match raw.ps3_session_keys {
                None => None,
                Some(k) => match (
                    hex_bytes("ps3SessionKeys.skey0", &k.skey0)?,
                    hex_bytes("ps3SessionKeys.skey1", &k.skey1)?,
                    hex_bytes("ps3SessionKeys.skey2", &k.skey2)?,
                ) {
                    (Some(skey0), Some(skey1), Some(skey2)) => {
                        Some(crate::ps3::Ps3SessionKeys { skey0, skey1, skey2 })
                    }
                    _ => None,
                },
            },
            client_type: match raw.client_type {
                None => None,
                Some(text) => {
                    let text = text.trim().to_ascii_lowercase();
                    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(ConstantsError::Field {
                            field: "clientType",
                            problem: "expected 64 hex digits".into(),
                        });
                    }
                    Some(text)
                }
            },
            psn_oauth: raw.psn_oauth.and_then(|o| match (o.client_id, o.client_secret) {
                (Some(id), Some(secret)) if !id.trim().is_empty() && !secret.trim().is_empty() => {
                    Some(PsnOauthClient { client_id: id.trim().to_string(), client_secret: secret.trim().to_string() })
                }
                _ => None,
            }),
        })
    }

    /// The constants built into this crate (`data/interop-constants.json`).
    #[cfg(feature = "bundled-constants")]
    pub fn bundled() -> Self {
        Self::parse(include_str!("../data/interop-constants.json")).expect("the bundled constants file is valid")
    }

    /// Whether the PS3 session keys are present.
    pub fn has_ps3(&self) -> bool {
        self.ps3_keys.is_some()
    }

    pub fn load(path: &Path) -> Result<Self, ConstantsError> {
        let text = std::fs::read_to_string(path).map_err(|e| ConstantsError::Read(e.to_string()))?;
        Self::parse(&text)
    }

    /// Whether everything a PS5 needs to pair and connect is present.
    pub fn has_ps5(&self) -> bool {
        self.kdf_table1.is_some()
            && self.kdf_table2.is_some()
            && self.registration_table.is_some()
            && self.material_wrap_table.is_some()
            && self.selector_offset.is_some()
            && self.ctx_selector_one.is_some()
    }

    /// Whether everything a PS4 needs to pair and connect is present.
    pub fn has_ps4(&self) -> bool {
        self.ps4_kdf_table1.is_some()
            && self.ps4_kdf_table2.is_some()
            && self.ps4_registration_table.is_some()
            && self.ps4_material_wrap_table.is_some()
            && self.selector_offset.is_some()
            && self.ctx_selector_zero.is_some()
    }
}

/// Entry `index` (0..32) of a table.
pub(crate) fn entry(table: &Table, index: usize) -> &[u8; 16] {
    table[index * 16..index * 16 + 16].try_into().expect("16-byte entry")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Synthetic stand-ins with the real file's shape. Not Sony's values.
    pub(crate) fn synthetic() -> InteropConstants {
        let table = |seed: u8| -> Table { std::array::from_fn(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)) };
        InteropConstants {
            kdf_table1: Some(table(1)),
            kdf_table2: Some(table(2)),
            ps4_kdf_table1: Some(table(3)),
            ps4_kdf_table2: Some(table(4)),
            registration_table: Some(table(5)),
            material_wrap_table: Some(table(6)),
            ps4_registration_table: Some(table(7)),
            ps4_material_wrap_table: Some(table(8)),
            selector_offset: Some(0x18d),
            ctx_codec_in_high: Some([0xa1; 16]),
            ctx_selector_one: Some([0xb1; 16]),
            ctx_selector_zero: Some([0xc1; 16]),
            ctx_fallback_zero: Some([0xd1; 16]),
            ps3_keys: None,
            client_type: Some("ab".repeat(32)),
            psn_oauth: Some(PsnOauthClient { client_id: "test-client".into(), client_secret: "test-secret".into() }),
        }
    }

    #[test]
    fn the_psn_sign_in_client_is_optional() {
        let with = InteropConstants::parse(r#"{"psnOauth":{"clientId":"a","clientSecret":"b"}}"#).unwrap();
        assert_eq!(with.psn_oauth.unwrap().client_id, "a");
        let empty = InteropConstants::parse(r#"{"psnOauth":{"clientId":"","clientSecret":"b"}}"#).unwrap();
        assert!(empty.psn_oauth.is_none());
        assert!(InteropConstants::parse("{}").unwrap().psn_oauth.is_none());
    }

    /// The built-in file loads and covers every console family.
    #[cfg(feature = "bundled-constants")]
    #[test]
    fn the_bundled_constants_cover_ps5_ps4_and_ps3() {
        let c = InteropConstants::bundled();
        assert!(c.has_ps5(), "PS5 tables");
        assert!(c.has_ps4(), "PS4 tables");
        assert!(c.has_ps3(), "PS3 session keys");
        assert!(c.client_type.is_some(), "pairing's Client-Type");
    }

    #[test]
    fn a_file_in_ripcords_format_loads() {
        let t = "ab".repeat(512);
        let k = "cd".repeat(16);
        let ct = "ef".repeat(32);
        let json = format!(
            r#"{{"kdfTable1":"{t}","kdfTable2":"{t}","registrationTable":"{t}","materialWrapTable":"{t}",
                "selectorOffset":397,"clientType":"{ct}","contextKeys":{{"selectorOne":"{k}"}}}}"#
        );
        let c = InteropConstants::parse(&json).unwrap();
        assert_eq!(c.kdf_table1.unwrap()[0], 0xab);
        assert_eq!(c.selector_offset, Some(397));
        assert_eq!(c.ctx_selector_one, Some([0xcd; 16]));
        assert!(c.has_ps5());
        assert!(!c.has_ps4(), "no PS4 tables in this file");
    }

    #[test]
    fn bad_fields_are_named() {
        let short = InteropConstants::parse(r#"{"kdfTable1":"abcd"}"#).unwrap_err();
        assert!(matches!(short, ConstantsError::Field { field: "kdfTable1", .. }), "{short}");
        let bad_hex = format!(r#"{{"contextKeys":{{"selectorOne":"{}"}}}}"#, "zz".repeat(16));
        assert!(matches!(
            InteropConstants::parse(&bad_hex).unwrap_err(),
            ConstantsError::Field { field: "contextKeys.selectorOne", .. }
        ));
        assert!(matches!(InteropConstants::parse("not json").unwrap_err(), ConstantsError::Json(_)));
        assert_eq!(InteropConstants::parse("{}").unwrap(), InteropConstants::default());
    }
}
