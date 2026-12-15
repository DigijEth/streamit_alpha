//! Pairing a PS4 or PS5 with StreamIt: `POST /sie/<ps5|ps4>/rp/sess/rgst`
//! on TCP 9295, once per console.
//!
//! The body is a random 0x1e0-byte context with the client's wrapped
//! material scattered into it ([`crate::registration`]), then one encrypted
//! field: `Client-Type: <hex>\r\nNp-AccountId: <base64>\r\n`. The console
//! answers with the pairing record, encrypted with the same transport key:
//! `PS5-RegistKey` (or `PS4-`), `RP-Key` (the companion) and `RP-KeyType`.
//! A wrong PIN shows up as a reply that does not decrypt to a record.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

use crate::constants::InteropConstants;
use crate::control::{field_iv, SessionKeys};
use crate::discovery::ConsoleFamily;
use crate::primitives::{cfb_decrypt, cfb_encrypt};
use crate::registration::{
    account_transport_key, pin_transport_key, registration_field_keys, scatter, wrap_account_material,
    wrap_pin_material, CONTEXT_LENGTH,
};

/// The encrypted field's counter.
const FIELD_COUNTER: u64 = 0;

/// `Np-AccountId`: a numeric PSN account id as the base64 of a
/// little-endian u64; anything else as the base64 of its text.
pub fn encode_account_id(account_id: &str) -> String {
    let t = account_id.trim();
    let digits = t.strip_prefix('+').unwrap_or(t);
    match digits.parse::<u64>() {
        Ok(n) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => B64.encode(n.to_le_bytes()),
        _ => B64.encode(account_id.as_bytes()),
    }
}

/// What a successful pairing gives: everything a session needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRecord {
    pub family: ConsoleFamilyTag,
    /// The registration key's bytes (8 ASCII hex digits).
    pub registkey: Vec<u8>,
    /// The companion key (`RP-Key`), hex.
    pub companion_hex: String,
    pub key_type: i32,
}

/// `ConsoleFamily` in a form that saves to JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleFamilyTag {
    Ps4,
    Ps5,
}

impl From<ConsoleFamilyTag> for ConsoleFamily {
    fn from(tag: ConsoleFamilyTag) -> Self {
        match tag {
            ConsoleFamilyTag::Ps4 => ConsoleFamily::Ps4,
            ConsoleFamilyTag::Ps5 => ConsoleFamily::Ps5,
        }
    }
}

impl PairingRecord {
    pub fn companion(&self) -> Option<[u8; 16]> {
        decode_hex(&self.companion_hex)?.try_into().ok()
    }

    /// The pairing in the form [`crate::session::connect`] takes.
    pub fn session_pairing(&self) -> Option<crate::session::Pairing> {
        Some(crate::session::Pairing {
            family: self.family.into(),
            registkey: self.registkey.as_slice().try_into().ok()?,
            companion: self.companion()?,
        })
    }
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Parses the decrypted reply body's `Key: Value` lines. `None` without a
/// registration key or a 16-byte `RP-Key`.
pub fn parse_record(decrypted: &[u8]) -> Option<PairingRecord> {
    let text = String::from_utf8_lossy(decrypted);
    let mut fields = std::collections::HashMap::new();
    for line in text.split('\n') {
        if let Some((name, value)) = line.split_once(':') {
            fields.insert(name.trim().to_ascii_lowercase(), value.trim_matches(['\r', ' ', '\t']).to_string());
        }
    }
    let (family, key) = match (fields.get("ps5-registkey"), fields.get("ps4-registkey")) {
        (Some(k), _) => (ConsoleFamilyTag::Ps5, k),
        (None, Some(k)) => (ConsoleFamilyTag::Ps4, k),
        _ => return None,
    };
    let registkey = decode_hex(key).unwrap_or_else(|| key.as_bytes().to_vec());
    let companion = decode_hex(fields.get("rp-key")?)?;
    if companion.len() != 16 {
        return None;
    }
    Some(PairingRecord {
        family,
        registkey,
        companion_hex: companion.iter().map(|b| format!("{b:02x}")).collect(),
        key_type: fields.get("rp-keytype").and_then(|v| v.trim().parse().ok()).unwrap_or(0),
    })
}

/// Why pairing failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// Missing account id or client address, or no tables for this family.
    BadParams,
    Malformed,
    /// The console refused, with its reason code.
    Refused { status: u16, reason: Option<String> },
    /// The reply did not decrypt to a record: almost always a wrong PIN.
    WrongPinOrAccount,
    Io(String),
}

/// One pairing attempt: it builds the request and opens the reply with the
/// same transport key.
pub struct PairingExchange {
    keys: SessionKeys,
    ctx: crate::control::ContextKey,
}

/// Which way the client proves it may pair.
pub enum Route<'a> {
    /// The 8-digit code the console shows.
    Pin(u32),
    /// The 16-byte seed of the account (no-PIN) route.
    AccountSeed(&'a [u8; 16]),
}

impl PairingExchange {
    /// Builds the request. `client_ip` is this PC's address on the
    /// console's network.
    pub fn new(
        family: ConsoleFamily,
        route: Route<'_>,
        account_id: &str,
        client_ip: &str,
        constants: &InteropConstants,
    ) -> Result<(Self, Vec<u8>), PairError> {
        let mut context = [0u8; CONTEXT_LENGTH];
        OsRng.fill_bytes(&mut context);
        let mut material = [0u8; 16];
        OsRng.fill_bytes(&mut material);
        Self::with_random(family, route, account_id, client_ip, constants, context, material)
    }

    fn with_random(
        family: ConsoleFamily,
        route: Route<'_>,
        account_id: &str,
        client_ip: &str,
        c: &InteropConstants,
        mut context: [u8; CONTEXT_LENGTH],
        material: [u8; 16],
    ) -> Result<(Self, Vec<u8>), PairError> {
        if account_id.trim().is_empty() || client_ip.is_empty() {
            return Err(PairError::BadParams);
        }
        let client_type = c.client_type.as_deref().ok_or(PairError::BadParams)?;
        let (wrapped, transport_key) = match route {
            Route::Pin(pin) => {
                let wrapped = wrap_pin_material(family, &material, &context, c).ok_or(PairError::BadParams)?;
                scatter(&wrapped, &mut context);
                (wrapped, pin_transport_key(family, &context, pin, c).ok_or(PairError::BadParams)?)
            }
            Route::AccountSeed(seed) => {
                let wrapped = wrap_account_material(family, &material, &context, c).ok_or(PairError::BadParams)?;
                scatter(&wrapped, &mut context);
                (wrapped, account_transport_key(family, &context, seed, c).ok_or(PairError::BadParams)?)
            }
        };
        let _ = wrapped;
        let (keys, ctx) = registration_field_keys(family, transport_key, material, c).ok_or(PairError::BadParams)?;

        let mut field =
            format!("Client-Type: {client_type}\r\nNp-AccountId: {}\r\n", encode_account_id(account_id)).into_bytes();
        cfb_encrypt(&keys.out1, &field_iv(&ctx, &keys.out2, FIELD_COUNTER), &mut field);
        let mut body = context.to_vec();
        body.extend_from_slice(&field);

        let mut request = format!(
            "POST /sie/{}/rp/sess/rgst HTTP/1.1\r\nHOST: {client_ip}\r\nUser-Agent: remoteplay Windows\r\n\
             Connection: close\r\nContent-Length: {}\r\nRP-Version: {}\r\n\r\n",
            family.url_segment(),
            body.len(),
            family.rp_version(),
        )
        .into_bytes();
        request.extend_from_slice(&body);
        Ok((Self { keys, ctx }, request))
    }

    /// Opens the console's reply into a pairing record.
    pub fn open(&self, response: &[u8]) -> Result<PairingRecord, PairError> {
        let sep = response.windows(4).position(|w| w == b"\r\n\r\n").ok_or(PairError::Malformed)?;
        let head = String::from_utf8_lossy(&response[..sep]);
        let mut lines = head.split("\r\n");
        let status: u16 =
            lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).ok_or(PairError::Malformed)?;
        let reason = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(n, _)| n.trim().eq_ignore_ascii_case("RP-Application-Reason"))
            .map(|(_, v)| v.trim().to_string());
        if !(200..300).contains(&status) {
            return Err(PairError::Refused { status, reason });
        }
        let body = &response[sep + 4..];
        if body.is_empty() {
            return Err(PairError::WrongPinOrAccount);
        }
        let mut plain = body.to_vec();
        cfb_decrypt(&self.keys.out1, &field_iv(&self.ctx, &self.keys.out2, FIELD_COUNTER), &mut plain);
        parse_record(&plain).ok_or(PairError::WrongPinOrAccount)
    }
}

/// Pairs with the console at `console` (port 9295) using its on-screen PIN.
pub fn pair_with_pin(
    console: SocketAddr,
    family: ConsoleFamily,
    pin: u32,
    account_id: &str,
    client_ip: &str,
    constants: &InteropConstants,
    timeout: Duration,
) -> Result<PairingRecord, PairError> {
    let io = |e: std::io::Error| PairError::Io(e.to_string());
    let (exchange, request) = PairingExchange::new(family, Route::Pin(pin), account_id, client_ip, constants)?;
    let mut stream = TcpStream::connect_timeout(&console, timeout).map_err(io)?;
    stream.set_read_timeout(Some(timeout)).map_err(io)?;
    stream.write_all(&request).map_err(io)?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).map_err(io)?;
    exchange.open(&response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::tests::synthetic;

    #[test]
    fn account_ids_encode_as_the_console_expects() {
        assert_eq!(encode_account_id(" 1234567890123456 "), "wLqKPNViBAA=");
        assert_eq!(encode_account_id("+1"), B64.encode(1u64.to_le_bytes()));
        assert_eq!(encode_account_id("18446744073709551616"), B64.encode("18446744073709551616"));
        assert_eq!(encode_account_id("psn-name"), B64.encode("psn-name"));
    }

    #[test]
    fn records_parse_and_need_a_key_and_companion() {
        let rec =
            parse_record(b"PS5-RegistKey: 3161326233633464\r\nRP-Key: 000102030405060708090a0b0c0d0e0f\r\nRP-KeyType: 2\r\n")
                .unwrap();
        assert_eq!(rec.registkey, b"1a2b3c4d");
        assert_eq!(rec.family, ConsoleFamilyTag::Ps5);
        assert_eq!(rec.key_type, 2);
        assert_eq!(rec.companion().unwrap()[15], 0x0f);
        let session = rec.session_pairing().unwrap();
        assert_eq!(session.registkey, *b"1a2b3c4d");
        assert_eq!(parse_record(b"PS5-RegistKey: 3161326233633464\r\n"), None);
        assert_eq!(
            parse_record(b"PS4-RegistKey: 3161326233633464\r\nRP-Key: 000102030405060708090a0b0c0d0e0f\r\n")
                .unwrap()
                .family,
            ConsoleFamilyTag::Ps4
        );
    }

    fn console_reply(exchange: &PairingExchange, record: &[u8]) -> Vec<u8> {
        let mut body = record.to_vec();
        cfb_encrypt(&exchange.keys.out1, &field_iv(&exchange.ctx, &exchange.keys.out2, FIELD_COUNTER), &mut body);
        [b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), body].concat()
    }

    #[test]
    fn a_pin_exchange_opens_its_reply_and_a_wrong_pin_does_not() {
        let c = synthetic();
        let context = [3u8; CONTEXT_LENGTH];
        let (exchange, request) = PairingExchange::with_random(
            ConsoleFamily::Ps5,
            Route::Pin(12345678),
            "1234567890123456",
            "192.0.2.9",
            &c,
            context,
            [7; 16],
        )
        .unwrap();
        let text = String::from_utf8_lossy(&request);
        assert!(text.starts_with("POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\nHOST: 192.0.2.9\r\n"));
        assert!(text.contains("RP-Version: 1.0\r\n"));
        let body_start = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let body = &request[body_start..];
        assert!(text.contains(&format!("Content-Length: {}\r\n", body.len())));
        assert!(body.len() > CONTEXT_LENGTH);

        // The console decrypts the field with the transport key it derives the same way.
        let mut field = body[CONTEXT_LENGTH..].to_vec();
        cfb_decrypt(&exchange.keys.out1, &field_iv(&exchange.ctx, &exchange.keys.out2, 0), &mut field);
        let field = String::from_utf8(field).unwrap();
        assert!(field.starts_with(&format!("Client-Type: {}\r\n", "ab".repeat(32))));
        assert!(field.contains("Np-AccountId: wLqKPNViBAA=\r\n"));

        let record = b"PS5-RegistKey: 3161326233633464\r\nRP-Key: 000102030405060708090a0b0c0d0e0f\r\n";
        let reply = console_reply(&exchange, record);
        assert_eq!(exchange.open(&reply).unwrap().registkey, b"1a2b3c4d");

        let (wrong, _) = PairingExchange::with_random(
            ConsoleFamily::Ps5,
            Route::Pin(87654321),
            "1",
            "192.0.2.9",
            &c,
            context,
            [7; 16],
        )
        .unwrap();
        assert_eq!(wrong.open(&reply), Err(PairError::WrongPinOrAccount));
        assert_eq!(
            exchange.open(b"HTTP/1.1 403 Forbidden\r\nRP-Application-Reason: 80108b09\r\n\r\n"),
            Err(PairError::Refused { status: 403, reason: Some("80108b09".into()) })
        );
    }

    #[test]
    fn missing_inputs_are_refused() {
        let c = synthetic();
        assert!(matches!(
            PairingExchange::new(ConsoleFamily::Ps5, Route::Pin(1), "", "192.0.2.9", &c),
            Err(PairError::BadParams)
        ));
        assert!(matches!(
            PairingExchange::new(ConsoleFamily::Ps5, Route::Pin(1), "1", "192.0.2.9", &InteropConstants::default()),
            Err(PairError::BadParams)
        ));
    }
}
