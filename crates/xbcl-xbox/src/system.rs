//! System services the dashboard and games lean on: the crypto helpers, system memory, calendar
//! time conversion, the system microcontroller (SMC) and SMBus, locks, and a few "say yes" calls
//! about volumes and settings. Defaults are chosen to look like an ordinary retail console with
//! nothing unusual attached; each assumption is noted where it is made.

use crate::crypto::{self, Sha1};
use crate::kernel::{Kernel, Outcome, STATUS_INVALID_PARAMETER, STATUS_SUCCESS};
use crate::memory::GuestMemory;

/// Days from 1601-01-01 (the NT epoch) to 1970-01-01.
const DAYS_1601_TO_1970: i64 = 134_774;

/// (year, month 1-12, day) of a day count since 1970-01-01 (Howard Hinnant's civil-date algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * i64::from(if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

impl Kernel {
    /// `RtlTimeToTimeFields(&time, &fields)`: 100 ns ticks since 1601 to year, month, day, hour, ...
    pub(crate) fn rtl_time_to_time_fields(&mut self, mem: &mut dyn GuestMemory, time: u32, fields: u32) -> Outcome {
        let Some(t) = mem.read_u64(time) else { return Outcome::BadAddress };
        let ticks_per_day = 864_000_000_000u64;
        let days = (t / ticks_per_day) as i64;
        let within = t % ticks_per_day;
        let (y, m, d) = civil_from_days(days - DAYS_1601_TO_1970);
        let (ms, secs) = ((within / 10_000) % 1000, within / 10_000_000);
        let weekday = (days + 1).rem_euclid(7); // 1601-01-01 was a Monday; 0 = Sunday
        let words = [y as u16, m as u16, d as u16, (secs / 3600) as u16, ((secs / 60) % 60) as u16, (secs % 60) as u16, ms as u16, weekday as u16];
        for (i, w) in words.iter().enumerate() {
            if !mem.write_u16(fields + 2 * i as u32, *w) {
                return Outcome::BadAddress;
            }
        }
        Outcome::Return(0)
    }

    /// `RtlTimeFieldsToTime(&fields, &time)`: the reverse; returns TRUE for valid fields.
    pub(crate) fn rtl_time_fields_to_time(&mut self, mem: &mut dyn GuestMemory, fields: u32, time: u32) -> Outcome {
        let mut f = [0u16; 8];
        for (i, slot) in f.iter_mut().enumerate() {
            let Some(v) = mem.read_u16(fields + 2 * i as u32) else { return Outcome::BadAddress };
            *slot = v;
        }
        let valid = (1..=12).contains(&f[1]) && (1..=31).contains(&f[2]) && f[3] < 24 && f[4] < 60 && f[5] < 60 && f[6] < 1000 && f[0] >= 1601;
        if !valid {
            return Outcome::Return(0);
        }
        let days = days_from_civil(i64::from(f[0]), u32::from(f[1]), u32::from(f[2])) + DAYS_1601_TO_1970;
        let secs = u64::from(f[3]) * 3600 + u64::from(f[4]) * 60 + u64::from(f[5]);
        let ticks = days as u64 * 864_000_000_000 + secs * 10_000_000 + u64::from(f[6]) * 10_000;
        Outcome::Return(u32::from(mem.write_u64(time, ticks)))
    }

    pub(crate) fn xc_sha_init(&mut self, ctx: u32) -> Outcome {
        self.sha.insert(ctx, Sha1::new());
        Outcome::Return(0)
    }

    pub(crate) fn xc_sha_update(&mut self, mem: &mut dyn GuestMemory, ctx: u32, data: u32, len: u32) -> Outcome {
        let mut buf = vec![0u8; len as usize];
        if len > 0 && !mem.read(data, &mut buf) {
            return Outcome::BadAddress;
        }
        self.sha.entry(ctx).or_default().update(&buf);
        Outcome::Return(0)
    }

    pub(crate) fn xc_sha_final(&mut self, mem: &mut dyn GuestMemory, ctx: u32, digest: u32) -> Outcome {
        let sha = self.sha.remove(&ctx).unwrap_or_default();
        if mem.write(digest, &sha.finish()) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `XcHMAC(key, key_len, data1, len1, data2, len2, digest)`.
    pub(crate) fn xc_hmac(&mut self, mem: &mut dyn GuestMemory, a: &dyn Fn(usize) -> u32) -> Outcome {
        let read = |mem: &mut dyn GuestMemory, ptr: u32, len: u32| -> Option<Vec<u8>> {
            let mut b = vec![0u8; len as usize];
            (len == 0 || mem.read(ptr, &mut b)).then_some(b)
        };
        let (Some(key), Some(d1), Some(d2)) = (read(mem, a(0), a(1)), read(mem, a(2), a(3)), read(mem, a(4), a(5))) else { return Outcome::BadAddress };
        let mac = crypto::hmac_sha1(&key, &[&d1, &d2]);
        if mem.write(a(6), &mac) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `XcRC4Key(state, key_len, key)`: the cipher state lives in the caller's 258-byte buffer.
    pub(crate) fn xc_rc4_key(&mut self, mem: &mut dyn GuestMemory, state: u32, len: u32, key: u32) -> Outcome {
        let mut k = vec![0u8; len as usize];
        if !mem.read(key, &mut k) || k.is_empty() {
            return Outcome::BadAddress;
        }
        let mut st = [0u8; crypto::RC4_STATE];
        crypto::rc4_key(&mut st, &k);
        if mem.write(state, &st) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    pub(crate) fn xc_rc4_crypt(&mut self, mem: &mut dyn GuestMemory, state: u32, len: u32, data: u32) -> Outcome {
        let mut st = [0u8; crypto::RC4_STATE];
        let mut buf = vec![0u8; len as usize];
        if !mem.read(state, &mut st) || !mem.read(data, &mut buf) {
            return Outcome::BadAddress;
        }
        crypto::rc4_crypt(&mut st, &mut buf);
        if mem.write(state, &st) && mem.write(data, &buf) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `XcKeyTable(cipher, table, key)`: the table is opaque to the game, so it just holds the cipher
    /// number and the raw key (8 bytes for DES, 24 for triple DES).
    pub(crate) fn xc_key_table(&mut self, mem: &mut dyn GuestMemory, cipher: u32, table: u32, key: u32) -> Outcome {
        let len = if cipher == 0 { 8 } else { 24 };
        let mut k = vec![0u8; len];
        if !mem.read(key, &mut k) || !mem.write_u32(table, cipher) || !mem.write(table + 4, &k) {
            return Outcome::BadAddress;
        }
        Outcome::Return(0)
    }

    fn cipher_key(mem: &dyn GuestMemory, table: u32) -> Option<Vec<u8>> {
        let cipher = mem.read_u32(table)?;
        let mut k = vec![0u8; if cipher == 0 { 8 } else { 24 }];
        mem.read(table + 4, &mut k).then_some(k)
    }

    /// `XcBlockCrypt(cipher, out, in, table, op)` on one 8-byte block (op 1 = encrypt, 0 = decrypt).
    pub(crate) fn xc_block_crypt(&mut self, mem: &mut dyn GuestMemory, out: u32, input: u32, table: u32, op: u32) -> Outcome {
        let (Some(key), Some(mut block)) = (Self::cipher_key(mem, table), Some([0u8; 8])) else { return Outcome::BadAddress };
        if !mem.read(input, &mut block) {
            return Outcome::BadAddress;
        }
        let result = crypto::block_crypt(&key, block, op == 0);
        if mem.write(out, &result) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `XcBlockCryptCBC(cipher, length, out, in, table, op, feedback)`: cipher block chaining over
    /// whole 8-byte blocks, the feedback buffer holding the running initialisation vector.
    pub(crate) fn xc_block_crypt_cbc(&mut self, mem: &mut dyn GuestMemory, a: &dyn Fn(usize) -> u32) -> Outcome {
        let (length, out, input, table, op, feedback) = (a(1), a(2), a(3), a(4), a(5), a(6));
        let Some(key) = Self::cipher_key(mem, table) else { return Outcome::BadAddress };
        let mut iv = [0u8; 8];
        let mut data = vec![0u8; (length & !7) as usize];
        if !mem.read(feedback, &mut iv) || !mem.read(input, &mut data) {
            return Outcome::BadAddress;
        }
        let encrypt = op != 0;
        for chunk in data.chunks_exact_mut(8) {
            let block: [u8; 8] = chunk.try_into().unwrap();
            if encrypt {
                let x: [u8; 8] = std::array::from_fn(|i| block[i] ^ iv[i]);
                iv = crypto::block_crypt(&key, x, false);
                chunk.copy_from_slice(&iv);
            } else {
                let plain = crypto::block_crypt(&key, block, true);
                for (i, c) in chunk.iter_mut().enumerate() {
                    *c = plain[i] ^ iv[i];
                }
                iv = block;
            }
        }
        if mem.write(out, &data) && mem.write(feedback, &iv) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `XcDESKeyParity(key, length)`.
    pub(crate) fn xc_des_key_parity(&mut self, mem: &mut dyn GuestMemory, key: u32, len: u32) -> Outcome {
        let mut k = vec![0u8; len as usize];
        if !mem.read(key, &mut k) {
            return Outcome::BadAddress;
        }
        crypto::des_key_parity(&mut k);
        if mem.write(key, &k) { Outcome::Return(0) } else { Outcome::BadAddress }
    }

    /// `XcModExp(A, B, C, D, words)`: A = B^C mod D.
    pub(crate) fn xc_mod_exp(&mut self, mem: &mut dyn GuestMemory, a: &dyn Fn(usize) -> u32) -> Outcome {
        let n = a(4) as usize;
        let read = |mem: &dyn GuestMemory, p: u32| -> Option<Vec<u32>> { (0..n).map(|i| mem.read_u32(p + 4 * i as u32)).collect() };
        let (Some(b), Some(c), Some(d)) = (read(mem, a(1)), read(mem, a(2)), read(mem, a(3))) else { return Outcome::BadAddress };
        let mut result = crypto::mod_exp(&b, &c, &d);
        result.resize(n, 0);
        for (i, w) in result.iter().take(n).enumerate() {
            if !mem.write_u32(a(0) + 4 * i as u32, *w) {
                return Outcome::BadAddress;
            }
        }
        Outcome::Return(1)
    }

    /// `HalReadSMBusValue(address, command, write_word, &value)`: the bus the system microcontroller,
    /// the EEPROM and the video encoder sit on. Assumed answers: the SMC (address 0x20) reports the
    /// version string "P01" at commands 1-3 and a standard composite AV pack (6) at command 4;
    /// everything else reads 0.
    pub(crate) fn hal_read_smbus_value(&mut self, mem: &mut dyn GuestMemory, address: u32, command: u32, value_out: u32) -> Outcome {
        let value = match (address >> 1 & 0x7F, command) {
            (0x10, 1) => u32::from(b'P'),
            (0x10, 2) => u32::from(b'0'),
            (0x10, 3) => u32::from(b'1'),
            (0x10, 4) => 6,
            _ => 0,
        };
        if value_out != 0 && !mem.write_u32(value_out, value) {
            return Outcome::BadAddress;
        }
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `HalReadSMCTrayState(&state, &count)`: the disc tray. Assumed: closed, no disc (0x40).
    pub(crate) fn hal_read_smc_tray_state(&mut self, mem: &mut dyn GuestMemory, state: u32, count: u32) -> Outcome {
        if (state != 0 && !mem.write_u32(state, 0x40)) || (count != 0 && !mem.write_u32(count, 0)) {
            return Outcome::BadAddress;
        }
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `ExReadWriteRefurbInfo(&info, size, read)`: a reading yields an all-zero record, meaning
    /// "never refurbished".
    pub(crate) fn ex_refurb_info(&mut self, mem: &mut dyn GuestMemory, info: u32, size: u32, read: u32) -> Outcome {
        if read & 0xFF != 0 && size <= 64 && !mem.write(info, &vec![0u8; size as usize]) {
            return Outcome::BadAddress;
        }
        Outcome::Return(STATUS_SUCCESS)
    }

    /// `MmAllocateSystemMemory(size, protect)`: page-aligned pool memory.
    pub(crate) fn mm_allocate_system_memory(&mut self, size: u32) -> Outcome {
        Outcome::Return(self.pool.alloc(size, 4096).unwrap_or(0))
    }

    pub(crate) fn mm_create_kernel_stack(&mut self, size: u32) -> Outcome {
        // The address returned is the *top* of the stack, which grows down.
        Outcome::Return(self.pool.alloc(size, 4096).map_or(0, |base| base + size))
    }

    /// `IoDeleteSymbolicLink(name)`.
    /// `MmQueryStatistics(&stats)`: a console with 64 MB of RAM (16384 pages) and plenty free.
    pub(crate) fn mm_query_statistics(&mut self, mem: &mut dyn GuestMemory, stats: u32) -> Outcome {
        let Some(length) = mem.read_u32(stats) else { return Outcome::BadAddress };
        let values = [length, 16384, 8192, 8 << 20, 16 << 20, 256, 512, 64, 1024];
        for (i, v) in values.iter().enumerate() {
            if (i as u32) * 4 < length.max(4) && !mem.write_u32(stats + 4 * i as u32, *v) {
                return Outcome::BadAddress;
            }
        }
        Outcome::Return(STATUS_SUCCESS)
    }

    pub(crate) fn io_delete_symbolic_link(&mut self, mem: &mut dyn GuestMemory, name_ptr: u32) -> Outcome {
        let Some(name) = crate::files::read_ansi_string_pub(mem, name_ptr) else { return Outcome::Return(STATUS_INVALID_PARAMETER) };
        Outcome::Return(if self.namespace.remove_link(&name) { STATUS_SUCCESS } else { crate::kernel::STATUS_OBJECT_NAME_NOT_FOUND })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_round_trip_and_know_the_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(days_from_civil(2001, 11, 15)), (2001, 11, 15));
        assert_eq!(civil_from_days(days_from_civil(2000, 2, 29)), (2000, 2, 29));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }
}
