//! SHA-512-crypt (`$6$...`) password hashing, as used by shadow files.
//!
//! This is an original `no_std` implementation of the published algorithm
//! from Ulrich Drepper's "Unix crypt using SHA-256 and SHA-512" (version
//! 0.6).  It follows that specification step by step: digests A and B, the
//! P and S byte sequences, digests DP and DS, the `rounds` loop, and the
//! final byte permutation.  No libc `crypt(3)` is involved.
//!
//! The host harness `tests/sha512crypt.rs` cross-checks the output against
//! `openssl passwd -6` vectors, including empty and long passwords.

// SHA-512 round constants: first 64 fractional bits of the cube roots of the
// first 64 primes.  H0 are the fractional bits of the square roots of the
// first eight primes (the standard initial state).
pub const K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

pub const H0: [u64; 8] = [
    0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
    0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
];

/// Incremental SHA-512: streaming API with 128-byte block buffering so the
/// crypt rounds can be computed without a giant allocation.
pub struct Sha512 {
    state: [u64; 8],
    block: [u8; 128],
    used: usize,
    length: u128,
}

impl Sha512 {
    pub fn new() -> Self {
        Self {
            state: H0,
            block: [0; 128],
            used: 0,
            length: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 128]) {
        let mut w = [0u64; 80];
        for index in 0..16 {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&block[index * 8..index * 8 + 8]);
            w[index] = u64::from_be_bytes(bytes);
        }
        for index in 16..80 {
            let s0 = w[index - 15].rotate_right(1)
                ^ w[index - 15].rotate_right(8)
                ^ (w[index - 15] >> 7);
            let s1 = w[index - 2].rotate_right(19)
                ^ w[index - 2].rotate_right(61)
                ^ (w[index - 2] >> 6);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = self.state;
        for (index, &word) in w.iter().enumerate() {
            let s1 = a[4].rotate_right(14) ^ a[4].rotate_right(18) ^ a[4].rotate_right(41);
            let choose = (a[4] & a[5]) ^ (!a[4] & a[6]);
            let t1 = a[7]
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(K[index])
                .wrapping_add(word);
            let s0 = a[0].rotate_right(28) ^ a[0].rotate_right(34) ^ a[0].rotate_right(39);
            let majority = (a[0] & a[1]) ^ (a[0] & a[2]) ^ (a[1] & a[2]);
            let t2 = s0.wrapping_add(majority);
            a[7] = a[6];
            a[6] = a[5];
            a[5] = a[4];
            a[4] = a[3].wrapping_add(t1);
            a[3] = a[2];
            a[2] = a[1];
            a[1] = a[0];
            a[0] = t1.wrapping_add(t2);
        }
        for (slot, &value) in self.state.iter_mut().zip(a.iter()) {
            *slot = slot.wrapping_add(value);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u128);
        if self.used != 0 {
            let amount = data.len().min(128 - self.used);
            self.block[self.used..self.used + amount].copy_from_slice(&data[..amount]);
            self.used += amount;
            data = &data[amount..];
            if self.used == 128 {
                let block = self.block;
                self.compress(&block);
                self.used = 0;
            }
        }
        while data.len() >= 128 {
            let mut block = [0u8; 128];
            block.copy_from_slice(&data[..128]);
            self.compress(&block);
            data = &data[128..];
        }
        // Only the tail of an already-flushed buffer belongs in `block`.
        // If the initial fill consumed all input without reaching a full
        // block, the bytes must stay buffered (touching `used` here used to
        // silently drop them, which broke multi-part hashing and made
        // `finalize`'s padding loop spin forever).
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.used = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 64] {
        let bits = self.length.wrapping_mul(8);
        self.update(&[0x80]);
        while self.used != 112 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut digest = [0u8; 64];
        for (index, &value) in self.state.iter().enumerate() {
            digest[index * 8..index * 8 + 8].copy_from_slice(&value.to_be_bytes());
        }
        digest
    }
}

pub fn hash(data: &[u8]) -> [u8; 64] {
    let mut sha = Sha512::new();
    sha.update(data);
    sha.finalize()
}

/// Upper bound for a `$6$` string: `$6$` + `rounds=999999999$` + 16-byte
/// salt + `$` + 86 base64 characters = 123 bytes.
pub const CRYPT_MAX: usize = 128;

/// Feed `digest` repeated to exactly `length` bytes, without allocating the
/// intermediate P/S sequence (spec steps 16 and 20).
fn update_repeated(sha: &mut Sha512, digest: &[u8; 64], mut length: usize) {
    while length >= 64 {
        sha.update(digest);
        length -= 64;
    }
    if length != 0 {
        sha.update(&digest[..length]);
    }
}

/// Append a decimal `u32` to `out`, returning the new write position.
fn write_u32(out: &mut [u8; CRYPT_MAX], mut pos: usize, mut value: u32) -> usize {
    let mut digits = [0u8; 10];
    let mut count = 0usize;
    if value == 0 {
        out[pos] = b'0';
        return pos + 1;
    }
    while value != 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    for index in (0..count).rev() {
        out[pos] = digits[index];
        pos += 1;
    }
    pos
}

/// The magic byte-to-base64 alphabet used by SHA-crypt (not standard base64).
const B64: &[u8; 64] =
    b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn b64_from_24bit(
    b2: u8,
    b1: u8,
    b0: u8,
    count: usize,
    out: &mut [u8; CRYPT_MAX],
    pos: &mut usize,
) {
    let mut value = ((b2 as u32) << 16) | ((b1 as u32) << 8) | b0 as u32;
    for _ in 0..count {
        out[*pos] = B64[(value & 0x3f) as usize];
        *pos += 1;
        value >>= 6;
    }
}

/// Byte index triples for the SHA-512 base64 permutation (spec step 22e).
/// The columns are Drepper's #3, #2, #1, i.e. the most significant byte
/// first, matching `b64_from_24bit(b2, b1, b0)`.
const B64_GROUPS: [[usize; 3]; 21] = [
    [0, 21, 42],
    [22, 43, 1],
    [44, 2, 23],
    [3, 24, 45],
    [25, 46, 4],
    [47, 5, 26],
    [6, 27, 48],
    [28, 49, 7],
    [50, 8, 29],
    [9, 30, 51],
    [31, 52, 10],
    [53, 11, 32],
    [12, 33, 54],
    [34, 55, 13],
    [56, 14, 35],
    [15, 36, 57],
    [37, 58, 16],
    [59, 17, 38],
    [18, 39, 60],
    [40, 61, 19],
    [62, 20, 41],
];

/// Compute a `$6$` SHA-512-crypt hash for `password` and `salt`.
///
/// `salt` is the bare salt string (without the `$6$` prefix); it is cut at
/// the first `$` and truncated to 16 bytes, as the specification requires.
/// `rounds` is clamped to the spec's range and only written into the output
/// when it differs from the default 5000.  The NUL-free result is written to
/// `out` and its length is returned.  This is allocation-free so it also
/// works in the freestanding `no_std` userland.
pub fn crypt(password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8; CRYPT_MAX]) -> usize {
    let salt_end = salt.iter().position(|&byte| byte == b'$').unwrap_or(salt.len());
    let salt = &salt[..salt_end.min(16)];
    let rounds = rounds.clamp(1000, 999_999_999);
    let key_len = password.len();
    let salt_len = salt.len();

    // Steps 4-8: digest B = SHA512(password || salt || password).
    let mut b_ctx = Sha512::new();
    b_ctx.update(password);
    b_ctx.update(salt);
    b_ctx.update(password);
    let b = b_ctx.finalize();

    // Steps 1-3 and 9-12: digest A.
    let mut a = Sha512::new();
    a.update(password);
    a.update(salt);

    // Steps 9-10: one whole B per full 64-byte block of the password, then
    // the first `remaining` bytes of B.
    let mut remaining = key_len;
    while remaining > 64 {
        a.update(&b);
        remaining -= 64;
    }
    a.update(&b[..remaining]);

    // Step 11: for each bit of the password length, lowest bit first, add B
    // for a set bit and the password for a clear bit.
    let mut bits = key_len;
    while bits > 0 {
        if bits & 1 != 0 {
            a.update(&b);
        } else {
            a.update(password);
        }
        bits >>= 1;
    }
    let mut alt = a.finalize();

    // Steps 13-15: digest DP = SHA512(password repeated key_len times).
    // Step 16 turns it into the P sequence, which `update_repeated` streams.
    let mut dp_ctx = Sha512::new();
    for _ in 0..key_len {
        dp_ctx.update(password);
    }
    let dp = dp_ctx.finalize();

    // Steps 17-19: digest DS = SHA512(salt repeated 16 + A[0] times).
    // Step 20 turns it into the S sequence, streamed the same way.
    let mut ds_ctx = Sha512::new();
    for _ in 0..(16 + alt[0] as usize) {
        ds_ctx.update(salt);
    }
    let ds = ds_ctx.finalize();

    // Step 21: the CPU-burning rounds.  `alt` carries digest A/C between
    // iterations (A produced by step 12, then C from each round).
    for round in 0..rounds as usize {
        let mut c = Sha512::new();
        if round & 1 != 0 {
            update_repeated(&mut c, &dp, key_len);
        } else {
            c.update(&alt);
        }
        if round % 3 != 0 {
            update_repeated(&mut c, &ds, salt_len);
        }
        if round % 7 != 0 {
            update_repeated(&mut c, &dp, key_len);
        }
        if round & 1 != 0 {
            c.update(&alt);
        } else {
            update_repeated(&mut c, &dp, key_len);
        }
        alt = c.finalize();
    }

    // Step 22: assemble `$6$[rounds=N$]salt$base64(digest)`.
    let mut pos = 0usize;
    out[..3].copy_from_slice(b"$6$");
    pos += 3;
    if rounds != 5000 {
        out[pos..pos + 7].copy_from_slice(b"rounds=");
        pos += 7;
        pos = write_u32(out, pos, rounds);
        out[pos] = b'$';
        pos += 1;
    }
    out[pos..pos + salt_len].copy_from_slice(salt);
    pos += salt_len;
    out[pos] = b'$';
    pos += 1;
    for group in B64_GROUPS {
        b64_from_24bit(alt[group[0]], alt[group[1]], alt[group[2]], 4, out, &mut pos);
    }
    b64_from_24bit(0, 0, alt[63], 2, out, &mut pos);
    pos
}

/// Compare two byte slices without an early exit, so the time taken does not
/// reveal how many leading characters matched.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut difference = 0u8;
    for (&left, &right) in a.iter().zip(b.iter()) {
        difference |= left ^ right;
    }
    difference == 0
}

/// Check `password` against a stored `$6$[rounds=N$]salt$digest` shadow hash.
///
/// Returns `false` for locked (`!`/`*`) entries and malformed strings, and
/// compares the recomputed digest in constant time.
pub fn verify(password: &[u8], stored: &[u8]) -> bool {
    let Some(rest) = stored.strip_prefix(b"$6$") else {
        return false;
    };
    let mut rest = rest;
    let mut rounds = 5000u32;
    if let Some(after) = rest.strip_prefix(b"rounds=") {
        let Some(dollar) = after.iter().position(|&byte| byte == b'$') else {
            return false;
        };
        let digits = &after[..dollar];
        if digits.is_empty() {
            return false;
        }
        let mut value = 0u32;
        for &byte in digits {
            if !byte.is_ascii_digit() {
                return false;
            }
            value = match value
                .checked_mul(10)
                .and_then(|value| value.checked_add((byte - b'0') as u32))
            {
                Some(value) => value,
                None => return false,
            };
        }
        rounds = value.clamp(1000, 999_999_999);
        rest = &after[dollar + 1..];
    }
    let Some(dollar) = rest.iter().position(|&byte| byte == b'$') else {
        return false;
    };
    let salt = &rest[..dollar];
    let expected = &rest[dollar + 1..];
    if expected.len() != 86 {
        return false;
    }
    let mut out = [0u8; CRYPT_MAX];
    let len = crypt(password, salt, rounds, &mut out);
    let Some(last) = out[..len].iter().rposition(|&byte| byte == b'$') else {
        return false;
    };
    constant_time_eq(&out[last + 1..len], expected)
}
