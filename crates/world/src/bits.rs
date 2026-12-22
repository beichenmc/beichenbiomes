//! Fixed-size bit-packed storage.
//!
//! Port of `SimpleBitStorage` + `ZeroBitStorage`
//! (26.1.2). Vanilla avoids the integer divide in `cellIndex` with a per-width magic
//! multiply (`divideMul`/`divideShift`, SimpleBitStorage); the port uses one
//! reciprocal per storage (`cell_of`). Values never span longs: the cell index is
//! `index / (64 / bits)` and the bit offset is `(index - cell * (64 / bits)) * bits`.

const CELL_MUL_MAX_SIZE: usize = 1 << 26;

/// Packed `u64` storage for `size` values of `bits` bits each.
/// `bits == 0` models `ZeroBitStorage` (all reads are 0, writes are no-ops,
/// `raw()` is empty).
#[derive(Clone, Debug)]
pub struct BitStorage {
    data: Box<[u64]>,
    /// `ceil(2^32 / values_per_long)` for `cell_and_bit`; 0 for zero-bit storage.
    /// Since `bits >= 1` implies `values_per_long >= 2`, `cell_mul <= 2^31`.
    cell_mul: u32,
    mask: u32,
    size: u32,
    bits: u8,
    values_per_long: u8,
    /// `values_per_long * bits` (`<= 64`). Computes `(index % vpl) * bits` from
    /// the fractional low 32 bits of `index * cell_mul` in parallel with `data[cell]`.
    used_bits_per_long: u8,
}

impl BitStorage {
    /// New zero-initialized storage. `bits` in `0..=32` (a `u64` would hold at
    /// most one 33-bit value; vanilla clamps at 32 via `Validate`).
    pub fn new(bits: u8, size: usize) -> Self {
        assert!(bits <= 32, "bit width {bits} out of range");
        assert!(size <= CELL_MUL_MAX_SIZE, "storage size {size} exceeds the exact cell range");
        if bits == 0 {
            return Self {
                data: Box::new([]),
                cell_mul: 0,
                mask: 0,
                size: size as u32,
                bits: 0,
                values_per_long: 0,
                used_bits_per_long: 0,
            };
        }
        let values_per_long = 64 / bits as usize;
        let len = size.div_ceil(values_per_long);
        let cell_mul = (((1u64 << 32) + values_per_long as u64 - 1) / values_per_long as u64) as u32;
        Self {
            data: vec![0; len].into_boxed_slice(),
            cell_mul,
            mask: u32::MAX >> (32 - bits),
            size: size as u32,
            bits,
            values_per_long: values_per_long as u8,
            used_bits_per_long: (values_per_long * bits as usize) as u8,
        }
    }

    /// Compute `(cell, bit_offset)` without a hardware divide and with two
    /// multiplies: `cell = floor(index / d)` from the upper 32 bits of
    /// `index * cell_mul`, and `bit_offset = (index % d) * bits` from the low
    /// 32 fractional bits multiplied by `d * bits`. Exact for all `bits in 1..=32`
    /// and `index < CELL_MUL_MAX_SIZE`: writing `cell_mul * d = 2^32 + k` with
    /// `0 <= k < d`, `k * bits <= (d - 1) * bits < 64`, so `index * k * bits < 2^32`.
    #[inline(always)]
    fn cell_and_bit(&self, index: usize) -> (usize, u32) {
        let prod = (index as u64).wrapping_mul(self.cell_mul as u64);
        let cell = (prod >> 32) as usize;
        let bit = (((prod as u32 as u64).wrapping_mul(self.used_bits_per_long as u64)) >> 32) as u32;
        (cell, bit)
    }

    /// Adopt a pre-packed long array. Errors if the length doesn't match
    /// `ceil(size / values_per_long)` (mirrors
    /// `SimpleBitStorage.InitializationException`).
    pub fn with_data(bits: u8, size: usize, data: Vec<u64>) -> Result<Self, StorageError> {
        assert!(bits <= 32, "bit width {bits} out of range");
        let mut s = Self::new(bits, size);
        if data.len() != s.data.len() {
            return Err(StorageError::BadLength {
                got: data.len(),
                expected: s.data.len(),
            });
        }
        s.data = data.into_boxed_slice();
        Ok(s)
    }

    /// Pack `values` into a reusable `Vec<u64>` buffer (`out` is cleared first).
    /// Produces the exact same packed longs as [`Self::from_values`].
    pub fn pack_values_into(bits: u8, values: &[u32], out: &mut Vec<u64>) {
        out.clear();
        if bits == 0 || values.is_empty() {
            return;
        }
        assert!(bits <= 32, "bit width {bits} out of range");
        let len = Self::raw_len(bits, values.len());
        out.resize(len, 0);
        pack_u32_into_slice(bits, values, out);
    }

    /// Pack `u8` values (`bits in 0..=8`) into a reusable `Vec<u64>` buffer (`out` is cleared first).
    /// Uses specialized const-shift tree packers and AVX2 4-bit packing on x86_64.
    pub fn pack_u8_into(bits: u8, values: &[u8], out: &mut Vec<u64>) {
        out.clear();
        if bits == 0 || values.is_empty() {
            return;
        }
        assert!(bits <= 8, "u8 bit width {bits} out of range");
        let len = Self::raw_len(bits, values.len());
        out.resize(len, 0);
        pack_u8_into_slice(bits, values, out);
    }

    /// Pack `size` raw `u8` values (`bits in 0..=8`) directly into a `BitStorage`.
    pub fn from_u8_values(bits: u8, values: &[u8]) -> Self {
        assert!(bits <= 8, "u8 bit width {bits} out of range");
        let mut s = Self::new(bits, values.len());
        if bits == 0 || values.is_empty() {
            return s;
        }
        pack_u8_into_slice(bits, values, &mut s.data);
        s
    }

    /// Remap 4-bit nibbles in `raw` through `lut` (`lut[i] <= 15`) directly into `out`.
    pub fn remap_4bit_raw_into(raw: &[u64], lut: &[u8; 16], out: &mut Vec<u64>) {
        out.clear();
        if raw.is_empty() {
            return;
        }
        out.resize(raw.len(), 0);
        #[cfg(target_arch = "x86_64")]
        {
            if is_avx2_available() {
                // SAFETY: AVX2 checked above; `raw` and `out` have identical length.
                unsafe { remap_4bit_raw_avx2(raw, lut, out) };
                return;
            }
        }
        remap_4bit_raw_scalar(raw, lut, out);
    }

    /// Pack `size` raw values (vanilla `SimpleBitStorage(int bits, int size,
    /// int[] values)`): values are packed low-index-first into each long.
    pub fn from_values(bits: u8, values: &[u32]) -> Self {
        let mut s = Self::new(bits, values.len());
        if bits == 0 || values.is_empty() {
            return s;
        }
        pack_u32_into_slice(bits, values, &mut s.data);
        s
    }

    /// Number of longs the on-wire packed data occupies (`raw().len()`).
    #[inline(always)]
    pub fn raw_len(bits: u8, size: usize) -> usize {
        if bits == 0 {
            0
        } else {
            size.div_ceil(64 / bits as usize)
        }
    }

    #[inline(always)]
    pub fn bits(&self) -> u8 {
        self.bits
    }

    #[inline(always)]
    pub fn size(&self) -> usize {
        self.size as usize
    }

    #[inline(always)]
    pub fn raw(&self) -> &[u64] {
        &self.data
    }

    #[inline(always)]
    pub fn raw_mut(&mut self) -> &mut [u64] {
        &mut self.data
    }

    /// Read the stored value at `index` assuming `self.bits > 0` and
    /// `index < self.size()`.
    ///
    /// # Safety
    /// Caller must ensure `self.bits > 0` and `index < self.size()`.
    #[inline(always)]
    pub(crate) unsafe fn get_nonzero_unchecked(&self, index: usize) -> u32 {
        debug_assert!(self.bits > 0 && index < self.size as usize);
        if self.bits == 4 {
            // Fast path (~85% of block sections): 16 × 4-bit entries per u64, zero multiplies.
            let word = unsafe { *self.data.get_unchecked(index >> 4) };
            return ((word >> ((index & 15) << 2)) as u32) & 0xF;
        }
        if self.bits == 8 {
            // Fast path (dense surface sections): 8 × 8-bit entries per u64, zero multiplies.
            let word = unsafe { *self.data.get_unchecked(index >> 3) };
            return ((word >> ((index & 7) << 3)) as u32) & 0xFF;
        }
        let (cell, bit) = self.cell_and_bit(index);
        // SAFETY: `self.bits in 1..=32` and `index < self.size <= CELL_MUL_MAX_SIZE`,
        // so `cell = index / values_per_long < self.size.div_ceil(vpl) == self.data.len()`.
        let word = unsafe { *self.data.get_unchecked(cell) };
        ((word >> bit) as u32) & self.mask
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> u32 {
        if self.bits == 0 {
            debug_assert!(index < self.size as usize);
            return 0;
        }
        if index >= self.size as usize {
            index_out_of_bounds(index, self.size);
        }
        // SAFETY: `index < self.size` and `self.bits > 0` verified above.
        unsafe { self.get_nonzero_unchecked(index) }
    }

    #[inline(always)]
    pub fn set(&mut self, index: usize, value: u32) {
        if self.bits == 0 {
            debug_assert!(index < self.size as usize);
            return;
        }
        if index >= self.size as usize {
            index_out_of_bounds(index, self.size);
        }
        debug_assert!(value <= self.mask);
        let (cell, bit) = if self.bits == 4 {
            (index >> 4, ((index & 15) << 2) as u32)
        } else if self.bits == 8 {
            (index >> 3, ((index & 7) << 3) as u32)
        } else {
            self.cell_and_bit(index)
        };
        let mask = self.mask as u64;
        let v = (value as u64) & mask;
        // SAFETY: `self.bits > 0` and `index < self.size` => `cell < self.data.len()`.
        let slot = unsafe { self.data.get_unchecked_mut(cell) };
        *slot = (*slot & !(mask << bit)) | (v << bit);
    }

    /// Returns the previous value.
    #[inline(always)]
    pub fn get_and_set(&mut self, index: usize, value: u32) -> u32 {
        if self.bits == 0 {
            debug_assert!(index < self.size as usize);
            return 0;
        }
        if index >= self.size as usize {
            index_out_of_bounds(index, self.size);
        }
        let (cell, bit) = if self.bits == 4 {
            (index >> 4, ((index & 15) << 2) as u32)
        } else if self.bits == 8 {
            (index >> 3, ((index & 7) << 3) as u32)
        } else {
            self.cell_and_bit(index)
        };
        let mask = self.mask as u64;
        let v = (value as u64) & mask;
        // SAFETY: `self.bits > 0` and `index < self.size` => `cell < self.data.len()`.
        let slot = unsafe { self.data.get_unchecked_mut(cell) };
        let prev = *slot;
        *slot = (prev & !(mask << bit)) | (v << bit);
        ((prev >> bit) as u32) & self.mask
    }

    /// Emit every stored index's raw palette id in order
    /// (`BitStorage.getAll`/`unpack`).
    #[inline]
    pub fn for_each_id(&self, mut f: impl FnMut(u32)) {
        let size = self.size as usize;
        if self.bits == 0 {
            for _ in 0..size {
                f(0);
            }
            return;
        }
        let vpl = self.values_per_long as usize;
        let mask = self.mask as u64;
        let mut count = 0usize;
        for &cell in &self.data {
            let mut cv = cell;
            for _ in 0..vpl {
                f((cv & mask) as u32);
                cv >>= self.bits;
                count += 1;
                if count >= size {
                    return;
                }
            }
        }
    }

    /// Unpack into `out` (vanilla `unpack(int[])`).
    pub fn unpack(&self, out: &mut [u32]) {
        let size = self.size as usize;
        debug_assert!(out.len() >= size);
        if self.bits == 0 {
            out[..size].fill(0);
            return;
        }
        let vpl = self.values_per_long as usize;
        let mask = self.mask as u64;
        let mut off = 0usize;
        let last = self.data.len().saturating_sub(1);
        for (i, &cell) in self.data.iter().enumerate() {
            let mut cv = cell;
            let n = if i == last { size - off } else { vpl };
            for j in 0..n {
                out[off + j] = (cv & mask) as u32;
                cv >>= self.bits;
            }
            off += n;
            if off >= size {
                break;
            }
        }
    }
}

#[cold]
#[inline(never)]
fn index_out_of_bounds(index: usize, size: u32) -> ! {
    panic!("bit-storage index {index} out of bounds (size {size})")
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn is_avx2_available() -> bool {
    #[cfg(target_feature = "avx2")]
    {
        true
    }
    #[cfg(not(target_feature = "avx2"))]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
}

#[inline(always)]
fn pack_u8_4bit_word(v: &[u8]) -> u64 {
    let b0 = ((v[0] & 0xF) | ((v[1] & 0xF) << 4)) as u64;
    let b1 = ((v[2] & 0xF) | ((v[3] & 0xF) << 4)) as u64;
    let b2 = ((v[4] & 0xF) | ((v[5] & 0xF) << 4)) as u64;
    let b3 = ((v[6] & 0xF) | ((v[7] & 0xF) << 4)) as u64;
    let b4 = ((v[8] & 0xF) | ((v[9] & 0xF) << 4)) as u64;
    let b5 = ((v[10] & 0xF) | ((v[11] & 0xF) << 4)) as u64;
    let b6 = ((v[12] & 0xF) | ((v[13] & 0xF) << 4)) as u64;
    let b7 = ((v[14] & 0xF) | ((v[15] & 0xF) << 4)) as u64;
    (b0 | (b1 << 8) | (b2 << 16) | (b3 << 24))
        | ((b4 | (b5 << 8) | (b6 << 16) | (b7 << 24)) << 32)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_u8_4bit_avx2(values: &[u8], out: &mut [u64]) {
    use std::arch::x86_64::*;
    let mask_lo = _mm256_set1_epi8(0x0F);
    let mul_nib = _mm256_set1_epi16(0x1001);
    let mut i = 0usize;
    let mut o = 0usize;
    while i + 64 <= values.len() {
        // SAFETY: `i + 64 <= values.len()` and `o + 4 <= out.len()` guaranteed by `raw_len(4, len)`.
        let v0 = unsafe { _mm256_loadu_si256(values.as_ptr().add(i) as *const __m256i) };
        let v1 = unsafe { _mm256_loadu_si256(values.as_ptr().add(i + 32) as *const __m256i) };
        let m0 = _mm256_and_si256(v0, mask_lo);
        let m1 = _mm256_and_si256(v1, mask_lo);
        let p0 = _mm256_maddubs_epi16(m0, mul_nib);
        let p1 = _mm256_maddubs_epi16(m1, mul_nib);
        let packed = _mm256_packus_epi16(p0, p1);
        let ordered = _mm256_permute4x64_epi64(packed, 0xD8);
        unsafe { _mm256_storeu_si256(out.as_mut_ptr().add(o) as *mut __m256i, ordered) };
        i += 64;
        o += 4;
    }
    while i + 16 <= values.len() {
        out[o] = pack_u8_4bit_word(&values[i..i + 16]);
        i += 16;
        o += 1;
    }
    if i < values.len() {
        let mut packed = 0u64;
        for j in (0..(values.len() - i)).rev() {
            packed = (packed << 4) | ((values[i + j] & 0xF) as u64);
        }
        out[o] = packed;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn remap_4bit_raw_avx2(raw: &[u64], lut: &[u8; 16], out: &mut [u64]) {
    use std::arch::x86_64::*;
    let lut128 = unsafe { _mm_loadu_si128(lut.as_ptr() as *const __m128i) };
    let lut256 = _mm256_broadcastsi128_si256(lut128);
    let mask_lo = _mm256_set1_epi8(0x0F);
    let mut i = 0usize;
    while i + 4 <= raw.len() {
        let v = unsafe { _mm256_loadu_si256(raw.as_ptr().add(i) as *const __m256i) };
        let lo = _mm256_and_si256(v, mask_lo);
        let hi = _mm256_and_si256(_mm256_srli_epi16(v, 4), mask_lo);
        let mlo = _mm256_shuffle_epi8(lut256, lo);
        let mhi = _mm256_shuffle_epi8(lut256, hi);
        let res = _mm256_or_si256(mlo, _mm256_slli_epi16(mhi, 4));
        unsafe { _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, res) };
        i += 4;
    }
    if i < raw.len() {
        remap_4bit_raw_scalar(&raw[i..], lut, &mut out[i..]);
    }
}

fn remap_4bit_raw_scalar(raw: &[u64], lut: &[u8; 16], out: &mut [u64]) {
    for (&word, dst) in raw.iter().zip(out.iter_mut()) {
        let mut res = 0u64;
        for shift in (0..64).step_by(4) {
            let mapped = lut[((word >> shift) & 0xF) as usize] as u64;
            res |= mapped << shift;
        }
        *dst = res;
    }
}

fn pack_u8_into_slice(bits: u8, values: &[u8], out: &mut [u64]) {
    match bits {
        4 => {
            #[cfg(target_arch = "x86_64")]
            if is_avx2_available() {
                // SAFETY: AVX2 checked above; `out.len() == raw_len(4, values.len())`.
                unsafe { pack_u8_4bit_avx2(values, out) };
                return;
            }
            let mut i = 0usize;
            let mut o = 0usize;
            while i + 16 <= values.len() {
                out[o] = pack_u8_4bit_word(&values[i..i + 16]);
                i += 16;
                o += 1;
            }
            if i < values.len() {
                let mut packed = 0u64;
                for j in (0..(values.len() - i)).rev() {
                    packed = (packed << 4) | ((values[i + j] & 0xF) as u64);
                }
                out[o] = packed;
            }
        }
        8 => {
            let mut i = 0usize;
            let mut o = 0usize;
            while i + 8 <= values.len() {
                out[o] = u64::from_le_bytes(values[i..i + 8].try_into().unwrap());
                i += 8;
                o += 1;
            }
            if i < values.len() {
                let mut tail = [0u8; 8];
                tail[..values.len() - i].copy_from_slice(&values[i..]);
                out[o] = u64::from_le_bytes(tail);
            }
        }
        5 => {
            let mut i = 0usize;
            let mut o = 0usize;
            while i + 12 <= values.len() {
                let v = &values[i..i + 12];
                let a = ((v[0] & 0x1F) as u64)
                    | (((v[1] & 0x1F) as u64) << 5)
                    | (((v[2] & 0x1F) as u64) << 10)
                    | (((v[3] & 0x1F) as u64) << 15);
                let b = ((v[4] & 0x1F) as u64)
                    | (((v[5] & 0x1F) as u64) << 5)
                    | (((v[6] & 0x1F) as u64) << 10)
                    | (((v[7] & 0x1F) as u64) << 15);
                let c = ((v[8] & 0x1F) as u64)
                    | (((v[9] & 0x1F) as u64) << 5)
                    | (((v[10] & 0x1F) as u64) << 10)
                    | (((v[11] & 0x1F) as u64) << 15);
                out[o] = a | (b << 20) | (c << 40);
                i += 12;
                o += 1;
            }
            if i < values.len() {
                let mut packed = 0u64;
                for j in (0..(values.len() - i)).rev() {
                    packed = (packed << 5) | ((values[i + j] & 0x1F) as u64);
                }
                out[o] = packed;
            }
        }
        6 => {
            let mut i = 0usize;
            let mut o = 0usize;
            while i + 10 <= values.len() {
                let v = &values[i..i + 10];
                let a = ((v[0] & 0x3F) as u64)
                    | (((v[1] & 0x3F) as u64) << 6)
                    | (((v[2] & 0x3F) as u64) << 12)
                    | (((v[3] & 0x3F) as u64) << 18)
                    | (((v[4] & 0x3F) as u64) << 24);
                let b = ((v[5] & 0x3F) as u64)
                    | (((v[6] & 0x3F) as u64) << 6)
                    | (((v[7] & 0x3F) as u64) << 12)
                    | (((v[8] & 0x3F) as u64) << 18)
                    | (((v[9] & 0x3F) as u64) << 24);
                out[o] = a | (b << 30);
                i += 10;
                o += 1;
            }
            if i < values.len() {
                let mut packed = 0u64;
                for j in (0..(values.len() - i)).rev() {
                    packed = (packed << 6) | ((values[i + j] & 0x3F) as u64);
                }
                out[o] = packed;
            }
        }
        7 => {
            let mut i = 0usize;
            let mut o = 0usize;
            while i + 9 <= values.len() {
                let v = &values[i..i + 9];
                let a = ((v[0] & 0x7F) as u64)
                    | (((v[1] & 0x7F) as u64) << 7)
                    | (((v[2] & 0x7F) as u64) << 14)
                    | (((v[3] & 0x7F) as u64) << 21);
                let b = ((v[4] & 0x7F) as u64)
                    | (((v[5] & 0x7F) as u64) << 7)
                    | (((v[6] & 0x7F) as u64) << 14)
                    | (((v[7] & 0x7F) as u64) << 21)
                    | (((v[8] & 0x7F) as u64) << 28);
                out[o] = a | (b << 28);
                i += 9;
                o += 1;
            }
            if i < values.len() {
                let mut packed = 0u64;
                for j in (0..(values.len() - i)).rev() {
                    packed = (packed << 7) | ((values[i + j] & 0x7F) as u64);
                }
                out[o] = packed;
            }
        }
        _ => {
            let vpl = 64 / bits as usize;
            let mask = (1u64 << bits) - 1;
            let mut i = 0usize;
            let mut o = 0usize;
            while i + vpl <= values.len() {
                let mut packed = 0u64;
                for j in (0..vpl).rev() {
                    packed = (packed << bits) | ((values[i + j] as u64) & mask);
                }
                out[o] = packed;
                i += vpl;
                o += 1;
            }
            let rem = values.len() - i;
            if rem > 0 {
                let mut packed = 0u64;
                for j in (0..rem).rev() {
                    packed = (packed << bits) | ((values[i + j] as u64) & mask);
                }
                out[o] = packed;
            }
        }
    }
}

fn pack_u32_const<const BITS: u8>(values: &[u32], out: &mut [u64]) {
    let vpl = 64 / BITS as usize;
    let mask = (u32::MAX >> (32 - BITS)) as u64;
    let mut i = 0usize;
    let mut o = 0usize;
    while i + vpl <= values.len() {
        let mut packed = 0u64;
        for j in (0..vpl).rev() {
            packed = (packed << BITS) | ((values[i + j] as u64) & mask);
        }
        out[o] = packed;
        i += vpl;
        o += 1;
    }
    let rem = values.len() - i;
    if rem > 0 {
        let mut packed = 0u64;
        for j in (0..rem).rev() {
            packed = (packed << BITS) | ((values[i + j] as u64) & mask);
        }
        out[o] = packed;
    }
}

fn pack_u32_into_slice(bits: u8, values: &[u32], out: &mut [u64]) {
    match bits {
        1 => pack_u32_const::<1>(values, out),
        2 => pack_u32_const::<2>(values, out),
        3 => pack_u32_const::<3>(values, out),
        4 => {
            let mut i = 0usize;
            let mut o = 0usize;
            while i + 16 <= values.len() {
                let v = &values[i..i + 16];
                let lo = ((v[0] & 0xF) as u64)
                    | (((v[1] & 0xF) as u64) << 4)
                    | (((v[2] & 0xF) as u64) << 8)
                    | (((v[3] & 0xF) as u64) << 12)
                    | (((v[4] & 0xF) as u64) << 16)
                    | (((v[5] & 0xF) as u64) << 20)
                    | (((v[6] & 0xF) as u64) << 24)
                    | (((v[7] & 0xF) as u64) << 28);
                let hi = ((v[8] & 0xF) as u64)
                    | (((v[9] & 0xF) as u64) << 4)
                    | (((v[10] & 0xF) as u64) << 8)
                    | (((v[11] & 0xF) as u64) << 12)
                    | (((v[12] & 0xF) as u64) << 16)
                    | (((v[13] & 0xF) as u64) << 20)
                    | (((v[14] & 0xF) as u64) << 24)
                    | (((v[15] & 0xF) as u64) << 28);
                out[o] = lo | (hi << 32);
                i += 16;
                o += 1;
            }
            if i < values.len() {
                let mut packed = 0u64;
                for j in (0..(values.len() - i)).rev() {
                    packed = (packed << 4) | ((values[i + j] & 0xF) as u64);
                }
                out[o] = packed;
            }
        }
        5 => pack_u32_const::<5>(values, out),
        6 => pack_u32_const::<6>(values, out),
        7 => pack_u32_const::<7>(values, out),
        8 => pack_u32_const::<8>(values, out),
        9 => pack_u32_const::<9>(values, out),
        15 => pack_u32_const::<15>(values, out),
        _ => {
            let vpl = 64 / bits as usize;
            let mask = (u32::MAX >> (32 - bits)) as u64;
            let mut i = 0usize;
            let mut o = 0usize;
            while i + vpl <= values.len() {
                let mut packed = 0u64;
                for j in (0..vpl).rev() {
                    packed = (packed << bits) | ((values[i + j] as u64) & mask);
                }
                out[o] = packed;
                i += vpl;
                o += 1;
            }
            let rem = values.len() - i;
            if rem > 0 {
                let mut packed = 0u64;
                for j in (0..rem).rev() {
                    packed = (packed << bits) | ((values[i + j] as u64) & mask);
                }
                out[o] = packed;
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("invalid bit-storage length: got {got} longs, expected {expected}")]
    BadLength { got: usize, expected: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bits: u8, size: usize) {
        let mut st = BitStorage::new(bits, size);
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let max = if bits == 64 { u32::MAX } else { ((1u64 << bits) - 1) as u32 };
        let vals: Vec<u32> = (0..size).map(|_| (next() as u64 & max as u64) as u32).collect();
        for (i, &v) in vals.iter().enumerate() {
            st.set(i, v);
        }
        for (i, &v) in vals.iter().enumerate() {
            assert_eq!(st.get(i), v & max, "bits={bits} index={i}");
        }
        // get_and_set returns old.
        let old = st.get(0);
        assert_eq!(st.get_and_set(0, 1 & max), old);
        assert_eq!(st.get(0), 1 & max);
        // raw -> with_data -> unpack round-trips.
        let st2 = BitStorage::with_data(bits, size, st.raw().to_vec()).unwrap();
        let mut unpacked = vec![0u32; size];
        st2.unpack(&mut unpacked);
        for (i, &v) in vals.iter().enumerate() {
            let exp = if i == 0 { 1 & max } else { v & max };
            assert_eq!(unpacked[i], exp, "unpack bits={bits} index={i}");
        }
        // from_values equivalence.
        if bits > 0 {
            let st3 = BitStorage::from_values(bits, &unpacked);
            assert_eq!(st3.raw(), st2.raw(), "from_values bits={bits}");
        }
    }

    #[test]
    fn packing_roundtrip_all_widths() {
        for bits in [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16] {
            roundtrip(bits, 4096);
            roundtrip(bits, 64);
            roundtrip(bits, 256);
        }
    }

    #[test]
    fn entries_never_span_longs() {
        // 15 bits: 4 values per long, 4096 entries -> 1024 longs.
        let st = BitStorage::new(15, 4096);
        assert_eq!(st.raw().len(), 1024);
        // 9-bit heightmap storage: 256 entries -> 37 longs (ceil(2304/64)).
        let st = BitStorage::new(9, 256);
        assert_eq!(st.raw().len(), 37);
        assert_eq!(BitStorage::raw_len(0, 4096), 0);
    }

    /// Oracle: the pre-reciprocal read (`index / values_per_long`, plain divide).
    fn division_get(data: &[u64], bits: u8, index: usize) -> u32 {
        let vpl = 64 / bits as usize;
        let cell = index / vpl;
        let shift = (index - cell * vpl) * bits as usize;
        ((data[cell] >> shift) & ((1u64 << bits) - 1)) as u32
    }

    #[test]
    fn cell_reciprocal_is_exact_below_limit() {
        // `ceil(2^32 / d)` multiply == floor division for every packing width
        // (d = 64 / bits, so d in 2..=64) and every index a storage can hold.
        let limit = CELL_MUL_MAX_SIZE;
        let mut rng = 0x2545F4914F6CDD1Du64;
        for d in 2usize..=64 {
            let m = ((1u64 << 32) + d as u64 - 1) / d as u64;
            let check = |n: usize| assert_eq!(((n as u64 * m) >> 32) as usize, n / d, "d={d} n={n}");
            for n in 0..4096 {
                check(n);
            }
            for n in limit - 4096..limit {
                check(n);
            }
            for _ in 0..20_000 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                check(rng as usize % limit);
            }
        }
    }

    #[test]
    fn matches_division_oracle_random_widths_and_sizes() {
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for case in 0..300 {
            let bits = 1 + (next() % 32) as u8;
            let size = match case % 3 {
                0 => 1 + next() as usize % 80,
                1 => 4096,
                _ => 1 + next() as usize % 5000,
            };
            let max = ((1u64 << bits) - 1) as u32;
            let mut model: Vec<u32> = (0..size).map(|_| (next() as u32) & max).collect();
            let mut st = BitStorage::from_values(bits, &model);
            for i in 0..size {
                assert_eq!(st.get(i), model[i], "from_values bits={bits} size={size} i={i}");
            }
            for _ in 0..2 * size {
                let i = next() as usize % size;
                let v = (next() as u32) & max;
                if next() & 1 == 0 {
                    assert_eq!(st.get_and_set(i, v), model[i], "bits={bits} size={size} i={i}");
                } else {
                    st.set(i, v);
                }
                model[i] = v;
                assert_eq!(st.get(i), v, "bits={bits} size={size} i={i}");
            }
            for i in 0..size {
                assert_eq!(st.get(i), model[i], "bits={bits} size={size} i={i}");
                assert_eq!(st.get(i), division_get(st.raw(), bits, i), "bits={bits} size={size} i={i}");
            }
            let mut out = vec![0u32; size];
            st.unpack(&mut out);
            assert_eq!(out, model, "unpack bits={bits} size={size}");
            let mut all = Vec::with_capacity(size);
            st.for_each_id(|id| all.push(id));
            assert_eq!(all, model, "for_each_id bits={bits} size={size}");
        }
    }

    #[test]
    fn exhaustive_all_widths_1_to_15_and_every_index() {
        let mut rng = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for (size, widths) in [(4096usize, 1u8..=15), (64usize, 1u8..=15)] {
            for bits in widths {
                let max = ((1u64 << bits) - 1) as u32;
                let vals: Vec<u32> = (0..size).map(|_| (next() as u32) & max).collect();
                let mut st = BitStorage::new(bits, size);
                for (i, &v) in vals.iter().enumerate() {
                    st.set(i, v);
                }
                for i in 0..size {
                    let got = st.get(i);
                    let oracle = division_get(st.raw(), bits, i);
                    assert_eq!(got, vals[i], "set/get bits={bits} size={size} i={i}");
                    assert_eq!(got, oracle, "oracle bits={bits} size={size} i={i}");
                }
                let mut st_bulk = BitStorage::from_values(bits, &vals);
                assert_eq!(st_bulk.raw(), st.raw(), "from_values bits={bits} size={size}");
                for i in 0..size {
                    let new_v = ((i as u32).wrapping_mul(7) ^ 0x5555) & max;
                    assert_eq!(st_bulk.get_and_set(i, new_v), vals[i]);
                    assert_eq!(st_bulk.get(i), new_v);
                    assert_eq!(st_bulk.get(i), division_get(st_bulk.raw(), bits, i));
                }
            }
        }
    }

    #[test]
    fn u8_packers_and_4bit_remap_match_u32_reference_bit_for_bit() {
        let mut rng = 0xA5A5_1234_5678_9ABCu64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for bits in 1u8..=8 {
            let mask = ((1u16 << bits) - 1) as u8;
            for size in [1usize, 7, 15, 16, 17, 63, 64, 65, 256, 4096] {
                let vals_u8: Vec<u8> = (0..size).map(|_| (next() as u8) & mask).collect();
                let vals_u32: Vec<u32> = vals_u8.iter().map(|&v| v as u32).collect();
                let ref_st = BitStorage::from_values(bits, &vals_u32);
                let u8_st = BitStorage::from_u8_values(bits, &vals_u8);
                assert_eq!(u8_st.raw(), ref_st.raw(), "from_u8_values bits={bits} size={size}");
                let mut buf = Vec::new();
                BitStorage::pack_u8_into(bits, &vals_u8, &mut buf);
                assert_eq!(buf.as_slice(), ref_st.raw(), "pack_u8_into bits={bits} size={size}");
            }
        }
        // 4-bit raw nibble remap parity against scalar unpack + repack.
        let lut: [u8; 16] = [15, 3, 7, 0, 12, 9, 1, 14, 5, 11, 2, 8, 6, 13, 4, 10];
        for size in [16usize, 64, 80, 4096] {
            let vals_u8: Vec<u8> = (0..size).map(|_| (next() as u8) & 0xF).collect();
            let remapped_u8: Vec<u8> = vals_u8.iter().map(|&v| lut[v as usize]).collect();
            let src = BitStorage::from_u8_values(4, &vals_u8);
            let expected = BitStorage::from_u8_values(4, &remapped_u8);
            let mut got = Vec::new();
            BitStorage::remap_4bit_raw_into(src.raw(), &lut, &mut got);
            assert_eq!(got.as_slice(), expected.raw(), "remap_4bit_raw_into size={size}");
        }
    }
}
