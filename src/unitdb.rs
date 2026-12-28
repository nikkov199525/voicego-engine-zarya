//! Binary unit database for Zarya voice packs.
//!
//! Layout (all integers little-endian, payload starts at 0x90):
//!   nA keys + offsets (left-half context index)
//!   nC candidate ids (left half)
//!   nD keys + offsets (right-half context index)
//!   nF candidate ids (right half)
//!   nrec records: rec10 (10 feature bytes each), aligned rec20 (20 bytes:
//!   start/dur/flag and padding). Context key = 89*(89*code(left)+code(cur))+code(right).

#[derive(Clone, Copy, Debug)]
pub struct Rec {
    pub cid: u32,
    pub start: u32,
    pub dur: u32,
    pub flag: u32,
    pub rec10: [u8; 10],
}

pub struct UnitDb {
    data: Vec<u8>,
    keys_a: Vec<u32>,
    offs_a: Vec<u32>,
    keys_d: Vec<u32>,
    offs_d: Vec<u32>,
    n_c: usize,
    n_f: usize,
    c_off: usize,
    f_off: usize,
    rec10_off: usize,
    rec20_off: usize,
    rec20_size: usize,
    pub nrec: usize,
}

const PAY: usize = 0x90;
const N_A: usize = 0x9a7b;
const A_OFF: usize = PAY;
const B_OFF: usize = PAY + 0x269ec;
const C_OFF: usize = PAY + 0x4d3d8;
const N_C: usize = 0xa7d89;
const N_D: usize = 0x9a85;
const D_OFF: usize = PAY + 0x2ec9fc;
const E_OFF: usize = PAY + 0x313410;
const F_OFF: usize = PAY + 0x339e24;
const N_F: usize = 0xae8ce;
const NREC_OFF: usize = PAY + 0x5f415c;
const REC10_OFF: usize = PAY + 0x5f4160;

fn u32_at(d: &[u8], off: usize) -> Result<u32, String> {
    if off + 4 > d.len() {
        return Err(format!("unitdb truncated at {off:#x}"));
    }
    Ok(u32::from_le_bytes([
        d[off],
        d[off + 1],
        d[off + 2],
        d[off + 3],
    ]))
}

fn read_u32_vec(d: &[u8], off: usize, n: usize) -> Result<Vec<u32>, String> {
    if n.checked_mul(4)
        .and_then(|bytes| off.checked_add(bytes))
        .map_or(true, |e| e > d.len())
    {
        return Err(format!("unitdb array out of range off={off:#x} n={n}"));
    }
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let p = off + i * 4;
        v.push(u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]));
    }
    Ok(v)
}

impl UnitDb {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let data = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::from_bytes(data)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        if data.len() < REC10_OFF {
            return Err(format!("unitdb too small: {} bytes", data.len()));
        }
        let nrec = u32_at(&data, NREC_OFF)? as usize;
        let rec10_off = REC10_OFF;
        let rec20_off = nrec
            .checked_mul(10)
            .and_then(|size| size.checked_add(3))
            .and_then(|size| rec10_off.checked_add(size & !3))
            .ok_or_else(|| format!("unitdb record count overflow: {nrec}"))?;
        let rec20_size = 20usize;
        if nrec
            .checked_mul(rec20_size)
            .and_then(|size| rec20_off.checked_add(size))
            .map_or(true, |e| e > data.len())
        {
            return Err(format!(
                "unitdb record block out of range nrec={nrec} rec20={rec20_off:#x}"
            ));
        }
        let keys_a = read_u32_vec(&data, A_OFF, N_A)?;
        let offs_a = read_u32_vec(&data, B_OFF, N_A)?;
        let keys_d = read_u32_vec(&data, D_OFF, N_D)?;
        let offs_d = read_u32_vec(&data, E_OFF, N_D)?;
        for (keys, offsets, limit) in [(&keys_a, &offs_a, N_C), (&keys_d, &offs_d, N_F)] {
            if keys.windows(2).any(|p| p[0] > p[1])
                || offsets.windows(2).any(|p| p[0] > p[1])
                || offsets.last().is_some_and(|&o| o as usize > limit)
            {
                return Err("unitdb context index is not sorted or has invalid offsets".into());
            }
        }
        Ok(Self {
            data,
            keys_a,
            offs_a,
            keys_d,
            offs_d,
            n_c: N_C,
            n_f: N_F,
            c_off: C_OFF,
            f_off: F_OFF,
            rec10_off,
            rec20_off,
            rec20_size,
            nrec,
        })
    }

    #[inline]
    pub fn rec(&self, cid: u32) -> Rec {
        let ci = cid as usize;
        if ci >= self.nrec {
            return Rec {
                cid,
                start: 0,
                dur: 0,
                flag: 0,
                rec10: [0; 10],
            };
        }
        let p10 = self.rec10_off + ci * 10;
        let p20 = self.rec20_off + ci * self.rec20_size;
        let mut rec10 = [0u8; 10];
        if p10 + 10 <= self.data.len() {
            rec10.copy_from_slice(&self.data[p10..p10 + 10]);
        }
        let raw_start = u32::from_le_bytes([
            self.data[p20],
            self.data[p20 + 1],
            self.data[p20 + 2],
            self.data[p20 + 3],
        ]);
        let flag = raw_start >> 31;
        let start = raw_start & 0x7fff_ffff;
        let dur = ((self.data[p20 + 4] as u32) << 4) | ((self.data[p20 + 5] as u32) >> 4);
        Rec {
            cid,
            start,
            dur,
            flag,
            rec10,
        }
    }

    #[inline]
    pub fn rec_dur(&self, cid: u32) -> u32 {
        let ci = cid as usize;
        if ci >= self.nrec {
            return 0;
        }
        let p20 = self.rec20_off + ci * self.rec20_size;
        ((self.data[p20 + 4] as u32) << 4) | ((self.data[p20 + 5] as u32) >> 4)
    }

    #[inline]
    pub fn rec_start(&self, cid: u32) -> u32 {
        let ci = cid as usize;
        if ci >= self.nrec {
            return 0;
        }
        let p20 = self.rec20_off + ci * self.rec20_size;
        let raw = u32::from_le_bytes([
            self.data[p20],
            self.data[p20 + 1],
            self.data[p20 + 2],
            self.data[p20 + 3],
        ]);
        raw & 0x7fff_ffff
    }

    /// End position of the final unit in 0.1 ms ticks.
    pub fn max_end_ticks(&self) -> u64 {
        (0..self.nrec)
            .filter_map(|id| {
                let dur = self.rec_dur(id as u32);
                (dur > 0).then(|| self.rec_start(id as u32) as u64 + dur as u64)
            })
            .max()
            .unwrap_or(0)
    }

    fn lower_bound(keys: &[u32], k: u32) -> usize {
        let (mut lo, mut hi) = (0usize, keys.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if keys[mid] < k {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn find_key(keys: &[u32], k: u32) -> Option<usize> {
        let i = Self::lower_bound(keys, k);
        if i < keys.len() && keys[i] == k {
            Some(i)
        } else {
            None
        }
    }

    /// Look up candidate ids for `current` between `left` and `right`
    /// (raw bytes; 0 = no context). `left_half` selects the left-half table,
    /// otherwise the right-half table.
    pub fn lookup(&self, current: u8, left: u8, right: u8, left_half: bool) -> Vec<u32> {
        let mut out = Vec::new();
        self.lookup_into(current, left, right, left_half, &mut out);
        out
    }

    /// Allocation-free lookup into a caller-owned buffer.
    pub fn lookup_into(
        &self,
        current: u8,
        left: u8,
        right: u8,
        left_half: bool,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        let co = |b: u8| -> u32 {
            if b < 0x23 {
                88
            } else {
                (b - 0x23).min(88) as u32
            }
        };
        let cl = co(left);
        let cc = co(current);
        let cr = co(right);
        let (keys, offs, n, cand_off, end) = if left_half {
            (
                &self.keys_a[..],
                &self.offs_a[..],
                N_A,
                self.c_off,
                self.n_c,
            )
        } else {
            (
                &self.keys_d[..],
                &self.offs_d[..],
                N_D,
                self.f_off,
                self.n_f,
            )
        };
        let context = 89 * (89 * cl + cc) + cr;
        let one_wildcard = if left_half {
            89 * (89 * cl + cc) + 88
        } else {
            89 * (89 * 88 + cc) + cr
        };
        let both_wildcard = 89 * cc + 0xaa330;
        let fallbacks = [context, one_wildcard, both_wildcard];
        for (index, key) in fallbacks.into_iter().enumerate() {
            if fallbacks[..index].contains(&key) {
                continue;
            }
            let Some(i) = Self::find_key(keys, key) else {
                continue;
            };
            let o = offs[i] as usize;
            let e = if i + 1 < n { offs[i + 1] as usize } else { end };
            if e < o || e > end {
                continue;
            }
            let start = cand_off + o * 4;
            let finish = cand_off + e * 4;
            let Some(slice) = self.data.get(start..finish) else {
                continue;
            };
            out.reserve(e - o);
            for record in slice.chunks_exact(4) {
                let cid = u32::from_le_bytes(record.try_into().unwrap());
                if (cid as usize) < self.nrec && self.rec_dur(cid) > 0 {
                    out.push(cid);
                }
            }
            if !out.is_empty() {
                break;
            }
        }
    }

    pub fn info(&self) -> String {
        format!("unitdb nrec={} samples={}", self.nrec, self.data.len())
    }
}
